//! Native core of the Fogu `hardware` library: serial ports, Modbus (TCP and
//! RTU, client and server), raw USB and HDMI-CEC.
//!
//! Fogu reaches this library only through `fogu:ffi`, whose calls take at most
//! 4 mixed or 8 integer arguments. Instead of one C symbol per function, the
//! library exports a tiny generic ABI (see `include/fogu_hardware.h`):
//!
//! - `fhw_call(request_json) -> response_json` runs one operation:
//!   `{"op": "port.readLine", "args": [...]}` → `{"ok": value}` or
//!   `{"err": "message"}` (an operational error: the Fogu side returns an
//!   `error` value) or `{"fatal": "message"}` (a programming error: the Fogu
//!   side stops the program, like the old native modules did).
//! - native objects (ports, Modbus clients and servers, USB devices and
//!   interfaces, CEC adapters) live in a handle registry and travel as
//!   `{"$h": id, "$t": "port" | "client" | "server" | "device" | "interface" | "cec", …}`.
//! - `fhw_release(handle)` frees (closes) one, `fhw_count()` counts the live ones.
//!
//! Binary data travels as `{"$b": "<hex>"}` and floats JSON cannot hold as
//! `{"$f": "nan" | "inf" | "-inf"}` (both ways; a response holding either also
//! has `"s": 1`), durations from Fogu as `{"$d": nanoseconds}` (an int is
//! milliseconds).
//!
//! Blocking operations (reads, Modbus requests, USB transfers, CEC messages)
//! can run on a worker thread: a request with `"wait": ms` returns the result
//! if it is ready within `ms`, otherwise `{"job": id}`; `{"op": "job.wait",
//! "args": [id, ms]}` then waits again. The Fogu side yields to its other
//! tasks between waits, so a slow device does not freeze them.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::Duration;

pub use serde_json::Value as J;
use serde_json::{Map, json};

/// Marks an error message as operational (returned to Fogu as an `error`
/// value) — the same convention as the old `fogu:*` native modules.
pub const ERR_PREFIX: &str = "\u{1}error-value:";

macro_rules! io_err {
    ($($t:tt)*) => {
        format!("{}{}", $crate::ERR_PREFIX, format!($($t)*))
    };
}

pub mod hdmi;
pub mod modbus;
pub mod serial;
pub mod usb;

pub type R = Result<J, String>;

// ===================================================================
// handle registry
// ===================================================================

pub enum Obj {
    Port(serial::PortObj),
    Client(modbus::Client),
    Server(modbus::Server),
    Device(usb::Device),
    Interface(usb::Interface),
    Cec(hdmi::Cec),
}

impl Obj {
    fn tag(&self) -> &'static str {
        match self {
            Obj::Port(_) => "port",
            Obj::Client(_) => "client",
            Obj::Server(_) => "server",
            Obj::Device(_) => "device",
            Obj::Interface(_) => "interface",
            Obj::Cec(_) => "cec",
        }
    }
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static REG: LazyLock<Mutex<HashMap<u64, Arc<Obj>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn reg() -> std::sync::MutexGuard<'static, HashMap<u64, Arc<Obj>>> {
    REG.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stores an object and returns its handle with the fields the Fogu wrapper keeps.
pub fn put(o: Obj, fields: Vec<(&str, J)>) -> J {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut m = Map::new();
    m.insert("$h".into(), J::from(id));
    m.insert("$t".into(), J::from(o.tag()));
    for (k, v) in fields {
        m.insert(k.into(), v);
    }
    reg().insert(id, Arc::new(o));
    J::Object(m)
}

/// The handle id of `{"$h": id, …}`.
pub fn handle_id(v: &J) -> Option<u64> {
    v.as_object()?.get("$h")?.as_u64()
}

/// The object behind a handle (`None`: not a handle, or already released/closed).
pub fn get(v: &J) -> Option<Arc<Obj>> {
    let id = handle_id(v)?;
    reg().get(&id).cloned()
}

/// Removes one object. Work still running on it (another thread) keeps it
/// alive until it finishes; then it is dropped (ports, sockets and child
/// processes are closed, server threads stop).
fn release(id: u64) -> bool {
    let o = reg().remove(&id);
    o.is_some()
}

