//! Native core of the Fogu `mqtt-broker` library: an MQTT 3.1 / 3.1.1 / 5.0
//! broker (TCP, TLS, WebSocket and secure WebSocket listeners) with an inline
//! client, running on its own tokio runtime inside this library.
//!
//! Fogu reaches it only through `fogu:ffi`, with a tiny generic C ABI (see
//! `include/fogu_mqttd.h`):
//!
//! - `fmq_call(request_json) -> response_json` runs one operation:
//!   `{"op": "inline.publish", "args": [...]}` → `{"ok": value}`, `{"err": msg}`
//!   (an operational error: the Fogu side returns an `error` value) or
//!   `{"fatal": msg}` (a programming error: the Fogu side stops the program).
//! - brokers and inline subscriptions live in a handle registry and travel as
//!   `{"$h": id, "$t": "broker" | "sub", …}`;
//! - `fmq_release(handle)` frees one (closes a broker, ends a subscription),
//!   `fmq_count()` counts the live ones.
//!
//! No call ever blocks for long: the broker runs on the library's threads and
//! the Fogu side polls (`sub.poll`, `broker.events`) cooperatively. Binary
//! data travels as `{"$b": "<hex>"}`, durations from Fogu as `{"$d": ns}`.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value as J, json};

pub mod broker;
pub mod codec;
pub mod conn;

use broker::{Broker, Config, InlineQ, Msg, Rule, lock};
use codec::{Props, SubOpts};

pub const VERSION: &str = "0.1.0";

/// The library's tokio runtime (2 worker threads, shared by every broker).
static RT: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("fogu-mqttd")
        .enable_all()
        .build()
        .expect("cannot start the tokio runtime")
});

pub fn rt() -> &'static tokio::runtime::Runtime {
    &RT
}

type R = Result<J, String>;

/// Marks an error message as operational (an `error` value on the Fogu side).
const ERR_PREFIX: &str = "\u{1}error-value:";

macro_rules! io_err {
    ($($t:tt)*) => {
        format!("{}{}", ERR_PREFIX, format!($($t)*))
    };
}

// ===================================================================
// handle registry
// ===================================================================

pub struct InlineSub {
    broker: Arc<Broker>,
    id: String,
    q: Arc<InlineQ>,
}

impl Drop for InlineSub {
    fn drop(&mut self) {
        self.broker.inline_unsubscribe(&self.id);
    }
}

pub enum Obj {
    Broker(Arc<Broker>),
    Sub(InlineSub),
}

impl Drop for Obj {
    fn drop(&mut self) {
        if let Obj::Broker(b) = self {
            b.shutdown();
        }
    }
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static REG: LazyLock<Mutex<HashMap<u64, Arc<Obj>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn put(o: Obj, tag: &str, fields: Vec<(&str, J)>) -> J {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut m = Map::new();
    m.insert("$h".into(), J::from(id));
    m.insert("$t".into(), J::from(tag));
    for (k, v) in fields {
        m.insert(k.into(), v);
    }
    lock(&REG).insert(id, Arc::new(o));
    J::Object(m)
}

fn get(v: &J) -> Option<Arc<Obj>> {
    let id = v.as_object()?.get("$h")?.as_u64()?;
    lock(&REG).get(&id).cloned()
}

fn release(id: u64) {
    let o = lock(&REG).remove(&id);
    drop(o);
}

fn count() -> u64 {
    lock(&REG).len() as u64
}

fn broker_arg(v: &J, what: &str) -> Result<Arc<Broker>, String> {
    match get(v).as_deref() {
        Some(Obj::Broker(b)) => {
            if b.closed.load(Ordering::SeqCst) {
                return Err(io_err!("{}: the broker is closed", what));
            }
            Ok(b.clone())
        }
        Some(_) => Err(format!("{}: not a broker", what)),
        None => Err(io_err!("{}: the broker is closed", what)),
    }
}

// ===================================================================
// JSON helpers
// ===================================================================

fn hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push(H[(x >> 4) as usize] as char);
        s.push(H[(x & 15) as usize] as char);
    }
    s
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// A payload for Fogu: the text when it is UTF-8, else `{"$b": hex}`.
pub fn payload_json(b: &[u8]) -> J {
    match std::str::from_utf8(b) {
        Ok(s) => J::String(s.to_string()),
        Err(_) => json!({ "$b": hex(b) }),
    }
}

