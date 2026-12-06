//! The broker state: sessions, the subscription trie, retained messages,
//! routing, inline subscriptions (queues the Fogu side drains), the event
//! queue for hooks and the questions asked to Fogu hooks (auth, intercept).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value as J, json};
use tokio::sync::{mpsc, oneshot, watch};

use crate::codec::{self, Props, SubOpts};

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

// ===================================================================
// configuration
// ===================================================================

/// Topics a user may publish to and subscribe to (filters; `%u` is the user
/// name, `%c` the client id).
#[derive(Debug, Clone, Default)]
pub struct Rule {
    pub publish: Vec<String>,
    pub subscribe: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub users: HashMap<String, String>,
    pub allow_anonymous: bool,
    /// user name (or "*" for everyone else, "$anonymous" for clients without one) → rule
    pub acl: HashMap<String, Rule>,
    pub max_packet: usize,
    pub max_queued: usize,
    pub inline_queue: usize,
    pub max_clients: usize,
    pub hook_timeout: Duration,
    pub max_keep_alive: u16,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            users: HashMap::new(),
            allow_anonymous: true,
            acl: HashMap::new(),
            max_packet: 4 << 20,
            max_queued: 1000,
            inline_queue: 10_000,
            max_clients: 10_000,
            hook_timeout: Duration::from_secs(5),
            max_keep_alive: 0,
        }
    }
}

impl Config {
    /// The ACL rule of a user, if the ACL limits it (`None` = everything allowed).
    pub fn rule_for(&self, user: Option<&str>) -> Option<Rule> {
        if self.acl.is_empty() {
            return None;
        }
        let key = user.unwrap_or("$anonymous");
        self.acl.get(key).or_else(|| self.acl.get("*")).cloned().or(Some(Rule::default()))
    }
}

fn expand(p: &str, user: Option<&str>, client: &str) -> String {
    p.replace("%u", user.unwrap_or("")).replace("%c", client)
}

pub fn may_publish(rule: &Option<Rule>, user: Option<&str>, client: &str, topic: &str) -> bool {
    match rule {
        None => true,
        Some(r) => r.publish.iter().any(|p| codec::matches(&expand(p, user, client), topic)),
    }
}

pub fn may_subscribe(rule: &Option<Rule>, user: Option<&str>, client: &str, filter: &str) -> bool {
    match rule {
        None => true,
        Some(r) => r.subscribe.iter().any(|p| codec::covers(&expand(p, user, client), filter)),
    }
}

// ===================================================================
// messages and deliveries
// ===================================================================

#[derive(Debug)]
pub struct Msg {
    pub topic: String,
    pub payload: Vec<u8>,
    pub qos: u8,
    pub retain: bool,
    /// MQTT 5 message properties (content type, user properties…)
    pub props: Props,
    /// the client id of the publisher
    pub from: String,
    pub expires: Option<Instant>,
}

impl Msg {
    pub fn expired(&self) -> bool {
        self.expires.is_some_and(|e| Instant::now() >= e)
    }
    /// The properties to send now (message expiry counts down).
    pub fn props_now(&self, sub_ids: &[u32]) -> Props {
        let mut p = self.props.clone();
        if let Some(e) = self.expires {
            p.expiry = Some(e.saturating_duration_since(Instant::now()).as_secs().max(1) as u32);
        }
        p.sub_ids = sub_ids.to_vec();
        p
    }
}

#[derive(Debug, Clone)]
pub struct Delivery {
    pub msg: Arc<Msg>,
    pub qos: u8,
    pub retain: bool,
    pub sub_ids: Vec<u32>,
}

/// What a connection task receives from the broker.
pub enum Out {
    Deliver(Delivery),
    /// close the connection with this MQTT 5 reason code
    Kick(u8),
}

/// An inline subscription's queue (drained by the Fogu side).
pub struct InlineQ {
    pub q: Mutex<VecDeque<Delivery>>,
    pub cap: usize,
    pub closed: AtomicBool,
    pub dropped: AtomicU64,
}