fn count() -> u64 {
    reg().len() as u64
}

// ===================================================================
// JSON value helpers (the old modules worked on Fogu values)
// ===================================================================

thread_local! {
    static OUT: std::cell::RefCell<CString> = std::cell::RefCell::new(CString::default());
}

/// Bytes as `{"$b": hex}` (a Fogu buffer).
pub fn bytes_value(b: &[u8]) -> J {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{:02x}", x));
    }
    json!({ "$b": s })
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn marker<'a>(v: &'a J, key: &str) -> Option<&'a J> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    o.get(key)
}

/// The bytes of a `{"$b": hex}` buffer.
pub fn buffer_of(v: &J) -> Option<Vec<u8>> {
    hex_decode(marker(v, "$b")?.as_str()?)
}

/// Bytes from a str (UTF-8), a buffer or a list of ints 0..255.
pub fn bytes_of(v: &J, what: &str) -> Result<Vec<u8>, String> {
    if let Some(b) = buffer_of(v) {
        return Ok(b);
    }
    match v {
        J::String(s) => Ok(s.as_bytes().to_vec()),
        J::Array(l) => l
            .iter()
            .map(|b| match b.as_i64() {
                Some(n) if (0..=255).contains(&n) && !is_float(b) => Ok(n as u8),
                _ => Err(format!("{}: byte lists must hold ints 0..255", what)),
            })
            .collect(),
        other => Err(format!("{}: expected str or a list of bytes, got '{}'", what, type_name(other))),
    }
}

/// A duration (`250ms`, sent as `{"$d": ns}`) or a number of milliseconds.
pub fn duration_arg(v: &J, what: &str) -> Result<Duration, String> {
    if let Some(ns) = marker(v, "$d").and_then(J::as_i64)
        && ns >= 0 {
            return Ok(Duration::from_nanos(ns as u64));
        }
    match int_of(v) {
        Some(ms) if ms >= 0 => Ok(Duration::from_millis(ms as u64)),
        _ => Err(format!("{} expects a duration (e.g. 500ms) or int ms >= 0, got '{}'", what, type_name(v))),
    }
}

pub fn is_float(v: &J) -> bool {
    matches!(v, J::Number(n) if n.is_f64()) || special_float(v).is_some()
}

/// `{"$f": "nan" | "inf" | "-inf"}` (floats JSON cannot hold) → the float.
pub fn special_float(v: &J) -> Option<f64> {
    match marker(v, "$f")?.as_str()? {
        "nan" => Some(f64::NAN),
        "inf" => Some(f64::INFINITY),
        "-inf" => Some(f64::NEG_INFINITY),
        _ => None,
    }
}

/// A float as JSON; NaN and ±inf become `{"$f": …}` markers.
pub fn fnum(f: f64) -> J {
    match serde_json::Number::from_f64(f) {
        Some(n) => J::Number(n),
        None => json!({ "$f": if f.is_nan() { "nan" } else if f > 0.0 { "inf" } else { "-inf" } }),
    }
}

/// A number (int or float).
pub fn num_of(v: &J) -> Option<f64> {
    match v {
        J::Number(n) => n.as_f64(),
        _ => special_float(v),
    }
}

/// An int (not a float, not a bool).
pub fn int_of(v: &J) -> Option<i64> {
    match v {
        J::Number(n) if !n.is_f64() => n.as_i64(),
        _ => None,
    }
}

/// Fogu's name for a value's type (for error messages).
pub fn type_name(v: &J) -> String {
    match v {
        J::Null => "nil".into(),
        J::Bool(_) => "bool".into(),
        J::Number(n) if n.is_f64() => "float".into(),
        J::Number(_) => "int".into(),
        J::String(_) => "str".into(),
        J::Array(_) => "list".into(),
        J::Object(o) => {
            if marker(v, "$b").is_some() {
                return "buffer".into();
            }
            if marker(v, "$d").is_some() {
                return "duration".into();
            }
            if special_float(v).is_some() {
                return "float".into();
            }
            if o.contains_key("$h") {
                return "struct".into();
            }
            "map".into()
        }
    }
}

