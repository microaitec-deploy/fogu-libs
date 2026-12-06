//! Native core of the Fogu `datascience` library.
//!
//! Fogu reaches this library only through `fogu:ffi`, whose calls take at most
//! 4 mixed or 8 integer arguments. Instead of one C symbol per function, the
//! library exports a tiny generic ABI (see `include/fogu_datascience.h`):
//!
//! - `fds_call(request_json) -> response_json` runs one operation:
//!   `{"op": "array.add", "args": [...]}` → `{"ok": value}` or
//!   `{"err": "message"}` (an operational error: the Fogu side returns an
//!   `error` value) or `{"fatal": "message"}` (a programming error: the Fogu
//!   side stops the program, like the old native modules did).
//! - native objects (arrays, frames, models, scalers) live in a handle registry
//!   and travel as `{"$h": id, "$t": "array" | "frame" | "model" | "scaler", …}`.
//! - `fds_release(handle)` frees one, `fds_count()` counts the live ones.
//!
//! Floats that JSON cannot carry (NaN, ±inf) travel as `{"$f": "nan" | "inf" | "-inf"}`;
//! the response then also has `"s": 1` so the Fogu side knows it must restore them.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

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

pub mod array;
pub mod frame;
pub mod ml;

pub type R = Result<J, String>;

// ===================================================================
// handle registry
// ===================================================================

pub enum Obj {
    Array(array::A),
    Frame(frame::Frame),
    Model(Box<ml::Saved>),
    Scaler(ml::Scaler),
}

impl Obj {
    fn tag(&self) -> &'static str {
        match self {
            Obj::Array(_) => "array",
            Obj::Frame(_) => "frame",
            Obj::Model(_) => "model",
            Obj::Scaler(_) => "scaler",
        }
    }
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static REG: LazyLock<Mutex<HashMap<u64, Arc<Obj>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn reg() -> std::sync::MutexGuard<'static, HashMap<u64, Arc<Obj>>> {
    REG.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stores an object and returns its handle (with the fields the Fogu wrapper keeps).
pub fn put(o: Obj) -> J {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut m = Map::new();
    m.insert("$h".into(), J::from(id));
    m.insert("$t".into(), J::from(o.tag()));
    match &o {
        Obj::Array(a) => {
            m.insert("shape".into(), J::from(a.shape().to_vec()));
            m.insert("ndim".into(), J::from(a.ndim()));
            m.insert("size".into(), J::from(a.len()));
        }
        Obj::Frame(f) => {
            m.insert("columns".into(), J::from(f.names.clone()));
            m.insert("rows".into(), J::from(f.rows()));
        }
        Obj::Model(s) => {
            m.insert("kind".into(), J::from(s.kind.clone()));
            m.insert("features".into(), J::from(s.features));
            m.insert("classes".into(), J::Array(s.labels.clone()));
        }
        Obj::Scaler(s) => {
            let l = |v: &Vec<f64>| J::Array(v.iter().map(|x| fnum(*x)).collect());
            m.insert("mean".into(), l(&s.mean));
            m.insert("std".into(), l(&s.std));
            m.insert("min".into(), l(&s.min));
            m.insert("max".into(), l(&s.max));
        }
    }
    reg().insert(id, Arc::new(o));
    J::Object(m)
}

/// The handle id of `{"$h": id, …}`.
pub fn handle_id(v: &J) -> Option<u64> {
    v.as_object()?.get("$h")?.as_u64()
}

/// The object behind a handle (`None`: not a handle, or already released).
pub fn get(v: &J) -> Option<Arc<Obj>> {
    let id = handle_id(v)?;
    reg().get(&id).cloned()
}

/// Mutable access to one stored object (copied first when an operation still holds it).
pub fn with_mut<T>(v: &J, f: impl FnOnce(&mut Obj) -> T) -> Option<T> {
    let id = handle_id(v)?;
    let mut r = reg();
    let slot = r.get_mut(&id)?;
    if Arc::get_mut(slot).is_none() {
        // only arrays are ever changed in place
        if let Obj::Array(a) = &**slot {
            *slot = Arc::new(Obj::Array(a.clone()));
        } else {
            return None;
        }
    }
    Some(f(Arc::get_mut(slot).unwrap()))
}

fn release(id: u64) -> bool {
    reg().remove(&id).is_some()
}

fn count() -> u64 {
    reg().len() as u64
}

// ===================================================================
// JSON value helpers (the old modules worked on Fogu values)
// ===================================================================

thread_local! {
    static SPECIAL: Cell<bool> = const { Cell::new(false) };
    static OUT: RefCell<CString> = RefCell::new(CString::default());
}