impl InlineQ {
    fn push(&self, d: Delivery) -> bool {
        let mut q = lock(&self.q);
        let mut ok = true;
        if q.len() >= self.cap {
            q.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
            ok = false;
        }
        q.push_back(d);
        ok
    }
}

pub enum Sink {
    Net(mpsc::UnboundedSender<Out>),
    Inline(Arc<InlineQ>),
}

pub struct Session {
    pub client_id: String,
    /// the connection holding the session (0: none)
    pub conn_id: u64,
    pub sink: Option<Sink>,
    pub subs: HashMap<String, (SubOpts, Option<u32>)>,
    /// QoS 1/2 messages kept while the client is away
    pub pending: VecDeque<Delivery>,
    /// seconds the session outlives its connection (u32::MAX: forever)
    pub expiry: u32,
    pub gone_at: Option<Instant>,
    pub username: Option<String>,
    pub version: u8,
    pub address: String,
    pub transport: &'static str,
    pub since: u64,
}

impl Session {
    pub fn new(client_id: &str) -> Session {
        Session {
            client_id: client_id.to_string(),
            conn_id: 0,
            sink: None,
            subs: HashMap::new(),
            pending: VecDeque::new(),
            expiry: 0,
            gone_at: None,
            username: None,
            version: 4,
            address: String::new(),
            transport: "tcp",
            since: now_ms(),
        }
    }
    pub fn is_inline(&self) -> bool {
        matches!(self.sink, Some(Sink::Inline(_)))
    }
}

// ===================================================================
// the subscription trie
// ===================================================================

/// (share group, client id)
type SubKey = (Option<String>, String);

#[derive(Debug, Clone)]
pub struct SubEntry {
    pub opts: SubOpts,
    pub sub_id: Option<u32>,
    pub filter: String,
}

#[derive(Default)]
struct Node {
    children: HashMap<String, Node>,
    subs: HashMap<SubKey, SubEntry>,
}

#[derive(Default)]
pub struct Trie {
    root: Node,
    pub count: usize,
}

impl Trie {
    /// Adds or replaces a subscription; true if it is new.
    pub fn insert(&mut self, filter: &str, key: SubKey, e: SubEntry) -> bool {
        let mut n = &mut self.root;
        for l in filter.split('/') {
            n = n.children.entry(l.to_string()).or_default();
        }
        let new = n.subs.insert(key, e).is_none();
        if new {
            self.count += 1;
        }
        new
    }

    pub fn remove(&mut self, filter: &str, key: &SubKey) -> bool {
        fn rm(n: &mut Node, levels: &[&str], key: &SubKey) -> bool {
            match levels.split_first() {
                None => n.subs.remove(key).is_some(),
                Some((l, rest)) => {
                    let Some(c) = n.children.get_mut(*l) else {
                        return false;
                    };
                    let r = rm(c, rest, key);
                    if c.subs.is_empty() && c.children.is_empty() {
                        n.children.remove(*l);
                    }
                    r
                }
            }
        }
        let levels: Vec<&str> = filter.split('/').collect();
        let r = rm(&mut self.root, &levels, key);
        if r {
            self.count -= 1;
        }
        r
    }

    /// Every subscription matching `topic`.
    pub fn matching<'a>(&'a self, topic: &str, out: &mut Vec<(&'a SubKey, &'a SubEntry)>) {
        fn walk<'a>(n: &'a Node, levels: &[&str], first: bool, dollar: bool, out: &mut Vec<(&'a SubKey, &'a SubEntry)>) {
            let wild = !(first && dollar);
            if wild && let Some(h) = n.children.get("#") {
                out.extend(h.subs.iter());
            }
            let Some((l, rest)) = levels.split_first() else {
                out.extend(n.subs.iter());
                return;
            };
            if wild && let Some(p) = n.children.get("+") {
                walk(p, rest, false, dollar, out);
            }
            if let Some(c) = n.children.get(*l) {
                walk(c, rest, false, dollar, out);
            }
        }
        let levels: Vec<&str> = topic.split('/').collect();
        walk(&self.root, &levels, true, topic.starts_with('$'), out);
    }
}