/// Fogu's `display_float`: integral floats keep one decimal.
pub fn display_float(n: f64) -> String {
    if n.is_finite() && n.fract() == 0.0 { format!("{:.1}", n) } else { n.to_string() }
}

/// Fogu's `to_display_string` (what `print` shows).
pub fn display(v: &J) -> String {
    match v {
        J::Null => "nil".into(),
        J::Bool(b) => b.to_string(),
        J::Number(n) if n.is_f64() => display_float(n.as_f64().unwrap_or(0.0)),
        J::Number(n) => n.to_string(),
        J::String(s) => s.clone(),
        J::Array(l) => format!("[{}]", l.iter().map(display).collect::<Vec<_>>().join(", ")),
        J::Object(o) => {
            if let Some(b) = buffer_of(v) {
                return format!("<buffer {} bytes>", b.len());
            }
            if let Some(ns) = marker(v, "$d").and_then(J::as_i64) {
                return format!("{}ms", ns / 1_000_000);
            }
            if let Some(f) = special_float(v) {
                return f.to_string();
            }
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            format!("{{{}}}", keys.iter().map(|k| format!("{}: {}", k, display(&o[*k]))).collect::<Vec<_>>().join(", "))
        }
    }
}

/// Fogu truthiness: only `false` and `nil` are falsy.
pub fn truthy(v: &J) -> bool {
    !matches!(v, J::Null | J::Bool(false))
}

/// Optional argument `i` (missing or `nil` → `None`).
pub fn opt_arg(a: &[J], i: usize) -> Option<&J> {
    a.get(i).filter(|v| !v.is_null())
}

pub fn str_arg(a: &[J], i: usize, what: &str) -> Result<String, String> {
    match a.get(i) {
        Some(J::String(s)) => Ok(s.clone()),
        Some(other) => Err(format!("{}: argument {} must be str, got '{}'", what, i + 1, type_name(other))),
        None => Err(format!("{}: missing argument {}", what, i + 1)),
    }
}

pub fn max_args(a: &[J], max: usize, what: &str) -> Result<(), String> {
    if a.len() > max {
        return Err(format!("{} expects at most {} arguments, got {}", what, max, a.len()));
    }
    Ok(())
}

/// The options map (a JSON object that is not a handle/buffer/duration marker).
pub fn opts_map(v: Option<&J>) -> Option<&Map<String, J>> {
    let o = v?.as_object()?;
    if o.contains_key("$h") || marker(v?, "$b").is_some() || marker(v?, "$d").is_some() || special_float(v?).is_some() {
        return None;
    }
    Some(o)
}

pub fn is_map(v: &J) -> bool {
    opts_map(Some(v)).is_some()
}

pub fn str_list<I: IntoIterator<Item = String>>(it: I) -> J {
    J::Array(it.into_iter().map(J::from).collect())
}

/// Whether a value holds a buffer or a special float (the Fogu side must then decode it).
fn has_bytes(v: &J) -> bool {
    match v {
        J::Array(l) => l.iter().any(has_bytes),
        J::Object(o) => o.contains_key("$b") || o.contains_key("$f") || o.values().any(has_bytes),
        _ => false,
    }
}

// ===================================================================
// dispatch
// ===================================================================

/// Runs one operation and returns the response (`{"ok"}`, `{"err"}` or `{"fatal"}`).
fn run_op(op: &str, args: &[J]) -> J {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dispatch(op, args)));
    match r {
        Ok(Ok(v)) => {
            if has_bytes(&v) {
                json!({ "ok": v, "s": 1 })
            } else {
                json!({ "ok": v })
            }
        }
        Ok(Err(e)) => match e.strip_prefix(ERR_PREFIX) {
            Some(m) => json!({ "err": m }),
            None => json!({ "fatal": e }),
        },
        Err(p) => {
            let msg = p
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "unknown panic".into());
            json!({ "fatal": format!("{}: internal error: {}", op, msg) })
        }
    }
}