fn marker<'a>(v: &'a J, key: &str) -> Option<&'a J> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    o.get(key)
}

/// Bytes from a str (UTF-8), a buffer `{"$b": hex}`, a list of byte ints, or
/// any other JSON value (its JSON text: maps and lists are sent as JSON).
pub fn bytes_of(v: &J, what: &str) -> Result<Vec<u8>, String> {
    if let Some(h) = marker(v, "$b").and_then(J::as_str) {
        return unhex(h).ok_or_else(|| format!("{}: bad buffer", what));
    }
    match v {
        J::String(s) => Ok(s.as_bytes().to_vec()),
        J::Null => Ok(Vec::new()),
        other => Ok(serde_json::to_string(other).unwrap_or_default().into_bytes()),
    }
}

fn duration_of(v: &J, what: &str) -> Result<Duration, String> {
    if let Some(ns) = marker(v, "$d").and_then(J::as_i64)
        && ns >= 0
    {
        return Ok(Duration::from_nanos(ns as u64));
    }
    match v.as_f64() {
        Some(ms) if ms >= 0.0 => Ok(Duration::from_millis(ms as u64)),
        _ => Err(format!("{} expects a duration (e.g. 5s) or int ms", what)),
    }
}

fn str_arg(a: &[J], i: usize, what: &str) -> Result<String, String> {
    match a.get(i) {
        Some(J::String(s)) => Ok(s.clone()),
        _ => Err(format!("{} expects a str argument {}", what, i + 1)),
    }
}

fn opts(a: &[J], i: usize) -> Map<String, J> {
    a.get(i).and_then(J::as_object).cloned().unwrap_or_default()
}

fn int_opt(o: &Map<String, J>, k: &str, what: &str, min: i64, max: i64) -> Result<Option<i64>, String> {
    match o.get(k) {
        None | Some(J::Null) => Ok(None),
        Some(v) => match v.as_i64() {
            Some(n) if n >= min && n <= max => Ok(Some(n)),
            _ => Err(format!("{}: option '{}' must be an int {}..{}", what, k, min, max)),
        },
    }
}

fn bool_opt(o: &Map<String, J>, k: &str) -> Option<bool> {
    o.get(k).and_then(J::as_bool)
}

fn str_list(v: &J, what: &str) -> Result<Vec<String>, String> {
    match v {
        J::String(s) => Ok(vec![s.clone()]),
        J::Array(l) => l.iter().map(|x| x.as_str().map(String::from).ok_or_else(|| format!("{}: expected a list of str", what))).collect(),
        _ => Err(format!("{}: expected a str or a list of str", what)),
    }
}

/// MQTT 5 message properties from Fogu options.
fn props_of(o: &Map<String, J>) -> Result<(Props, Option<Instant>), String> {
    let mut p = Props::default();
    if let Some(v) = o.get("contentType").and_then(J::as_str) {
        p.content_type = Some(v.into());
    }
    if let Some(v) = o.get("responseTopic").and_then(J::as_str) {
        p.response_topic = Some(v.into());
    }
    if let Some(v) = o.get("correlationData") {
        p.correlation = Some(bytes_of(v, "correlationData")?);
    }
    if let Some(J::Object(m)) = o.get("userProperties") {
        for (k, v) in m {
            p.user.push((k.clone(), v.as_str().map(String::from).unwrap_or_else(|| v.to_string())));
        }
    }
    let mut exp = None;
    if let Some(v) = o.get("messageExpiry") {
        let d = duration_of(v, "messageExpiry")?;
        p.expiry = Some(d.as_secs() as u32);
        exp = Some(Instant::now() + d);
    }
    Ok((p, exp))
}