// ===================================================================
// events (hooks)
// ===================================================================

pub const EV_CONNECT: u32 = 1;
pub const EV_DISCONNECT: u32 = 2;
pub const EV_PUBLISH: u32 = 4;
pub const EV_SUBSCRIBE: u32 = 8;
pub const EV_UNSUBSCRIBE: u32 = 16;
pub const EV_AUTH: u32 = 32;
pub const EV_INTERCEPT: u32 = 64;

pub fn event_bit(name: &str) -> Option<u32> {
    Some(match name {
        "connect" => EV_CONNECT,
        "disconnect" => EV_DISCONNECT,
        "publish" => EV_PUBLISH,
        "subscribe" => EV_SUBSCRIBE,
        "unsubscribe" => EV_UNSUBSCRIBE,
        "auth" => EV_AUTH,
        "intercept" => EV_INTERCEPT,
        _ => return None,
    })
}

const EVENT_CAP: usize = 100_000;

pub struct Events {
    pub mask: AtomicU32,
    pub q: Mutex<VecDeque<J>>,
    pub dropped: AtomicU64,
    asks: Mutex<HashMap<u64, oneshot::Sender<J>>>,
    next_ask: AtomicU64,
}

impl Events {
    fn new() -> Events {
        Events { mask: AtomicU32::new(0), q: Mutex::new(VecDeque::new()), dropped: AtomicU64::new(0), asks: Mutex::new(HashMap::new()), next_ask: AtomicU64::new(1) }
    }
    pub fn on(&self, bit: u32) -> bool {
        self.mask.load(Ordering::Relaxed) & bit != 0
    }
    pub fn push(&self, ev: J) {
        let mut q = lock(&self.q);
        if q.len() >= EVENT_CAP {
            q.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        q.push_back(ev);
    }
    pub fn take(&self, max: usize) -> Vec<J> {
        let mut q = lock(&self.q);
        let n = max.min(q.len());
        q.drain(..n).collect()
    }
    /// Asks the Fogu hook (an event with an "id" the Fogu side answers with
    /// `broker.reply`); `None` after `limit` or when the broker closes.
    pub async fn ask(&self, mut ev: J, limit: Duration) -> Option<J> {
        let id = self.next_ask.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        lock(&self.asks).insert(id, tx);
        ev["id"] = J::from(id);
        self.push(ev);
        let r = tokio::time::timeout(limit, rx).await;
        lock(&self.asks).remove(&id);
        match r {
            Ok(Ok(v)) => Some(v),
            _ => None,
        }
    }
    pub fn reply(&self, id: u64, v: J) -> bool {
        match lock(&self.asks).remove(&id) {
            Some(tx) => tx.send(v).is_ok(),
            None => false,
        }
    }
    fn cancel_all(&self) {
        lock(&self.asks).clear();
    }
}

// ===================================================================
// the broker
// ===================================================================

#[derive(Default)]
pub struct Stats {
    pub messages_in: AtomicU64,
    pub messages_out: AtomicU64,
    pub bytes_in: AtomicU64,
    pub bytes_out: AtomicU64,
    pub dropped: AtomicU64,
    pub connections: AtomicU64,
    pub rejected: AtomicU64,
}

#[derive(Default)]
pub struct State {
    pub sessions: HashMap<String, Session>,
    pub trie: Trie,
    pub retained: HashMap<String, Arc<Msg>>,
    shared_rr: HashMap<(String, String), usize>,
}

pub struct Broker {
    pub cfg: Config,
    pub st: Mutex<State>,
    pub events: Events,
    pub stats: Stats,
    pub started: Instant,
    pub stop: watch::Sender<bool>,
    pub closed: AtomicBool,
    pub live_conns: AtomicUsize,
    next_conn: AtomicU64,
    next_inline: AtomicU64,
    pub listeners: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// actual addresses: ("tcp" | "tls" | "ws" | "wss", "host:port")
    pub addrs: Mutex<Vec<(String, String)>>,
}

impl Broker {
    pub fn new(cfg: Config) -> Arc<Broker> {
        let (stop, _) = watch::channel(false);
        Arc::new(Broker {
            cfg,
            st: Mutex::new(State::default()),
            events: Events::new(),
            stats: Stats::default(),
            started: Instant::now(),
            stop,
            closed: AtomicBool::new(false),
            live_conns: AtomicUsize::new(0),
            next_conn: AtomicU64::new(1),
            next_inline: AtomicU64::new(1),
            listeners: Mutex::new(Vec::new()),
            addrs: Mutex::new(Vec::new()),
        })
    }