fn encode(resp: &J) -> String {
    serde_json::to_string(resp).unwrap_or_else(|_| "{\"fatal\":\"hardware: cannot encode the response\"}".into())
}

// ---------- jobs: blocking operations on worker threads ----------

struct Job {
    done: Mutex<Option<String>>,
    cv: Condvar,
}

static JOBS: LazyLock<Mutex<HashMap<u64, Arc<Job>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_JOB: AtomicU64 = AtomicU64::new(1);

fn jobs() -> std::sync::MutexGuard<'static, HashMap<u64, Arc<Job>>> {
    JOBS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Waits up to `ms` for a job: its response, or `{"job": id}` while it runs.
fn wait_job(id: u64, ms: u64) -> String {
    let Some(job) = jobs().get(&id).cloned() else {
        return encode(&json!({ "fatal": format!("hardware: unknown job {}", id) }));
    };
    let guard = job.done.lock().unwrap_or_else(|e| e.into_inner());
    let (mut guard, _) = job
        .cv
        .wait_timeout_while(guard, Duration::from_millis(ms), |d| d.is_none())
        .unwrap_or_else(|e| e.into_inner());
    match guard.take() {
        Some(out) => {
            drop(guard);
            jobs().remove(&id);
            out
        }
        None => format!("{{\"job\":{}}}", id),
    }
}

// A pool of worker threads: starting a thread per operation costs far more
// than most operations (a Modbus request on localhost takes ~0.3 ms). Idle
// workers wait for work and exit after a minute without any.

type Task = Box<dyn FnOnce() + Send>;

struct Pool {
    queue: std::collections::VecDeque<Task>,
    idle: usize,
}

static POOL: LazyLock<(Mutex<Pool>, Condvar)> = LazyLock::new(|| (Mutex::new(Pool { queue: Default::default(), idle: 0 }), Condvar::new()));

fn worker() {
    let (m, cv) = &*POOL;
    let mut p = m.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(task) = p.queue.pop_front() {
            drop(p);
            task();
            p = m.lock().unwrap_or_else(|e| e.into_inner());
            continue;
        }
        p.idle += 1;
        let (q, t) = cv.wait_timeout_while(p, Duration::from_secs(60), |p| p.queue.is_empty()).unwrap_or_else(|e| e.into_inner());
        p = q;
        p.idle -= 1;
        if t.timed_out() && p.queue.is_empty() {
            return;
        }
    }
}

/// Runs `task` on an idle worker, or a new one (operations may block for long:
/// they never wait for each other).
fn submit(task: Task) -> Result<(), String> {
    let (m, cv) = &*POOL;
    let mut p = m.lock().unwrap_or_else(|e| e.into_inner());
    let spawn = p.idle <= p.queue.len();
    p.queue.push_back(task);
    drop(p);
    if spawn && let Err(e) = std::thread::Builder::new().name("fogu-hardware".into()).spawn(worker) {
        // nobody would run it
        let mut p = m.lock().unwrap_or_else(|e| e.into_inner());
        if p.idle == 0 {
            p.queue.pop_back();
            return Err(format!("hardware: cannot start a worker thread: {}", e));
        }
    }
    cv.notify_one();
    Ok(())
}

/// Starts `op` on a worker thread and waits up to `ms` for it.
fn start_job(op: String, args: Vec<J>, ms: u64) -> String {
    let id = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
    let job = Arc::new(Job { done: Mutex::new(None), cv: Condvar::new() });
    jobs().insert(id, Arc::clone(&job));
    let j = Arc::clone(&job);
    let task: Task = Box::new(move || {
        let out = encode(&run_op(&op, &args));
        *j.done.lock().unwrap_or_else(|e| e.into_inner()) = Some(out);
        j.cv.notify_all();
    });
    if let Err(e) = submit(task) {
        jobs().remove(&id);
        return encode(&json!({ "err": e }));
    }
    wait_job(id, ms)
}