fn props_json(p: &Props) -> J {
    let mut m = Map::new();
    if let Some(v) = &p.content_type {
        m.insert("contentType".into(), J::from(v.clone()));
    }
    if let Some(v) = &p.response_topic {
        m.insert("responseTopic".into(), J::from(v.clone()));
    }
    if let Some(v) = &p.correlation {
        m.insert("correlationData".into(), json!({ "$b": hex(v) }));
    }
    if let Some(v) = p.expiry {
        m.insert("messageExpiry".into(), J::from(v));
    }
    if !p.user.is_empty() {
        let mut u = Map::new();
        for (k, v) in &p.user {
            u.insert(k.clone(), J::from(v.clone()));
        }
        m.insert("userProperties".into(), J::Object(u));
    }
    if m.is_empty() { J::Null } else { J::Object(m) }
}

/// [topic, payload, qos, retain, from, props | null]
fn msg_json(m: &Msg, qos: u8, retain: bool) -> J {
    json!([m.topic, payload_json(&m.payload), qos, retain, m.from, props_json(&m.props)])
}

// ===================================================================
// operations
// ===================================================================

fn config_of(o: &Map<String, J>) -> Result<Config, String> {
    let w = "mqttd.start";
    let mut c = Config::default();
    if let Some(J::Object(u)) = o.get("users") {
        for (k, v) in u {
            let p = v.as_str().ok_or_else(|| format!("{}: users must map names to password strings", w))?;
            c.users.insert(k.clone(), p.to_string());
        }
    }
    let auth_hook = bool_opt(o, "authHook").unwrap_or(false);
    c.allow_anonymous = bool_opt(o, "allowAnonymous").unwrap_or(c.users.is_empty() && !auth_hook);
    if let Some(J::Object(a)) = o.get("acl") {
        for (user, r) in a {
            let r = r.as_object().ok_or_else(|| format!("{}: acl.{} must be a map {{ publish, subscribe }}", w, user))?;
            let list = |k: &str| -> Result<Vec<String>, String> {
                match r.get(k) {
                    None | Some(J::Null) => Ok(Vec::new()),
                    Some(v) => str_list(v, &format!("{}: acl.{}.{}", w, user, k)),
                }
            };
            let rule = Rule { publish: list("publish")?, subscribe: list("subscribe")? };
            for f in rule.publish.iter().chain(&rule.subscribe) {
                if !codec::valid_filter(f) {
                    return Err(format!("{}: acl.{}: invalid topic filter '{}'", w, user, f));
                }
            }
            let key = if user == "anonymous" { "$anonymous".to_string() } else { user.clone() };
            c.acl.insert(key, rule);
        }
    }
    if let Some(n) = int_opt(o, "maxPacketSize", w, 64, 268_435_455)? {
        c.max_packet = n as usize;
    }
    if let Some(n) = int_opt(o, "maxQueued", w, 0, i64::MAX)? {
        c.max_queued = n as usize;
    }
    if let Some(n) = int_opt(o, "queue", w, 1, i64::MAX)? {
        c.inline_queue = n as usize;
    }
    if let Some(n) = int_opt(o, "maxClients", w, 1, i64::MAX)? {
        c.max_clients = n as usize;
    }
    if let Some(n) = int_opt(o, "maxKeepAlive", w, 0, 65535)? {
        c.max_keep_alive = n as u16;
    }
    if let Some(v) = o.get("hookTimeout") {
        c.hook_timeout = duration_of(v, "hookTimeout")?;
    }
    Ok(c)
}

/// An address option: "host:port", a port number, ":port", or false/nil (off).
fn addr_opt(o: &Map<String, J>, k: &str) -> Result<Option<String>, String> {
    match o.get(k) {
        None | Some(J::Null) | Some(J::Bool(false)) => Ok(None),
        Some(J::Number(n)) => Ok(Some(format!("127.0.0.1:{}", n))),
        Some(J::String(s)) if s.starts_with(':') => Ok(Some(format!("0.0.0.0{}", s))),
        Some(J::String(s)) => Ok(Some(s.clone())),
        Some(J::Object(m)) => match m.get("addr") {
            Some(J::Number(n)) => Ok(Some(format!("127.0.0.1:{}", n))),
            Some(J::String(s)) => Ok(Some(s.clone())),
            _ => Err(format!("mqttd.start: '{}' needs an addr", k)),
        },
        _ => Err(format!("mqttd.start: '{}' must be an address (\"host:port\" or a port)", k)),
    }
}