    pub fn conn_id(&self) -> u64 {
        self.next_conn.fetch_add(1, Ordering::Relaxed)
    }

    // ---------- routing ----------

    /// Stores (retain) and delivers one message; returns the number of deliveries.
    pub fn publish(&self, msg: Msg) -> usize {
        self.stats.messages_in.fetch_add(1, Ordering::Relaxed);
        let msg = Arc::new(msg);
        let mut st = lock(&self.st);
        if msg.retain {
            if msg.payload.is_empty() {
                st.retained.remove(&msg.topic);
            } else {
                st.retained.insert(msg.topic.clone(), msg.clone());
            }
        }
        self.route(&mut st, msg)
    }

    fn route(&self, st: &mut State, msg: Arc<Msg>) -> usize {
        let mut found = Vec::new();
        st.trie.matching(&msg.topic, &mut found);
        if found.is_empty() {
            return 0;
        }
        // one delivery per client (the highest QoS of its matching filters)
        let mut targets: HashMap<&str, (u8, bool, Vec<u32>)> = HashMap::new();
        let mut groups: HashMap<(&str, &str), Vec<(&str, &SubEntry)>> = HashMap::new();
        for ((group, client), e) in found {
            match group {
                Some(g) => groups.entry((g.as_str(), e.filter.as_str())).or_default().push((client.as_str(), e)),
                None => {
                    if e.opts.no_local && *client == msg.from {
                        continue;
                    }
                    let t = targets.entry(client.as_str()).or_insert((0, false, Vec::new()));
                    t.0 = t.0.max(e.opts.qos.min(msg.qos));
                    t.1 |= e.opts.retain_as_published && msg.retain;
                    if let Some(id) = e.sub_id {
                        t.2.push(id);
                    }
                }
            }
        }
        let mut picks: Vec<(String, u8, Vec<u32>)> = Vec::new();
        for ((g, f), mut members) in groups {
            members.sort_by(|a, b| a.0.cmp(b.0));
            // prefer connected members, round robin among them
            let online: Vec<&(&str, &SubEntry)> = members.iter().filter(|(c, _)| st.sessions.get(*c).is_some_and(|s| s.sink.is_some())).collect();
            let pool: Vec<&(&str, &SubEntry)> = if online.is_empty() { members.iter().collect() } else { online };
            let k = (g.to_string(), f.to_string());
            let i = st.shared_rr.get(&k).copied().unwrap_or(0);
            let (c, e) = pool[i % pool.len()];
            picks.push((c.to_string(), e.opts.qos.min(msg.qos), e.sub_id.into_iter().collect()));
            st.shared_rr.insert(k, i.wrapping_add(1));
        }
        let mut list: Vec<(String, Delivery)> = targets
            .into_iter()
            .map(|(c, (qos, retain, sub_ids))| (c.to_string(), Delivery { msg: msg.clone(), qos, retain, sub_ids }))
            .collect();
        for (c, qos, sub_ids) in picks {
            list.push((c, Delivery { msg: msg.clone(), qos, retain: false, sub_ids }));
        }
        let mut n = 0;
        for (c, d) in list {
            if self.deliver(st, &c, d) {
                n += 1;
            }
        }
        n
    }