/// Runs one request; the result is the response JSON (as text).
pub fn call_json(request: &str) -> String {
    let req = match serde_json::from_str::<J>(request) {
        Err(e) => return encode(&json!({ "fatal": format!("hardware: invalid request JSON: {}", e) })),
        Ok(r) => r,
    };
    let op = req.get("op").and_then(J::as_str).unwrap_or("").to_string();
    let args: Vec<J> = match req.get("args") {
        Some(J::Array(a)) => a.clone(),
        _ => Vec::new(),
    };
    if op == "job.wait" {
        let id = args.first().and_then(J::as_u64).unwrap_or(0);
        let ms = args.get(1).and_then(J::as_u64).unwrap_or(10);
        return wait_job(id, ms);
    }
    match req.get("wait").and_then(J::as_u64) {
        Some(ms) => start_job(op, args, ms),
        None => encode(&run_op(&op, &args)),
    }
}

fn split_this<'a>(a: &'a [J], what: &str) -> Result<(&'a J, &'a [J]), String> {
    a.split_first().ok_or_else(|| format!("{}: missing the object", what))
}

fn dispatch(op: &str, a: &[J]) -> R {
    let (area, name) = op.split_once('.').unwrap_or((op, ""));
    match area {
        "serial" => serial::module(name, a),
        "port" => {
            let (this, rest) = split_this(a, "port")?;
            serial::method(this, name, rest)
        }
        "modbus" => modbus::module(name, a),
        "client" => {
            let (this, rest) = split_this(a, "client")?;
            modbus::client_method(this, name, rest)
        }
        "server" => {
            let (this, rest) = split_this(a, "server")?;
            modbus::server_method(this, name, rest)
        }
        "usb" => usb::module(name, a),
        "device" => {
            let (this, rest) = split_this(a, "device")?;
            usb::device_method(this, name, rest)
        }
        "interface" => {
            let (this, rest) = split_this(a, "interface")?;
            usb::interface_method(this, name, rest)
        }
        "hdmi" => hdmi::module(name, a),
        "cec" => {
            let (this, rest) = split_this(a, "cec")?;
            hdmi::method(this, name, rest)
        }
        "handle" => match name {
            "release" => Ok(J::Bool(a.first().and_then(|v| handle_id(v).or_else(|| v.as_u64())).is_some_and(release))),
            "count" => Ok(J::from(count())),
            "releaseAll" => {
                let all: Vec<Arc<Obj>> = {
                    let mut r = reg();
                    r.drain().map(|(_, o)| o).collect()
                };
                let n = all.len();
                drop(all);
                Ok(J::from(n))
            }
            "version" => Ok(J::from(env!("CARGO_PKG_VERSION"))),
            _ => Err(format!("hardware: unknown operation '{}'", op)),
        },
        _ => Err(format!("hardware: unknown operation '{}'", op)),
    }
}

// ===================================================================
// C ABI
// ===================================================================

/// Runs one JSON request. The returned string belongs to the library and stays
/// valid until the next `fhw_call` on the same thread (do not free it).
///
/// # Safety
/// `request` must be NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fhw_call(request: *const c_char) -> *const c_char {
    let text = if request.is_null() {
        String::new()
    } else {
        // SAFETY: the caller passes a NUL-terminated string (see the header).
        unsafe { CStr::from_ptr(request) }.to_string_lossy().into_owned()
    };
    let out = std::panic::catch_unwind(|| call_json(&text)).unwrap_or_else(|_| "{\"fatal\":\"hardware: internal error\"}".into());
    // JSON never contains a raw NUL (it is escaped as \u0000)
    let c = CString::new(out).unwrap_or_else(|_| CString::new("{\"fatal\":\"hardware: NUL in response\"}").unwrap());
    OUT.with(|o| {
        *o.borrow_mut() = c;
        o.borrow().as_ptr()
    })
}

/// Releases one native object (closes ports, connections, servers, devices).
/// Unknown handles are ignored.
#[unsafe(no_mangle)]
pub extern "C" fn fhw_release(handle: u64) {
    let _ = std::panic::catch_unwind(|| release(handle));
}