fn tls_opt(o: &Map<String, J>, k: &str) -> Result<Option<tokio_rustls::TlsAcceptor>, String> {
    let m = match o.get(k) {
        Some(J::Object(m)) => m.clone(),
        _ => o.clone(),
    };
    let cert = m.get("cert").and_then(J::as_str);
    let key = m.get("key").and_then(J::as_str);
    match (cert, key) {
        (Some(c), Some(k)) => conn::tls_acceptor(c, k).map(Some).map_err(|e| io_err!("mqttd.start: {}", e)),
        _ => Err(format!("mqttd.start: '{}' needs cert and key (PEM files)", k)),
    }
}

fn start(a: &[J]) -> R {
    let o = opts(a, 0);
    let cfg = config_of(&o)?;
    let b = Broker::new(cfg);
    let mut fields = Vec::new();
    let tcp = if o.contains_key("tcp") { addr_opt(&o, "tcp")? } else { Some("127.0.0.1:1883".to_string()) };
    let plan = [
        ("tcp", conn::Kind::Tcp, tcp),
        ("tls", conn::Kind::Tls, addr_opt(&o, "tls")?),
        ("ws", conn::Kind::Ws, addr_opt(&o, "ws")?),
        ("wss", conn::Kind::Wss, addr_opt(&o, "wss")?),
    ];
    for (k, kind, addr) in plan {
        let Some(addr) = addr else {
            fields.push((k, J::Null));
            continue;
        };
        let tls = if matches!(kind, conn::Kind::Tls | conn::Kind::Wss) { tls_opt(&o, k)? } else { None };
        match conn::listen(&b, kind, &addr, tls) {
            Ok(local) => fields.push((k, J::from(local))),
            Err(e) => {
                b.shutdown();
                return Err(io_err!("mqttd.start: {}", e));
            }
        }
    }
    // expired sessions are removed once a second
    let b2 = Arc::downgrade(&b);
    rt().spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            match b2.upgrade() {
                Some(b) if !b.closed.load(Ordering::SeqCst) => b.expire_sessions(),
                _ => break,
            }
        }
    });
    Ok(put(Obj::Broker(b), "broker", fields))
}

fn inline_publish(a: &[J]) -> R {
    let w = "inline.publish";
    let b = broker_arg(a.first().unwrap_or(&J::Null), w)?;
    let topic = str_arg(a, 1, w)?;
    if !codec::valid_topic(&topic) {
        return Err(io_err!("{}: invalid topic '{}'", w, topic));
    }
    let payload = bytes_of(a.get(2).unwrap_or(&J::Null), w)?;
    let o = opts(a, 3);
    let qos = int_opt(&o, "qos", w, 0, 2)?.unwrap_or(0) as u8;
    let retain = bool_opt(&o, "retain").unwrap_or(false);
    let from = o.get("clientId").and_then(J::as_str).unwrap_or("$inline").to_string();
    let (props, expires) = props_of(&o)?;
    let n = b.publish(Msg { topic, payload, qos, retain, props, from, expires });
    Ok(J::from(n))
}

fn inline_publish_many(a: &[J]) -> R {
    let w = "inline.publishMany";
    let b = broker_arg(a.first().unwrap_or(&J::Null), w)?;
    let list = a.get(1).and_then(J::as_array).ok_or_else(|| format!("{}: expected a list of [topic, payload]", w))?;
    let o = opts(a, 2);
    let qos = int_opt(&o, "qos", w, 0, 2)?.unwrap_or(0) as u8;
    let retain = bool_opt(&o, "retain").unwrap_or(false);
    let mut n = 0;
    for item in list {
        let (t, p) = match item.as_array().map(|x| x.as_slice()) {
            Some([J::String(t), p]) => (t.clone(), p),
            _ => return Err(format!("{}: each item must be [topic, payload]", w)),
        };
        if !codec::valid_topic(&t) {
            return Err(io_err!("{}: invalid topic '{}'", w, t));
        }
        n += b.publish(Msg { topic: t, payload: bytes_of(p, w)?, qos, retain, props: Props::default(), from: "$inline".into(), expires: None });
    }
    Ok(J::from(n))
}