    /// Hands one delivery to a session (connection, inline queue or the
    /// offline queue of a persistent session).
    pub fn deliver(&self, st: &mut State, client: &str, d: Delivery) -> bool {
        let Some(s) = st.sessions.get_mut(client) else {
            return false;
        };
        let ok = match &s.sink {
            Some(Sink::Net(tx)) => tx.send(Out::Deliver(d)).is_ok(),
            Some(Sink::Inline(q)) => {
                if !q.push(d) {
                    self.stats.dropped.fetch_add(1, Ordering::Relaxed);
                }
                true
            }
            None => {
                if d.qos == 0 {
                    false
                } else {
                    if s.pending.len() >= self.cfg.max_queued {
                        s.pending.pop_front();
                        self.stats.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                    s.pending.push_back(d);
                    return true;
                }
            }
        };
        if ok {
            self.stats.messages_out.fetch_add(1, Ordering::Relaxed);
        }
        ok
    }

    // ---------- subscriptions ----------

    /// Adds one subscription to a session; returns the retained messages to
    /// send (or None for an invalid filter).
    pub fn subscribe(&self, st: &mut State, client: &str, full: &str, opts: SubOpts, sub_id: Option<u32>) -> Option<Vec<Delivery>> {
        let (group, real) = codec::split_shared(full).ok()?;
        if !codec::valid_filter(&real) {
            return None;
        }
        let key = (group.clone(), client.to_string());
        let new = st.trie.insert(&real, key, SubEntry { opts, sub_id, filter: real.clone() });
        if let Some(s) = st.sessions.get_mut(client) {
            s.subs.insert(full.to_string(), (opts, sub_id));
        }
        let mut out = Vec::new();
        let send = group.is_none() && (opts.retain_handling == 0 || (opts.retain_handling == 1 && new));
        if send {
            let mut ret: Vec<&Arc<Msg>> = st.retained.values().filter(|m| codec::matches(&real, &m.topic) && !m.expired()).collect();
            ret.sort_by(|a, b| a.topic.cmp(&b.topic));
            for m in ret {
                out.push(Delivery { msg: m.clone(), qos: opts.qos.min(m.qos), retain: true, sub_ids: sub_id.into_iter().collect() });
            }
        }
        Some(out)
    }

    pub fn unsubscribe(&self, st: &mut State, client: &str, full: &str) -> bool {
        let Ok((group, real)) = codec::split_shared(full) else {
            return false;
        };
        if let Some(s) = st.sessions.get_mut(client) {
            s.subs.remove(full);
        }
        st.trie.remove(&real, &(group, client.to_string()))
    }

    /// Removes a session and all its subscriptions.
    pub fn drop_session(&self, st: &mut State, client: &str) {
        if let Some(s) = st.sessions.remove(client) {
            for f in s.subs.keys() {
                if let Ok((g, real)) = codec::split_shared(f) {
                    st.trie.remove(&real, &(g, client.to_string()));
                }
            }
        }
    }

    /// Sessions whose client left more than `expiry` seconds ago.
    pub fn expire_sessions(&self) {
        let mut st = lock(&self.st);
        let now = Instant::now();
        let gone: Vec<String> = st
            .sessions
            .values()
            .filter(|s| s.sink.is_none() && s.expiry != u32::MAX && s.gone_at.is_some_and(|t| now.duration_since(t).as_secs() >= s.expiry as u64))
            .map(|s| s.client_id.clone())
            .collect();
        for c in gone {
            self.drop_session(&mut st, &c);
        }
    }

    // ---------- inline subscriptions ----------

    /// A new inline subscription: a session of its own with a queue.
    pub fn inline_subscribe(&self, filters: &[String], opts: SubOpts, cap: usize) -> Result<(String, Arc<InlineQ>), String> {
        for f in filters {
            let ok = codec::split_shared(f).map(|(_, r)| codec::valid_filter(&r)).unwrap_or(false);
            if !ok {
                return Err(format!("invalid topic filter '{}'", f));
            }
        }
        let id = format!("$inline/{}", self.next_inline.fetch_add(1, Ordering::Relaxed));
        let q = Arc::new(InlineQ { q: Mutex::new(VecDeque::new()), cap: cap.max(1), closed: AtomicBool::new(false), dropped: AtomicU64::new(0) });
        let mut st = lock(&self.st);
        let mut s = Session::new(&id);
        s.sink = Some(Sink::Inline(q.clone()));
        s.expiry = u32::MAX;
        s.transport = "inline";
        st.sessions.insert(id.clone(), s);
        for f in filters {
            if let Some(ret) = self.subscribe(&mut st, &id, f, opts, None) {
                for d in ret {
                    self.deliver(&mut st, &id, d);
                }
            }
        }
        Ok((id, q))
    }

    pub fn inline_unsubscribe(&self, id: &str) {
        let mut st = lock(&self.st);
        if let Some(Sink::Inline(q)) = st.sessions.get(id).and_then(|s| s.sink.as_ref()) {
            q.closed.store(true, Ordering::Relaxed);
        }
        self.drop_session(&mut st, id);
    }

    // ---------- reports ----------

    pub fn stats_json(&self) -> J {
        let st = lock(&self.st);
        let mut clients = 0;
        let mut sessions = 0;
        let mut inline = 0;
        let mut pending = 0;
        for s in st.sessions.values() {
            if s.is_inline() {
                inline += 1;
                continue;
            }
            sessions += 1;
            if s.sink.is_some() {
                clients += 1;
            }
            pending += s.pending.len();
        }
        let ld = |a: &AtomicU64| a.load(Ordering::Relaxed);
        json!({
            "clients": clients,
            "sessions": sessions,
            "inlineSubscriptions": inline,
            "subscriptions": st.trie.count,
            "retained": st.retained.len(),
            "queued": pending,
            "messagesIn": ld(&self.stats.messages_in),
            "messagesOut": ld(&self.stats.messages_out),
            "bytesIn": ld(&self.stats.bytes_in),
            "bytesOut": ld(&self.stats.bytes_out),
            "dropped": ld(&self.stats.dropped),
            "connections": ld(&self.stats.connections),
            "rejected": ld(&self.stats.rejected),
            "eventsDropped": ld(&self.events.dropped),
            "uptime": self.started.elapsed().as_secs_f64(),
        })
    }

    pub fn clients_json(&self) -> J {
        let st = lock(&self.st);
        let mut list: Vec<&Session> = st.sessions.values().filter(|s| !s.is_inline()).collect();
        list.sort_by(|a, b| a.client_id.cmp(&b.client_id));
        J::Array(
            list.into_iter()
                .map(|s| {
                    let mut subs: Vec<&String> = s.subs.keys().collect();
                    subs.sort();
                    json!({
                        "clientId": s.client_id,
                        "username": s.username,
                        "address": s.address,
                        "transport": s.transport,
                        "version": s.version,
                        "connected": s.sink.is_some(),
                        "subscriptions": subs,
                        "queued": s.pending.len(),
                        "since": s.since,
                    })
                })
                .collect(),
        )
    }

    pub fn kick(&self, client: &str) -> bool {
        let st = lock(&self.st);
        match st.sessions.get(client).and_then(|s| s.sink.as_ref()) {
            Some(Sink::Net(tx)) => tx.send(Out::Kick(0x98)).is_ok(),
            _ => false,
        }
    }

    pub fn retained_list(&self, filter: &str) -> Vec<Arc<Msg>> {
        let st = lock(&self.st);
        let mut v: Vec<Arc<Msg>> = st.retained.values().filter(|m| codec::matches(filter, &m.topic)).cloned().collect();
        v.sort_by(|a, b| a.topic.cmp(&b.topic));
        v
    }

    /// Stops listeners and connections; inline subscriptions see `closed`.
    pub fn shutdown(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.stop.send(true);
        self.events.cancel_all();
        {
            let st = lock(&self.st);
            for s in st.sessions.values() {
                if let Some(Sink::Inline(q)) = &s.sink {
                    q.closed.store(true, Ordering::Relaxed);
                }
            }
        }
        let hs: Vec<_> = lock(&self.listeners).drain(..).collect();
        for h in &hs {
            h.abort();
        }
        // wait (briefly) until the ports are free and the connections ended
        crate::rt().block_on(async {
            for h in hs {
                let _ = h.await;
            }
            let t0 = Instant::now();
            while self.live_conns.load(Ordering::SeqCst) > 0 && t0.elapsed() < Duration::from_secs(2) {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(topic: &str, payload: &str, qos: u8, retain: bool) -> Msg {
        Msg { topic: topic.into(), payload: payload.as_bytes().to_vec(), qos, retain, props: Props::default(), from: "t".into(), expires: None }
    }

    fn drain(q: &InlineQ) -> Vec<String> {
        lock(&q.q).drain(..).map(|d| format!("{}={}", d.msg.topic, String::from_utf8_lossy(&d.msg.payload))).collect()
    }

    #[test]
    fn inline_routing_wildcards_and_retained() {
        let b = Broker::new(Config::default());
        let (_a, qa) = b.inline_subscribe(&["a/+/c".into()], SubOpts { qos: 1, ..Default::default() }, 100).unwrap();
        let (_h, qh) = b.inline_subscribe(&["a/#".into()], SubOpts::default(), 100).unwrap();
        assert_eq!(b.publish(msg("a/b/c", "1", 1, false)), 2);
        assert_eq!(b.publish(msg("a/x", "2", 0, true)), 1);
        assert_eq!(b.publish(msg("$SYS/x", "3", 0, false)), 0);
        assert_eq!(drain(&qa), vec!["a/b/c=1"]);
        assert_eq!(drain(&qh), vec!["a/b/c=1", "a/x=2"]);
        // a new subscription gets the retained message
        let (id, q) = b.inline_subscribe(&["a/x".into()], SubOpts::default(), 100).unwrap();
        assert_eq!(drain(&q), vec!["a/x=2"]);
        b.inline_unsubscribe(&id);
        assert!(q.closed.load(Ordering::Relaxed));
        // an empty retained message clears it
        b.publish(msg("a/x", "", 0, true));
        assert_eq!(lock(&b.st).retained.len(), 0);
        assert!(b.inline_subscribe(&["a/#/b".into()], SubOpts::default(), 1).is_err());
    }

    #[test]
    fn shared_subscriptions_round_robin() {
        let b = Broker::new(Config::default());
        let (_x, qx) = b.inline_subscribe(&["$share/g/jobs/#".into()], SubOpts::default(), 100).unwrap();
        let (_y, qy) = b.inline_subscribe(&["$share/g/jobs/#".into()], SubOpts::default(), 100).unwrap();
        for i in 0..10 {
            b.publish(msg("jobs/1", &i.to_string(), 0, false));
        }
        assert_eq!(drain(&qx).len(), 5);
        assert_eq!(drain(&qy).len(), 5);
    }

    #[test]
    fn queue_cap_drops_oldest() {
        let b = Broker::new(Config::default());
        let (_x, q) = b.inline_subscribe(&["t".into()], SubOpts::default(), 3).unwrap();
        for i in 0..5 {
            b.publish(msg("t", &i.to_string(), 0, false));
        }
        assert_eq!(drain(&q), vec!["t=2", "t=3", "t=4"]);
        assert_eq!(q.dropped.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn acl_rules() {
        let mut cfg = Config::default();
        cfg.acl.insert("dev".into(), Rule { publish: vec!["sensors/%c/#".into()], subscribe: vec!["cmd/#".into()] });
        let r = cfg.rule_for(Some("dev"));
        assert!(may_publish(&r, Some("dev"), "c1", "sensors/c1/t"));
        assert!(!may_publish(&r, Some("dev"), "c1", "sensors/c2/t"));
        assert!(may_subscribe(&r, Some("dev"), "c1", "cmd/+"));
        assert!(!may_subscribe(&r, Some("dev"), "c1", "#"));
        // users without a rule (and no "*") get nothing
        let other = cfg.rule_for(Some("x"));
        assert!(!may_publish(&other, Some("x"), "c", "a"));
        assert!(Config::default().rule_for(Some("x")).is_none());
    }
}