/// A float as JSON; NaN and ±inf become `{"$f": …}` markers.
pub fn fnum(f: f64) -> J {
    match serde_json::Number::from_f64(f) {
        Some(n) => J::Number(n),
        None => {
            SPECIAL.with(|s| s.set(true));
            let t = if f.is_nan() {
                "nan"
            } else if f > 0.0 {
                "inf"
            } else {
                "-inf"
            };
            json!({ "$f": t })
        }
    }
}

/// An integral float as an int (like the old modules' `number_value`).
pub fn number_value(f: f64) -> J {
    if f.fract() == 0.0 && f.abs() < 9e15 { J::from(f as i64) } else { fnum(f) }
}

/// `{"$f": "nan"}` → NaN.
pub fn special_float(v: &J) -> Option<f64> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    match o.get("$f")?.as_str()? {
        "nan" => Some(f64::NAN),
        "inf" => Some(f64::INFINITY),
        "-inf" => Some(f64::NEG_INFINITY),
        _ => None,
    }
}

pub fn is_float(v: &J) -> bool {
    matches!(v, J::Number(n) if n.is_f64()) || special_float(v).is_some()
}

pub fn is_int(v: &J) -> bool {
    matches!(v, J::Number(n) if !n.is_f64())
}

pub fn is_num(v: &J) -> bool {
    is_int(v) || is_float(v)
}