fn inline_subscribe(a: &[J]) -> R {
    let w = "inline.subscribe";
    let b = broker_arg(a.first().unwrap_or(&J::Null), w)?;
    let filters = str_list(a.get(1).unwrap_or(&J::Null), w)?;
    if filters.is_empty() {
        return Err(format!("{}: no topic filter", w));
    }
    let o = opts(a, 2);
    let so = SubOpts {
        qos: int_opt(&o, "qos", w, 0, 2)?.unwrap_or(2) as u8,
        no_local: false,
        retain_as_published: bool_opt(&o, "retainAsPublished").unwrap_or(false),
        retain_handling: int_opt(&o, "retainHandling", w, 0, 2)?.unwrap_or(0) as u8,
    };
    let cap = int_opt(&o, "queue", w, 1, i64::MAX)?.map(|n| n as usize).unwrap_or(b.cfg.inline_queue);
    let (id, q) = b.inline_subscribe(&filters, so, cap).map_err(|e| io_err!("{}: {}", w, e))?;
    Ok(put(Obj::Sub(InlineSub { broker: b, id: id.clone(), q }), "sub", vec![("id", J::from(id)), ("filters", J::from(filters))]))
}

fn sub_arg(v: &J) -> Option<Arc<Obj>> {
    get(v).filter(|o| matches!(**o, Obj::Sub(_)))
}

/// Up to `max` queued messages; `{"err"}` once the subscription (or the
/// broker) is closed and nothing is left.
fn sub_poll(a: &[J]) -> R {
    let max = a.get(1).and_then(J::as_u64).unwrap_or(1000).max(1) as usize;
    let Some(o) = sub_arg(a.first().unwrap_or(&J::Null)) else {
        return Err(io_err!("subscription closed"));
    };
    let Obj::Sub(s) = &*o else { unreachable!() };
    let items: Vec<_> = {
        let mut q = lock(&s.q.q);
        let n = max.min(q.len());
        q.drain(..n).collect()
    };
    if items.is_empty() && (s.q.closed.load(Ordering::Relaxed) || s.broker.closed.load(Ordering::SeqCst)) {
        return Err(io_err!("subscription closed"));
    }
    Ok(J::Array(items.iter().map(|d| msg_json(&d.msg, d.qos, d.retain)).collect()))
}

fn sub_info(a: &[J]) -> R {
    let Some(o) = sub_arg(a.first().unwrap_or(&J::Null)) else {
        return Ok(json!({ "queued": 0, "dropped": 0, "closed": true }));
    };
    let Obj::Sub(s) = &*o else { unreachable!() };
    Ok(json!({
        "queued": lock(&s.q.q).len(),
        "dropped": s.q.dropped.load(Ordering::Relaxed),
        "closed": s.q.closed.load(Ordering::Relaxed) || s.broker.closed.load(Ordering::SeqCst),
    }))
}

