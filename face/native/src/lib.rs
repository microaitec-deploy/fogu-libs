//! Native core of the Fogu `face` library.
//!
//! Fogu reaches this library only through `fogu:ffi`, whose calls take at most
//! 4 mixed or 8 integer arguments. Instead of one C symbol per function, the
//! library exports a tiny generic ABI (see `include/fogu_face.h`), the same as
//! the `datascience` library:
//!
//! - `ffc_call(request_json) -> response_json` runs one operation:
//!   `{"op": "face.detect", "args": [...]}` → `{"ok": value}` or
//!   `{"err": "message"}` (an operational error: the Fogu side returns an
//!   `error` value) or `{"fatal": "message"}` (a programming error: the Fogu
//!   side stops the program, like the old native module did).
//! - native objects (face databases) live in a handle registry and travel as
//!   `{"$h": id, "$t": "facedb", …}`.
//! - `ffc_release(handle)` frees one, `ffc_count()` counts the live ones.
//!
//! Images travel as a path (a JSON string, read by the library) or as encoded
//! bytes (`{"$b64": "<base64 of a PNG/JPEG/… file>"}`).

use std::cell::RefCell;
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

pub mod face;

pub type R = Result<J, String>;

// ===================================================================
// handle registry
// ===================================================================

pub enum Obj {
    Db(Mutex<face::FaceDb>),
}