/// A number (ints, floats and bools as 1/0).
pub fn num(v: &J) -> Option<f64> {
    match v {
        J::Number(n) => n.as_f64(),
        J::Bool(b) => Some(*b as i32 as f64),
        J::Object(_) => special_float(v),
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
        J::Object(o) => match o.get("$t").and_then(J::as_str) {
            Some("array") => "Array".into(),
            Some("frame") => "DataFrame".into(),
            Some("model") => "Model".into(),
            Some("scaler") => "Scaler".into(),
            _ if special_float(v).is_some() => "float".into(),
            _ => "map".into(),
        },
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
            if let Some(f) = special_float(v) {
                return display_float(f);
            }
            if let Some(t) = o.get("$t").and_then(J::as_str) {
                if o.contains_key("$h") {
                    return format!("<{}>", t);
                }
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

/// A stable text key for grouping and comparing (JSON, map keys sorted).
pub fn key(v: &J) -> String {
    serde_json::to_string(v).unwrap_or_default()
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

pub fn min_args(a: &[J], min: usize, what: &str) -> Result<(), String> {
    if a.len() < min {
        return Err(format!("{} expects at least {} arguments, got {}", what, min, a.len()));
    }
    Ok(())
}

// ===================================================================
// dispatch
// ===================================================================

/// Runs one request; the result is the response JSON (as text).
pub fn call_json(request: &str) -> String {
    SPECIAL.with(|s| s.set(false));
    let resp = match serde_json::from_str::<J>(request) {
        Err(e) => json!({ "fatal": format!("datascience: invalid request JSON: {}", e) }),
        Ok(req) => {
            let op = req.get("op").and_then(J::as_str).unwrap_or("").to_string();
            let args: Vec<J> = match req.get("args") {
                Some(J::Array(a)) => a.clone(),
                _ => Vec::new(),
            };
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dispatch(&op, &args)));
            match r {
                Ok(Ok(v)) => json!({ "ok": v }),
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
    };
    let mut resp = resp;
    if SPECIAL.with(|s| s.get()) {
        if let J::Object(m) = &mut resp {
            m.insert("s".into(), J::from(1));
        }
    }
    serde_json::to_string(&resp).unwrap_or_else(|_| "{\"fatal\":\"datascience: cannot encode the response\"}".into())
}

fn dispatch(op: &str, a: &[J]) -> R {
    let (area, name) = op.split_once('.').unwrap_or((op, ""));
    match area {
        "np" => array::module(name, a),
        "array" => {
            let (this, rest) = a.split_first().ok_or("array: missing the array")?;
            array::method(this, name, rest)
        }
        "df" => frame::module(name, a),
        "frame" => {
            let (this, rest) = a.split_first().ok_or("frame: missing the frame")?;
            frame::method(this, name, rest)
        }
        "ml" => ml::module(name, a),
        "model" => {
            let (this, rest) = a.split_first().ok_or("model: missing the model")?;
            ml::model_method(this, name, rest)
        }
        "scaler" => {
            let (this, rest) = a.split_first().ok_or("scaler: missing the scaler")?;
            ml::scaler_method(this, name, rest)
        }
        "handle" => match name {
            "release" => Ok(J::Bool(a.first().and_then(handle_id).or_else(|| a.first().and_then(J::as_u64)).is_some_and(release))),
            "count" => Ok(J::from(count())),
            "releaseAll" => {
                let mut r = reg();
                let n = r.len();
                r.clear();
                Ok(J::from(n))
            }
            "version" => Ok(J::from(env!("CARGO_PKG_VERSION"))),
            _ => Err(format!("datascience: unknown operation '{}'", op)),
        },
        _ => Err(format!("datascience: unknown operation '{}'", op)),
    }
}

// ===================================================================
// C ABI
// ===================================================================

/// Runs one JSON request. The returned string belongs to the library and stays
/// valid until the next `fds_call` on the same thread (do not free it).
///
/// # Safety
/// `request` must be NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fds_call(request: *const c_char) -> *const c_char {
    let text = if request.is_null() {
        String::new()
    } else {
        // SAFETY: the caller passes a NUL-terminated string (see the header).
        unsafe { CStr::from_ptr(request) }.to_string_lossy().into_owned()
    };
    let out = call_json(&text);
    // JSON never contains a raw NUL (it is escaped as \u0000)
    let c = CString::new(out).unwrap_or_else(|_| CString::new("{\"fatal\":\"datascience: NUL in response\"}").unwrap());
    OUT.with(|o| {
        *o.borrow_mut() = c;
        o.borrow().as_ptr()
    })
}

/// Frees one native object (array, frame, model, scaler). Unknown handles are ignored.
#[unsafe(no_mangle)]
pub extern "C" fn fds_release(handle: u64) {
    release(handle);
}

/// How many native objects are alive (for leak checks).
#[unsafe(no_mangle)]
pub extern "C" fn fds_count() -> u64 {
    count()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// the registry is global: tests that count handles run one at a time
    static LOCK: Mutex<()> = Mutex::new(());

    fn call(req: &str) -> J {
        let c = CString::new(req).unwrap();
        // SAFETY: a valid C string; the result is read before the next call.
        let out = unsafe { CStr::from_ptr(fds_call(c.as_ptr())) }.to_str().unwrap().to_string();
        serde_json::from_str(&out).unwrap()
    }

    #[test]
    fn request_response_and_release() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let before = fds_count();
        let a = call(r#"{"op":"np.array","args":[[[1,2],[3,4]]]}"#);
        let h = a["ok"]["$h"].as_u64().unwrap();
        assert_eq!(a["ok"]["$t"], "array");
        assert_eq!(a["ok"]["shape"], json!([2, 2]));
        assert_eq!(fds_count(), before + 1);
        let s = call(&format!(r#"{{"op":"array.sum","args":[{{"$h":{}}}]}}"#, h));
        assert_eq!(s, json!({ "ok": 10.0 }));
        let t = call(&format!(r#"{{"op":"array.toList","args":[{{"$h":{}}}]}}"#, h));
        assert_eq!(t, json!({ "ok": [[1, 2], [3, 4]] }));
        // operational error vs programming error
        let e = call(r#"{"op":"np.array","args":[[[1,2],[2,4]]]}"#);
        let h2 = e["ok"]["$h"].as_u64().unwrap();
        let inv = call(&format!(r#"{{"op":"array.inv","args":[{{"$h":{}}}]}}"#, h2));
        assert_eq!(inv, json!({ "err": "inv: the matrix is singular" }));
        let bad = call(&format!(r#"{{"op":"array.reshape","args":[{{"$h":{}}}, 5]}}"#, h));
        assert!(bad["fatal"].as_str().unwrap().starts_with("reshape:"));
        fds_release(h);
        fds_release(h2);
        fds_release(h2); // twice: ignored
        assert_eq!(fds_count(), before);
        let gone = call(&format!(r#"{{"op":"array.sum","args":[{{"$h":{}}}]}}"#, h));
        assert!(gone.get("fatal").is_some());
    }

    #[test]
    fn special_floats_and_bad_requests() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let r = call(r#"{"op":"np.array","args":[[0, 1]]}"#);
        let h = r["ok"]["$h"].as_u64().unwrap();
        let l = call(&format!(r#"{{"op":"array.log","args":[{{"$h":{}}}]}}"#, h));
        let h2 = l["ok"]["$h"].as_u64().unwrap();
        let v = call(&format!(r#"{{"op":"array.toList","args":[{{"$h":{}}}]}}"#, h2));
        assert_eq!(v, json!({ "ok": [{ "$f": "-inf" }, 0], "s": 1 }));
        assert!(call("not json").get("fatal").is_some());
        assert!(call(r#"{"op":"nope.x","args":[]}"#).get("fatal").is_some());
        fds_release(h);
        fds_release(h2);
    }
}