fn dispatch(op: &str, a: &[J]) -> R {
    let first = a.first().unwrap_or(&J::Null);
    match op {
        "version" => Ok(J::from(VERSION)),
        "count" => Ok(J::from(count())),
        "matches" => {
            let f = str_arg(a, 0, "mqttd.matches")?;
            let t = str_arg(a, 1, "mqttd.matches")?;
            Ok(J::Bool(codec::valid_filter(&f) && codec::matches(&f, &t)))
        }
        "validFilter" => Ok(J::Bool(codec::valid_filter(&str_arg(a, 0, "validFilter")?))),
        "broker.start" => start(a),
        "broker.stats" => Ok(broker_arg(first, "stats")?.stats_json()),
        "broker.clients" => Ok(broker_arg(first, "clients")?.clients_json()),
        "broker.kick" => Ok(J::Bool(broker_arg(first, "kick")?.kick(&str_arg(a, 1, "kick")?))),
        "broker.retained" => {
            let b = broker_arg(first, "retained")?;
            let f = a.get(1).and_then(J::as_str).unwrap_or("#").to_string();
            Ok(J::Array(b.retained_list(&f).iter().map(|m| msg_json(m, m.qos, true)).collect()))
        }
        "broker.hooks" => {
            let b = broker_arg(first, "hooks")?;
            let names = str_list(a.get(1).unwrap_or(&J::Array(vec![])), "hooks")?;
            let mut mask = 0;
            for n in &names {
                mask |= broker::event_bit(n).ok_or_else(|| format!("on: unknown event '{}' (connect, disconnect, publish, subscribe, unsubscribe)", n))?;
            }
            b.events.mask.store(mask, Ordering::SeqCst);
            Ok(J::Null)
        }
        "broker.events" => {
            let Some(o) = get(first) else {
                return Err(io_err!("broker closed"));
            };
            let Obj::Broker(b) = &*o else {
                return Err("events: not a broker".into());
            };
            let max = a.get(1).and_then(J::as_u64).unwrap_or(500) as usize;
            let evs = b.events.take(max);
            if evs.is_empty() && b.closed.load(Ordering::SeqCst) {
                return Err(io_err!("broker closed"));
            }
            Ok(J::Array(evs))
        }
        "broker.reply" => {
            let Some(o) = get(first) else { return Ok(J::Bool(false)) };
            let Obj::Broker(b) = &*o else {
                return Err("reply: not a broker".into());
            };
            let id = a.get(1).and_then(J::as_u64).ok_or("reply: bad id")?;
            Ok(J::Bool(b.events.reply(id, a.get(2).cloned().unwrap_or(J::Null))))
        }
        "inline.publish" => inline_publish(a),
        "inline.publishMany" => inline_publish_many(a),
        "inline.subscribe" => inline_subscribe(a),
        "sub.poll" => sub_poll(a),
        "sub.info" => sub_info(a),
        _ => Err(format!("mqtt-broker: unknown operation '{}'", op)),
    }
}

fn has_bytes(v: &J) -> bool {
    match v {
        J::Array(l) => l.iter().any(has_bytes),
        J::Object(m) => (m.len() == 1 && m.contains_key("$b")) || m.values().any(has_bytes),
        _ => false,
    }
}

pub fn call_json(request: &str) -> String {
    let req: J = match serde_json::from_str(request) {
        Ok(v) => v,
        Err(e) => return json!({ "fatal": format!("mqtt-broker: bad request: {}", e) }).to_string(),
    };
    let op = req.get("op").and_then(J::as_str).unwrap_or("");
    let empty = Vec::new();
    let args = req.get("args").and_then(J::as_array).unwrap_or(&empty);
    let resp = match dispatch(op, args) {
        Ok(v) => {
            if has_bytes(&v) {
                json!({ "ok": v, "s": 1 })
            } else {
                json!({ "ok": v })
            }
        }
        Err(e) => match e.strip_prefix(ERR_PREFIX) {
            Some(m) => json!({ "err": m }),
            None => json!({ "fatal": e }),
        },
    };
    resp.to_string()
}

thread_local! {
    static OUT: std::cell::RefCell<CString> = std::cell::RefCell::new(CString::default());
}

/// Runs one JSON request. The returned string belongs to the library and stays
/// valid until the next `fmq_call` on the same thread (do not free it).
///
/// # Safety
/// `request` must be NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fmq_call(request: *const c_char) -> *const c_char {
    let text = if request.is_null() {
        String::new()
    } else {
        // SAFETY: the caller passes a NUL-terminated string (see the header).
        unsafe { CStr::from_ptr(request) }.to_string_lossy().into_owned()
    };
    let out = std::panic::catch_unwind(|| call_json(&text)).unwrap_or_else(|_| "{\"fatal\":\"mqtt-broker: internal error\"}".into());
    let c = CString::new(out).unwrap_or_else(|_| CString::new("{\"fatal\":\"mqtt-broker: NUL in response\"}").unwrap());
    OUT.with(|o| {
        *o.borrow_mut() = c;
        o.borrow().as_ptr()
    })
}