/// How many native objects are alive (for leak checks).
#[unsafe(no_mangle)]
pub extern "C" fn fhw_count() -> u64 {
    std::panic::catch_unwind(count).unwrap_or(0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// the registry is global: tests that count handles run one at a time
    pub static LOCK: Mutex<()> = Mutex::new(());

    pub fn call(req: &str) -> J {
        let c = CString::new(req).unwrap();
        // SAFETY: a valid C string; the result is read before the next call.
        let out = unsafe { CStr::from_ptr(fhw_call(c.as_ptr())) }.to_str().unwrap().to_string();
        serde_json::from_str(&out).unwrap()
    }

    #[test]
    fn bad_requests_are_fatal() {
        assert!(call("not json").get("fatal").is_some());
        assert!(call(r#"{"op":"nope.x","args":[]}"#).get("fatal").is_some());
        assert!(call(r#"{"op":"port.read","args":[]}"#).get("fatal").is_some());
        assert_eq!(call(r#"{"op":"handle.version","args":[]}"#), json!({ "ok": env!("CARGO_PKG_VERSION") }));
    }

    #[test]
    fn bytes_and_durations() {
        assert_eq!(bytes_value(&[1, 2, 255]), json!({ "$b": "0102ff" }));
        assert_eq!(bytes_of(&json!({ "$b": "0102ff" }), "t").unwrap(), vec![1, 2, 255]);
        assert_eq!(bytes_of(&json!("hi"), "t").unwrap(), b"hi".to_vec());
        assert_eq!(bytes_of(&json!([1, 2]), "t").unwrap(), vec![1, 2]);
        assert!(bytes_of(&json!([256]), "t").is_err());
        assert_eq!(duration_arg(&json!({ "$d": 1_500_000 }), "t").unwrap(), Duration::from_micros(1500));
        assert_eq!(duration_arg(&json!(20), "t").unwrap(), Duration::from_millis(20));
        assert!(duration_arg(&json!("x"), "t").is_err());
        assert_eq!(type_name(&json!({ "$b": "" })), "buffer");
        assert_eq!(display(&json!([1, 2.0, "a", null])), "[1, 2.0, a, nil]");
    }

    #[test]
    fn jobs_return_now_or_later() {
        // a quick operation answers within the wait
        let r = call(r#"{"op":"modbus.toInt16","args":[65535],"wait":1000}"#);
        assert_eq!(r, json!({ "ok": -1 }));
        // a slow one: a pending job, then its result
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let before = fhw_count();
        // connecting through a job (answers within the wait)
        let srv = call(r#"{"op":"modbus.server","args":["127.0.0.1:0"]}"#);
        let port = srv["ok"]["port"].as_i64().unwrap();
        let h = srv["ok"]["$h"].as_u64().unwrap();
        let c = call(&format!(r#"{{"op":"modbus.connect","args":["127.0.0.1:{}"],"wait":2000}}"#, port));
        let ch = c["ok"]["$h"].as_u64().unwrap();
        // a server for unit 3 ignores requests for unit 1: the request times out after 300 ms
        let srv2 = call(r#"{"op":"modbus.server","args":["127.0.0.1:0",{"unit":3}]}"#);
        let p2 = srv2["ok"]["port"].as_i64().unwrap();
        let c2 = call(&format!(r#"{{"op":"modbus.connect","args":["127.0.0.1:{}",{{"timeout":300}}]}}"#, p2));
        let c2h = c2["ok"]["$h"].as_u64().unwrap();
        let pending = call(&format!(r#"{{"op":"client.readHolding","args":[{{"$h":{}}},1,0,1],"wait":5}}"#, c2h));
        let id = pending["job"].as_u64().expect("a pending job");
        let mut r = call(&format!(r#"{{"op":"job.wait","args":[{},5]}}"#, id));
        while r.get("job").is_some() {
            r = call(&format!(r#"{{"op":"job.wait","args":[{},50]}}"#, id));
        }
        assert_eq!(r, json!({ "err": "modbus: timed out waiting for the response" }));
        for x in [h, ch, srv2["ok"]["$h"].as_u64().unwrap(), c2h] {
            fhw_release(x);
        }
        assert_eq!(fhw_count(), before);
        assert!(call(r#"{"op":"job.wait","args":[999999,1]}"#).get("fatal").is_some());
    }
}