impl Obj {
    fn tag(&self) -> &'static str {
        match self {
            Obj::Db(_) => "facedb",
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
        Obj::Db(d) => {
            if let J::Object(s) = d.lock().unwrap_or_else(|e| e.into_inner()).state() {
                m.extend(s);
            }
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

fn release(id: u64) -> bool {
    reg().remove(&id).is_some()
}

fn count() -> u64 {
    reg().len() as u64
}

// ===================================================================
// JSON value helpers
// ===================================================================

thread_local! {
    static OUT: RefCell<CString> = RefCell::new(CString::default());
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
            Some("facedb") => "FaceDb".into(),
            _ if o.contains_key("$b64") => "buffer".into(),
            _ => "map".into(),
        },
    }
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
    let resp = match serde_json::from_str::<J>(request) {
        Err(e) => json!({ "fatal": format!("face: invalid request JSON: {}", e) }),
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
    serde_json::to_string(&resp).unwrap_or_else(|_| "{\"fatal\":\"face: cannot encode the response\"}".into())
}

fn dispatch(op: &str, a: &[J]) -> R {
    let (area, name) = op.split_once('.').unwrap_or((op, ""));
    match area {
        "face" => face::module(name, a),
        "db" => {
            let (this, rest) = a.split_first().ok_or("FaceDb: missing the database")?;
            face::db_method(this, name, rest)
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
            _ => Err(format!("face: unknown operation '{}'", op)),
        },
        _ => Err(format!("face: unknown operation '{}'", op)),
    }
}

// ===================================================================
// C ABI
// ===================================================================

/// Runs one JSON request. The returned string belongs to the library and stays
/// valid until the next `ffc_call` on the same thread (do not free it).
///
/// # Safety
/// `request` must be NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ffc_call(request: *const c_char) -> *const c_char {
    let text = if request.is_null() {
        String::new()
    } else {
        // SAFETY: the caller passes a NUL-terminated string (see the header).
        unsafe { CStr::from_ptr(request) }.to_string_lossy().into_owned()
    };
    let out = call_json(&text);
    // JSON never contains a raw NUL (it is escaped as \u0000)
    let c = CString::new(out).unwrap_or_else(|_| CString::new("{\"fatal\":\"face: NUL in response\"}").unwrap());
    OUT.with(|o| {
        *o.borrow_mut() = c;
        o.borrow().as_ptr()
    })
}

/// Frees one native object (a face database). Unknown handles are ignored.
#[unsafe(no_mangle)]
pub extern "C" fn ffc_release(handle: u64) {
    release(handle);
}

/// How many native objects are alive (for leak checks).
#[unsafe(no_mangle)]
pub extern "C" fn ffc_count() -> u64 {
    count()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// the registry is global: tests that count handles run one at a time
    static LOCK: Mutex<()> = Mutex::new(());

    pub(crate) fn call(req: &str) -> J {
        let c = CString::new(req).unwrap();
        // SAFETY: a valid C string; the result is read before the next call.
        let out = unsafe { CStr::from_ptr(ffc_call(c.as_ptr())) }.to_str().unwrap().to_string();
        serde_json::from_str(&out).unwrap()
    }

    #[test]
    fn handles_and_release() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let before = ffc_count();
        let d = call(r#"{"op":"face.db","args":[{"threshold":0.5}]}"#);
        assert_eq!(d["ok"]["$t"], "facedb");
        assert_eq!(d["ok"]["size"], 0);
        assert_eq!(d["ok"]["threshold"], 0.5);
        let h = d["ok"]["$h"].as_u64().unwrap();
        assert_eq!(ffc_count(), before + 1);
        let a = call(&format!(r#"{{"op":"db.add","args":[{{"$h":{}}},"ana",[1,0,0]]}}"#, h));
        assert_eq!(a["ok"]["size"], 1);
        assert_eq!(a["ok"]["names"], json!(["ana"]));
        let b = call(&format!(r#"{{"op":"db.add","args":[{{"$h":{}}},"bob",[0,1,0]]}}"#, h));
        assert_eq!(b["ok"]["names"], json!(["ana", "bob"]));
        let i = call(&format!(r#"{{"op":"db.identify","args":[{{"$h":{}}},[0.9,0.1,0]]}}"#, h));
        assert_eq!(i["ok"]["name"], "ana");
        let n = call(&format!(r#"{{"op":"db.identify","args":[{{"$h":{}}},[0,0,1]]}}"#, h));
        assert_eq!(n, json!({ "ok": null }));
        let r = call(&format!(r#"{{"op":"db.remove","args":[{{"$h":{}}},"ana"]}}"#, h));
        assert_eq!(r["ok"]["size"], 1);
        ffc_release(h);
        ffc_release(h); // twice: ignored
        assert_eq!(ffc_count(), before);
        let gone = call(&format!(r#"{{"op":"db.identify","args":[{{"$h":{}}},[1]]}}"#, h));
        assert!(gone["fatal"].as_str().unwrap().contains("released"));
    }

    #[test]
    fn errors_and_bad_requests() {
        assert!(call("not json").get("fatal").is_some());
        assert!(call(r#"{"op":"nope.x","args":[]}"#).get("fatal").is_some());
        // a missing file is an operational error
        let e = call(r#"{"op":"face.detect","args":["/no/such/file.png"]}"#);
        assert!(e["err"].as_str().unwrap().starts_with("face.detect: /no/such/file.png:"), "{}", e);
        // a wrong argument type is a programming error
        let f = call(r#"{"op":"face.detect","args":[42]}"#);
        assert!(f.get("fatal").is_some(), "{}", f);
        let bad = call(r#"{"op":"face.detect","args":[{"$b64":"aGVsbG8="}]}"#);
        assert!(bad["err"].as_str().unwrap().starts_with("face.detect: cannot decode the image"), "{}", bad);
        let s = call(r#"{"op":"face.similarity","args":[[1,0],[1,1]]}"#);
        assert_eq!(s, json!({ "ok": 0.7071 }));
        let c = call(r#"{"op":"face.compare","args":[[1,2,3],[1,2,3.5]]}"#);
        assert_eq!(c, json!({ "ok": { "similarity": 0.9974, "same": true } }));
        let m = call(r#"{"op":"face.useModel","args":["/no/such/model.onnx"]}"#);
        assert_eq!(m, json!({ "err": "face.useModel: /no/such/model.onnx not found" }));
    }

    #[test]
    fn detects_faces_in_a_generated_image_without_faces() {
        // a plain gray image: no face, no error
        let img = image::RgbaImage::from_pixel(64, 64, image::Rgba([128, 128, 128, 255]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(img).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        use base64::Engine;
        let b = base64::engine::general_purpose::STANDARD.encode(&png);
        let r = call(&format!(r#"{{"op":"face.detect","args":[{{"$b64":"{}"}}]}}"#, b));
        assert_eq!(r, json!({ "ok": [] }));
        let e = call(&format!(r#"{{"op":"face.crop","args":[{{"$b64":"{}"}}]}}"#, b));
        assert_eq!(e, json!({ "err": "face: no face found in the image" }));
    }

    #[test]
    fn detects_the_fixture_faces() {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/fixtures/solvay.jpg");
        if !std::path::Path::new(p).is_file() {
            return;
        }
        let r = call(&format!(r#"{{"op":"face.detect","args":[{}]}}"#, J::from(p)));
        let faces = r["ok"].as_array().unwrap();
        assert!(faces.len() > 20, "{}", r);
        // largest first
        let area = |f: &J| f["width"].as_i64().unwrap() * f["height"].as_i64().unwrap();
        assert!(faces.windows(2).all(|w| area(&w[0]) >= area(&w[1])));
        let c = call(&format!(r#"{{"op":"face.crop","args":[{}, null, {{"size":32}}]}}"#, J::from(p)));
        assert_eq!(c["ok"]["width"], 32);
        assert!(c["ok"]["$b64"].as_str().unwrap().len() > 100);
    }
}