/// Releases one native object (closes a broker, ends an inline subscription).
/// Unknown handles are ignored.
#[unsafe(no_mangle)]
pub extern "C" fn fmq_release(handle: u64) {
    let _ = std::panic::catch_unwind(|| release(handle));
}

/// How many native objects are alive (for leak checks).
#[unsafe(no_mangle)]
pub extern "C" fn fmq_count() -> u64 {
    std::panic::catch_unwind(count).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    fn call(req: &str) -> J {
        let c = CString::new(req).unwrap();
        let p = unsafe { fmq_call(c.as_ptr()) };
        serde_json::from_str(unsafe { CStr::from_ptr(p) }.to_str().unwrap()).unwrap()
    }

    // a minimal MQTT 3.1.1 client over a blocking socket
    fn connect(port: u64, id: &str, user: Option<(&str, &str)>) -> (TcpStream, u8) {
        let mut s = TcpStream::connect(("127.0.0.1", port as u16)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut body = vec![0, 4, b'M', b'Q', b'T', b'T', 4, if user.is_some() { 0xc2 } else { 0x02 }, 0, 30];
        let put = |b: &mut Vec<u8>, x: &[u8]| {
            b.extend_from_slice(&(x.len() as u16).to_be_bytes());
            b.extend_from_slice(x);
        };
        put(&mut body, id.as_bytes());
        if let Some((u, p)) = user {
            put(&mut body, u.as_bytes());
            put(&mut body, p.as_bytes());
        }
        let mut pkt = vec![0x10, body.len() as u8];
        pkt.extend(body);
        s.write_all(&pkt).unwrap();
        let mut ack = [0u8; 4];
        s.read_exact(&mut ack).unwrap();
        assert_eq!(ack[0], 0x20);
        (s, ack[3])
    }

    fn read_packet(s: &mut TcpStream) -> Vec<u8> {
        let mut h = [0u8; 2];
        s.read_exact(&mut h).unwrap();
        assert!(h[1] < 128);
        let mut b = vec![0u8; h[1] as usize];
        s.read_exact(&mut b).unwrap();
        let mut out = h.to_vec();
        out.extend(b);
        out
    }

    #[test]
    fn tcp_and_inline_round_trip() {
        let b = call(r#"{"op":"broker.start","args":[{"tcp":"127.0.0.1:0","users":{"dev":"secret"}}]}"#)["ok"].clone();
        let port: u64 = b["tcp"].as_str().unwrap().rsplit(':').next().unwrap().parse().unwrap();
        // wrong password, anonymous: refused
        assert_eq!(connect(port, "x", Some(("dev", "nope"))).1, 4);
        assert_eq!(connect(port, "y", None).1, 5);
        let (mut s, code) = connect(port, "c1", Some(("dev", "secret")));
        assert_eq!(code, 0);
        // SUBSCRIBE a/# qos 0
        s.write_all(&[0x82, 8, 0, 1, 0, 3, b'a', b'/', b'#', 0]).unwrap();
        assert_eq!(read_packet(&mut s), vec![0x90, 3, 0, 1, 0]);
        let sub = call(&format!(r#"{{"op":"inline.subscribe","args":[{},"a/+"]}}"#, b))["ok"].clone();
        // inline publish → TCP subscriber
        let r = call(&format!(r#"{{"op":"inline.publish","args":[{},"a/b","hi",{{}}]}}"#, b));
        assert_eq!(r["ok"], 2);
        let p = read_packet(&mut s);
        assert_eq!(p[0], 0x30);
        assert!(p.ends_with(b"a/bhi"));
        // TCP publish → inline subscriber
        s.write_all(&[0x30, 7, 0, 3, b'a', b'/', b'c', b'y', b'o']).unwrap();
        read_packet(&mut s); // our own message (a/#)
        let mut got = J::Array(vec![]);
        for _ in 0..100 {
            got = call(&format!(r#"{{"op":"sub.poll","args":[{},10]}}"#, sub))["ok"].clone();
            if got.as_array().unwrap().len() >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(got[0][0], "a/b");
        assert_eq!(got[1][0], "a/c");
        assert_eq!(got[1][1], "yo");
        assert_eq!(got[1][4], "c1");
        let st = call(&format!(r#"{{"op":"broker.stats","args":[{}]}}"#, b))["ok"].clone();
        assert_eq!(st["clients"], 1);
        assert_eq!(st["rejected"], 2);
        release(b["$h"].as_u64().unwrap());
        let r = call(&format!(r#"{{"op":"sub.poll","args":[{},10]}}"#, sub));
        assert_eq!(r["err"], "subscription closed");
        release(sub["$h"].as_u64().unwrap());
        // the port is free again
        let again = call(&format!(r#"{{"op":"broker.start","args":[{{"tcp":"127.0.0.1:{}"}}]}}"#, port));
        assert!(again.get("ok").is_some(), "{}", again);
        release(again["ok"]["$h"].as_u64().unwrap());
    }

    /// Broker capacity over TCP, without Fogu in the loop:
    /// `cargo test --release -- --ignored --nocapture throughput`
    #[test]
    #[ignore]
    fn throughput() {
        let b = call(r#"{"op":"broker.start","args":[{"tcp":"127.0.0.1:0"}]}"#)["ok"].clone();
        let port: u64 = b["tcp"].as_str().unwrap().rsplit(':').next().unwrap().parse().unwrap();
        let (mut sub, _) = connect(port, "sub", None);
        sub.write_all(&[0x82, 8, 0, 1, 0, 3, b'b', b'/', b'#', 0]).unwrap();
        read_packet(&mut sub);
        let (mut publ, _) = connect(port, "pub", None);
        let n = 1_000_000usize;
        let mut one = Vec::new();
        codec::publish(&mut one, false, "b/x", b"payload-0123456789", 0, false, false, 0, None);
        let size = one.len();
        let t0 = Instant::now();
        let w = std::thread::spawn(move || {
            let chunk: Vec<u8> = one.repeat(1000);
            for _ in 0..n / 1000 {
                publ.write_all(&chunk).unwrap();
            }
            publ
        });
        let mut left = n * size;
        let mut buf = vec![0u8; 1 << 16];
        while left > 0 {
            let k = sub.read(&mut buf).unwrap();
            assert!(k > 0);
            left -= k.min(left);
        }
        let secs = t0.elapsed().as_secs_f64();
        let _publ = w.join().unwrap();
        println!("TCP → TCP: {} messages of {} bytes in {:.3}s = {:.0} msg/s", n, size, secs, n as f64 / secs);
        // inline publish → TCP subscriber (no JSON: the broker API itself)
        let Some(o) = get(&b) else { panic!() };
        let Obj::Broker(br) = &*o else { panic!() };
        let t0 = Instant::now();
        for _ in 0..n {
            br.publish(Msg { topic: "b/y".into(), payload: b"payload-0123456789".to_vec(), qos: 0, retain: false, props: Props::default(), from: "x".into(), expires: None });
        }
        let mut left = n * size;
        while left > 0 {
            let k = sub.read(&mut buf).unwrap();
            left -= k.min(left);
        }
        let secs = t0.elapsed().as_secs_f64();
        println!("broker.publish → TCP: {:.0} msg/s", n as f64 / secs);
        release(b["$h"].as_u64().unwrap());
    }

    #[test]
    fn bad_requests() {
        assert!(call(r#"{"op":"nope","args":[]}"#).get("fatal").is_some());
        assert_eq!(call(r#"{"op":"matches","args":["a/+","a/b"]}"#)["ok"], true);
        assert_eq!(call(r#"{"op":"inline.publish","args":[{"$h":999999},"a","b"]}"#)["err"], "inline.publish: the broker is closed");
    }
}
