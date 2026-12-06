//! Native core of the Fogu `anydoc` library: converts documents (doc, docx,
//! odt, rtf, epub, pdf, ppt/pptx/odp, xls/xlsx/ods, csv) to GitHub-Flavored
//! Markdown with the `anydoc` crate (pinned to 0.2.4).
//!
//! Fogu reaches this library only through `fogu:ffi`, so it exports a tiny
//! JSON ABI (see `include/fogu_anydoc.h`):
//!
//! - `fad_call(request_json) -> response_json` runs one operation:
//!   `{"op": "convert", "args": [...]}` → `{"ok": value}`, or
//!   `{"err": "message", "code": "...", ...}` (an operational failure: the
//!   Fogu side returns an `error` value whose `cause` is `{code, ...}`), or
//!   `{"fatal": "message"}` (a programming error: the Fogu side stops).
//! - `fad_release(job)` drops one pending conversion (its result is discarded
//!   when it finishes), `fad_count()` counts the conversions still pending.
//!
//! Binary data travels as `{"$b": "<hex>"}` (both ways; a response holding
//! one also has `"s": 1`).
//!
//! Conversions are CPU-bound and usually take milliseconds, but a large PDF or
//! workbook can take seconds. fogu:ffi calls are synchronous on the
//! interpreter thread, so a request with `"wait": ms` runs the operation on a
//! worker thread and returns its result if it is ready within `ms`, otherwise
//! `{"job": id}`; `{"op": "job.wait", "args": [id, ms]}` then waits again. The
//! Fogu side yields to its other `fg` tasks between waits.
//!
//! Every operation runs under `catch_unwind`: a panic inside the anydoc crate
//! becomes `{"err": ..., "code": "panic"}`, never a crash.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Once};
use std::time::Duration;

use anydoc::{ConvertError, Format};
pub use serde_json::Value as J;
use serde_json::{Map, json};

/// Every format anydoc 0.2.4 converts, with the extensions that name it.
pub const FORMATS: &[(&str, &[&str])] = &[
    ("doc", &["doc"]),
    ("docx", &["docx", "docm"]),
    ("odt", &["odt"]),
    ("rtf", &["rtf"]),
    ("epub", &["epub"]),
    ("pdf", &["pdf"]),
    ("ppt", &["ppt", "pps", "pot"]),
    ("pptx", &["pptx", "pptm", "ppsx", "ppsm"]),
    ("odp", &["odp"]),
    ("excel", &["xlsx", "xlsm", "xlsb", "xls"]),
    ("ods", &["ods"]),
    ("csv", &["csv"]),
];

/// The name of a format, as Fogu sees it.
pub fn format_name(f: Format) -> &'static str {
    match f {
        Format::Doc => "doc",
        Format::Docx => "docx",
        Format::Odt => "odt",
        Format::Pdf => "pdf",
        Format::Ppt => "ppt",
        Format::Pptx => "pptx",
        Format::Rtf => "rtf",
        Format::Epub => "epub",
        Format::Excel => "excel",
        Format::Ods => "ods",
        Format::Odp => "odp",
        Format::Csv => "csv",
    }
}

/// A format name or any extension anydoc knows (`"docx"`, `".xlsm"`, `"excel"`).
pub fn parse_format(name: &str) -> Option<Format> {
    let n = name.trim().trim_start_matches('.').to_ascii_lowercase();
    if n == "excel" {
        return Some(Format::Excel);
    }
    Format::from_extension(&n)
}

// ===================================================================
// errors
// ===================================================================

/// What an operation fails with: an operational error (a Fogu `error`
/// value; `extra` goes into its `cause`) or a programming error.
#[derive(Debug)]
pub enum Fail {
    Op { msg: String, code: &'static str, extra: Map<String, J> },
    Fatal(String),
}

type R = Result<J, Fail>;

fn op_err(code: &'static str, msg: impl Into<String>) -> Fail {
    Fail::Op { msg: msg.into(), code, extra: Map::new() }
}

fn fatal(msg: impl Into<String>) -> Fail {
    Fail::Fatal(msg.into())
}

/// An anydoc error, with its stable code (`unsupported needsOcr malformed
/// encrypted resourceLimit missingPart io`) and, for OCR, the pages.
fn convert_err(what: &str, e: ConvertError) -> Fail {
    let mut extra = Map::new();
    if let ConvertError::NeedsOcr { pages, page_count } = &e {
        extra.insert("pages".into(), json!(pages));
        extra.insert("pageCount".into(), json!(page_count));
    }
    let msg = if what.is_empty() { format!("anydoc: {}", e) } else { format!("anydoc: {}: {}", what, e) };
    Fail::Op { msg, code: e.code(), extra }
}

// ===================================================================
// arguments
// ===================================================================

fn arg<'a>(a: &'a [J], i: usize) -> &'a J {
    a.get(i).unwrap_or(&J::Null)
}

fn str_arg<'a>(a: &'a [J], i: usize, what: &str) -> Result<&'a str, Fail> {
    arg(a, i).as_str().ok_or_else(|| fatal(format!("{} expects a str, got {}", what, kind(arg(a, i)))))
}

fn kind(v: &J) -> &'static str {
    match v {
        J::Null => "nil",
        J::Bool(_) => "bool",
        J::Number(_) => "number",
        J::String(_) => "str",
        J::Array(_) => "list",
        J::Object(o) if o.contains_key("$b") => "buffer",
        J::Object(_) => "map",
    }
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    let nib = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    b.chunks(2).map(|p| Some(nib(p[0])? << 4 | nib(p[1])?)).collect()
}

fn hex_encode(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push(H[(x >> 4) as usize] as char);
        s.push(H[(x & 15) as usize] as char);
    }
    s
}

/// A buffer (`{"$b": hex}`) or a str (its UTF-8 bytes).
fn data_arg(v: &J, what: &str) -> Result<Vec<u8>, Fail> {
    match v {
        J::String(s) => Ok(s.as_bytes().to_vec()),
        J::Object(o) if o.len() == 1 && o.contains_key("$b") => o["$b"]
            .as_str()
            .and_then(hex_decode)
            .ok_or_else(|| fatal(format!("{}: invalid buffer encoding", what))),
        J::Array(l) => l
            .iter()
            .map(|x| x.as_u64().filter(|n| *n < 256).map(|n| n as u8))
            .collect::<Option<Vec<u8>>>()
            .ok_or_else(|| fatal(format!("{}: a list of bytes must hold ints 0..255", what))),
        other => Err(fatal(format!("{} expects a buffer or a str, got {}", what, kind(other)))),
    }
}

/// Options map (nil → empty). Unknown keys are programming errors.
fn opts<'a>(v: &'a J, what: &str, known: &[&str]) -> Result<Option<&'a Map<String, J>>, Fail> {
    match v {
        J::Null => Ok(None),
        J::Object(o) if !o.contains_key("$b") => {
            for k in o.keys() {
                if !known.contains(&k.as_str()) {
                    return Err(fatal(format!("{}: unknown option '{}' (options: {})", what, k, known.join(", "))));
                }
            }
            Ok(Some(o))
        }
        other => Err(fatal(format!("{}: options must be a map, got {}", what, kind(other)))),
    }
}

fn opt_str<'a>(o: Option<&'a Map<String, J>>, key: &str, what: &str) -> Result<Option<&'a str>, Fail> {
    match o.and_then(|m| m.get(key)) {
        None | Some(J::Null) => Ok(None),
        Some(J::String(s)) => Ok(Some(s)),
        Some(other) => Err(fatal(format!("{}: option '{}' must be a str, got {}", what, key, kind(other)))),
    }
}

fn opt_bool(o: Option<&Map<String, J>>, key: &str, default: bool, what: &str) -> Result<bool, Fail> {
    match o.and_then(|m| m.get(key)) {
        None | Some(J::Null) => Ok(default),
        Some(J::Bool(b)) => Ok(*b),
        Some(other) => Err(fatal(format!("{}: option '{}' must be a bool, got {}", what, key, kind(other)))),
    }
}

/// The `format` option: a format name or extension, checked.
fn opt_format(o: Option<&Map<String, J>>, what: &str) -> Result<Option<Format>, Fail> {
    match opt_str(o, "format", what)? {
        None => Ok(None),
        Some(name) => parse_format(name)
            .map(Some)
            .ok_or_else(|| op_err("unsupported", format!("anydoc: unknown format '{}' (known: {})", name, all_extensions().join(", ")))),
    }
}

fn all_extensions() -> Vec<&'static str> {
    FORMATS.iter().flat_map(|(_, exts)| exts.iter().copied()).collect()
}

// ===================================================================
// operations
// ===================================================================

fn read_file(path: &str) -> Result<Vec<u8>, Fail> {
    std::fs::read(path).map_err(|e| op_err("io", format!("anydoc: cannot read {}: {}", path, e)))
}

/// Explicit format, else the content, else the file name's extension.
fn resolve(bytes: &[u8], explicit: Option<Format>, name: Option<&str>, what: &str) -> Result<Format, Fail> {
    if let Some(f) = explicit.or_else(|| Format::from_bytes(bytes)).or_else(|| name.and_then(|n| Format::from_path(Path::new(n)))) {
        return Ok(f);
    }
    Err(op_err(
        "unsupported",
        match name {
            Some(n) => format!("anydoc: {}: unrecognized file content and extension", n),
            None => format!("anydoc: {}: unrecognized content: name the format ({{ format: \"csv\" }}) or the file name", what),
        },
    ))
}

/// Where the document comes from: a path (`file`) or bytes (`bytes`).
struct Source {
    bytes: Vec<u8>,
    name: Option<String>,
    label: String,
}

fn source_from_path(path: &str) -> Result<Source, Fail> {
    Ok(Source { bytes: read_file(path)?, name: Some(path.to_string()), label: path.to_string() })
}

fn source_from_bytes(data: &J, o: Option<&Map<String, J>>, what: &str) -> Result<Source, Fail> {
    let name = opt_str(o, "filename", what)?.map(str::to_string);
    let label = name.clone().unwrap_or_else(|| "<bytes>".into());
    Ok(Source { bytes: data_arg(data, what)?, name, label })
}

fn markdown_of(src: &Source, format: Format) -> Result<String, Fail> {
    anydoc::to_markdown_bytes(&src.bytes, format).map_err(|e| convert_err(&src.label, e))
}

/// The second argument of the *Bytes operations: a str is the format.
fn bytes_hint(v: &J) -> J {
    match v {
        J::String(s) => json!({ "format": s }),
        other => other.clone(),
    }
}

fn convert(src: Source, o: Option<&Map<String, J>>, what: &str) -> R {
    let f = resolve(&src.bytes, opt_format(o, what)?, src.name.as_deref(), &src.label)?;
    Ok(J::String(markdown_of(&src, f)?))
}

fn asset_ext(media_type: &str) -> String {
    let (kind, sub) = media_type.split_once('/').unwrap_or(("", ""));
    let sub = sub.split(['+', ';']).next().unwrap_or("");
    match (kind, sub) {
        ("image", "jpeg") => "jpg".into(),
        ("image", "svg") => "svg".into(),
        ("image", s) if !s.is_empty() => s.chars().filter(char::is_ascii_alphanumeric).collect(),
        _ => "bin".into(),
    }
}

/// Markdown plus the embedded assets (images, object payloads).
fn extract(src: Source, o: Option<&Map<String, J>>, what: &str) -> R {
    let f = resolve(&src.bytes, opt_format(o, what)?, src.name.as_deref(), &src.label)?;
    let want_assets = opt_bool(o, "assets", true, what)?;
    let dir = opt_str(o, "assetsDir", what)?;
    // PDFs convert straight to Markdown (no document model, no assets)
    let (markdown, assets) = if f == Format::Pdf {
        (markdown_of(&src, f)?, Vec::new())
    } else {
        let doc = anydoc::to_document(&src.bytes, f).map_err(|e| convert_err(&src.label, e))?;
        let md = markdown_of(&src, f)?;
        (md, if want_assets || dir.is_some() { doc.assets } else { Vec::new() })
    };
    let stem = src
        .name
        .as_deref()
        .and_then(|n| Path::new(n).file_stem())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "asset".into());
    // the folder is only created when there is something to write into it
    if let Some(d) = dir
        && !assets.is_empty()
    {
        std::fs::create_dir_all(d).map_err(|e| op_err("io", format!("anydoc: cannot create {}: {}", d, e)))?;
    }
    let mut list = Vec::with_capacity(assets.len());
    for a in &assets {
        let mut m = Map::new();
        m.insert("id".into(), json!(a.id.0));
        m.insert("mediaType".into(), json!(a.media_type));
        m.insert("origin".into(), json!(a.origin_part));
        m.insert("size".into(), json!(a.bytes.len()));
        if let Some(d) = dir {
            let p = Path::new(d).join(format!("{}-{}.{}", stem, a.id.0, asset_ext(&a.media_type)));
            std::fs::write(&p, &a.bytes).map_err(|e| op_err("io", format!("anydoc: cannot write {}: {}", p.display(), e)))?;
            m.insert("path".into(), json!(p.to_string_lossy()));
        } else {
            m.insert("data".into(), json!({ "$b": hex_encode(&a.bytes) }));
        }
        list.push(J::Object(m));
    }
    Ok(json!({ "markdown": markdown, "format": format_name(f), "assets": list }))
}

fn detect(bytes: &[u8], name: Option<&str>) -> J {
    match Format::from_bytes(bytes).or_else(|| name.and_then(|n| Format::from_path(Path::new(n)))) {
        Some(f) => J::from(format_name(f)),
        None => J::Null,
    }
}

fn dispatch(op: &str, a: &[J]) -> R {
    match op {
        "convert" => {
            let path = str_arg(a, 0, "convert(path)")?;
            let o = opts(arg(a, 1), "convert", &["format"])?;
            convert(source_from_path(path)?, o, "convert")
        }
        "convertBytes" => {
            let hint = bytes_hint(arg(a, 1));
            let o = opts(&hint, "convertBytes", &["format", "filename"])?;
            convert(source_from_bytes(arg(a, 0), o, "convertBytes")?, o, "convertBytes")
        }
        "extract" => {
            let path = str_arg(a, 0, "extract(path)")?;
            let o = opts(arg(a, 1), "extract", &["format", "assets", "assetsDir"])?;
            extract(source_from_path(path)?, o, "extract")
        }
        "extractBytes" => {
            let hint = bytes_hint(arg(a, 1));
            let o = opts(&hint, "extractBytes", &["format", "filename", "assets", "assetsDir"])?;
            extract(source_from_bytes(arg(a, 0), o, "extractBytes")?, o, "extractBytes")
        }
        "detect" => {
            let path = str_arg(a, 0, "detect(path)")?;
            Ok(detect(&read_file(path)?, Some(path)))
        }
        "detectBytes" => {
            let data = data_arg(arg(a, 0), "detectBytes")?;
            let name = match arg(a, 1) {
                J::Null => None,
                J::String(s) => Some(s.as_str()),
                other => return Err(fatal(format!("detectBytes(data, filename): filename must be a str, got {}", kind(other)))),
            };
            Ok(detect(&data, name))
        }
        "formats" => Ok(json!(all_extensions())),
        "formatTable" => Ok(J::Array(FORMATS.iter().map(|(n, e)| json!({ "format": n, "extensions": e })).collect())),
        "formatOf" => {
            // the format a name/extension/path names, or nil
            let s = str_arg(a, 0, "formatOf(name)")?;
            let by_ext = Path::new(s).extension().and_then(|e| e.to_str()).and_then(parse_format);
            Ok(by_ext.or_else(|| parse_format(s)).map(|f| J::from(format_name(f))).unwrap_or(J::Null))
        }
        "version" => Ok(json!({ "library": env!("CARGO_PKG_VERSION"), "anydoc": "0.2.4" })),
        "pending" => Ok(J::from(count())),
        #[cfg(test)]
        "test.panic" => panic!("boom"),
        #[cfg(test)]
        "test.sleep" => {
            std::thread::sleep(Duration::from_millis(arg(a, 0).as_u64().unwrap_or(50)));
            Ok(J::Bool(true))
        }
        _ => Err(fatal(format!("anydoc: unknown operation '{}'", op))),
    }
}

// ===================================================================
// running operations: panics, responses
// ===================================================================

thread_local! {
    /// The message of the last panic on this thread (the hook stores it).
    static PANIC: RefCell<Option<String>> = const { RefCell::new(None) };
    /// True while `run_op` runs an operation on this thread.
    static IN_OP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The last response returned by `fad_call` on this thread.
    static OUT: RefCell<CString> = RefCell::new(CString::default());
}

/// A panic inside a conversion is caught and returned as an error; the hook
/// keeps the message (with its location) instead of printing it to stderr.
/// This library has its own copy of std, so the hook only sees its panics;
/// panics outside an operation still reach the previous hook.
fn quiet_panics() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !IN_OP.with(|f| f.get()) {
                previous(info);
                return;
            }
            let msg = info
                .payload()
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| info.payload().downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "unknown panic".into());
            let at = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
            PANIC.with(|p| *p.borrow_mut() = Some(format!("{}{}", msg, at)));
        }));
    });
}

/// Runs one operation and returns the response (`{"ok"}`, `{"err"}` or `{"fatal"}`).
fn run_op(op: &str, args: &[J]) -> J {
    quiet_panics();
    let was = IN_OP.with(|f| f.replace(true));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dispatch(op, args)));
    IN_OP.with(|f| f.set(was));
    match r {
        Ok(Ok(v)) => {
            if has_bytes(&v) {
                json!({ "ok": v, "s": 1 })
            } else {
                json!({ "ok": v })
            }
        }
        Ok(Err(Fail::Op { msg, code, extra })) => {
            let mut m = extra;
            m.insert("err".into(), J::String(msg));
            m.insert("code".into(), J::from(code));
            J::Object(m)
        }
        Ok(Err(Fail::Fatal(msg))) => json!({ "fatal": msg }),
        Err(_) => {
            let msg = PANIC.with(|p| p.borrow_mut().take()).unwrap_or_else(|| "unknown panic".into());
            json!({ "err": format!("anydoc: internal error in {}: {}", op, msg), "code": "panic" })
        }
    }
}

fn has_bytes(v: &J) -> bool {
    match v {
        J::Array(l) => l.iter().any(has_bytes),
        J::Object(o) => o.contains_key("$b") || o.values().any(has_bytes),
        _ => false,
    }
}

fn encode(resp: &J) -> String {
    serde_json::to_string(resp).unwrap_or_else(|_| "{\"fatal\":\"anydoc: cannot encode the response\"}".into())
}

// ---------- jobs: conversions on worker threads ----------

struct Job {
    done: Mutex<Option<String>>,
    cv: Condvar,
}

static JOBS: LazyLock<Mutex<HashMap<u64, Arc<Job>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_JOB: AtomicU64 = AtomicU64::new(1);

fn jobs() -> std::sync::MutexGuard<'static, HashMap<u64, Arc<Job>>> {
    JOBS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Conversions still pending (not yet collected nor released).
pub fn count() -> u64 {
    jobs().len() as u64
}

/// Drops a pending conversion: it keeps running but its result is discarded.
pub fn release(id: u64) -> bool {
    jobs().remove(&id).is_some()
}

/// Waits up to `ms` for a job: its response, or `{"job": id}` while it runs.
fn wait_job(id: u64, ms: u64) -> String {
    let Some(job) = jobs().get(&id).cloned() else {
        return encode(&json!({ "fatal": format!("anydoc: unknown job {}", id) }));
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

/// Worker threads get a large stack: document trees can nest deeply (anydoc
/// caps XML nesting at 256 levels, but its recursive walks need room).
const WORKER_STACK: usize = 64 * 1024 * 1024;

/// Starts `op` on a worker thread and waits up to `ms` for it.
fn start_job(op: String, args: Vec<J>, ms: u64) -> String {
    let id = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
    let job = Arc::new(Job { done: Mutex::new(None), cv: Condvar::new() });
    jobs().insert(id, Arc::clone(&job));
    let j = Arc::clone(&job);
    let spawned = std::thread::Builder::new().name("fogu-anydoc".into()).stack_size(WORKER_STACK).spawn(move || {
        let out = encode(&run_op(&op, &args));
        *j.done.lock().unwrap_or_else(|e| e.into_inner()) = Some(out);
        j.cv.notify_all();
    });
    if let Err(e) = spawned {
        jobs().remove(&id);
        return encode(&json!({ "err": format!("anydoc: cannot start a worker thread: {}", e), "code": "io" }));
    }
    wait_job(id, ms)
}

/// Runs one request; the result is the response JSON (as text).
pub fn call_json(request: &str) -> String {
    let req = match serde_json::from_str::<J>(request) {
        Err(e) => return encode(&json!({ "fatal": format!("anydoc: invalid request JSON: {}", e) })),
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

// ===================================================================
// C ABI
// ===================================================================

/// Runs one JSON request. The returned string belongs to the library and stays
/// valid until the next `fad_call` on the same thread (do not free it).
///
/// # Safety
/// `request` must be NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fad_call(request: *const c_char) -> *const c_char {
    let text = if request.is_null() {
        String::new()
    } else {
        // SAFETY: the caller passes a NUL-terminated string (see the header).
        unsafe { CStr::from_ptr(request) }.to_string_lossy().into_owned()
    };
    let out = std::panic::catch_unwind(|| call_json(&text)).unwrap_or_else(|_| "{\"fatal\":\"anydoc: internal error\"}".into());
    // JSON never contains a raw NUL (it is escaped as \u0000)
    let c = CString::new(out).unwrap_or_else(|_| CString::new("{\"fatal\":\"anydoc: NUL in response\"}").unwrap());
    OUT.with(|o| {
        *o.borrow_mut() = c;
        o.borrow().as_ptr()
    })
}

/// Drops one pending conversion (its result is discarded). Unknown ids are ignored.
#[unsafe(no_mangle)]
pub extern "C" fn fad_release(job: u64) {
    let _ = std::panic::catch_unwind(|| release(job));
}

/// How many conversions are pending (started and not yet collected).
#[unsafe(no_mangle)]
pub extern "C" fn fad_count() -> u64 {
    std::panic::catch_unwind(count).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// jobs are global: the tests that count them run one at a time
    static LOCK: Mutex<()> = Mutex::new(());

    fn call(req: &str) -> J {
        let c = CString::new(req).unwrap();
        // SAFETY: a valid C string; the result is read before the next call
        let out = unsafe { CStr::from_ptr(fad_call(c.as_ptr())) };
        serde_json::from_str(out.to_str().unwrap()).unwrap()
    }

    fn fixture(name: &str) -> String {
        format!("{}/../tests/fixtures/{}", env!("CARGO_MANIFEST_DIR"), name)
    }

    fn convert_ok(name: &str) -> String {
        let r = call(&json!({ "op": "convert", "args": [fixture(name)] }).to_string());
        r["ok"].as_str().unwrap_or_else(|| panic!("{}: {}", name, r)).to_string()
    }

    #[test]
    fn converts_every_fixture() {
        assert!(convert_ok("sample.csv").contains("| name | qty |"));
        assert!(convert_ok("sample.docx").contains("# Quarterly report"));
        assert!(convert_ok("sample.odt").contains("Hello from ODT"));
        assert!(convert_ok("sample.rtf").contains("**bold**"));
        assert!(convert_ok("sample.xlsx").contains("| Apples |"));
        assert!(convert_ok("sample.pptx").contains("Slide one"));
        assert!(convert_ok("sample.epub").contains("Chapter one"));
        assert!(convert_ok("sample.pdf").contains("Hello PDF"));
    }

    #[test]
    fn bytes_need_a_format_for_csv() {
        let r = call(r#"{"op":"convertBytes","args":["a,b\n1,2\n"]}"#);
        assert_eq!(r["code"], "unsupported");
        let r = call(r#"{"op":"convertBytes","args":["a,b\n1,2\n","csv"]}"#);
        assert!(r["ok"].as_str().unwrap().contains("| a | b |"));
        let r = call(r#"{"op":"convertBytes","args":["a,b\n1,2\n",{"filename":"x.csv"}]}"#);
        assert!(r["ok"].as_str().unwrap().contains("| 1 | 2 |"));
        // hex buffers
        let hex = hex_encode(b"{\\rtf1\\ansi Hi\\par}");
        let r = call(&json!({ "op": "convertBytes", "args": [{ "$b": hex }] }).to_string());
        assert_eq!(r["ok"].as_str().unwrap().trim(), "Hi");
    }

    #[test]
    fn operational_errors_are_values() {
        let r = call(r#"{"op":"convert","args":["/no/such/file.docx"]}"#);
        assert_eq!(r["code"], "io");
        let r = call(&json!({ "op": "convert", "args": [fixture("corrupt.docx")] }).to_string());
        assert!(r.get("err").is_some(), "{}", r);
        let r = call(r#"{"op":"convertBytes","args":["not a document","docx"]}"#);
        assert!(r.get("err").is_some(), "{}", r);
        let r = call(r#"{"op":"convertBytes","args":["x","nope"]}"#);
        assert_eq!(r["code"], "unsupported");
        // programming errors
        assert!(call(r#"{"op":"convert","args":[1]}"#).get("fatal").is_some());
        assert!(call(r#"{"op":"convert","args":["x",{"bogus":1}]}"#).get("fatal").is_some());
        assert!(call(r#"{"op":"nope"}"#).get("fatal").is_some());
    }

    #[test]
    fn panics_become_errors() {
        let r = call(r#"{"op":"test.panic"}"#);
        assert_eq!(r["code"], "panic");
        assert!(r["err"].as_str().unwrap().contains("boom"), "{}", r);
        let r = call(r#"{"op":"test.panic","wait":1000}"#);
        assert_eq!(r["code"], "panic");
    }

    #[test]
    fn detect_and_formats() {
        let r = call(&json!({ "op": "detect", "args": [fixture("sample.docx")] }).to_string());
        assert_eq!(r["ok"], "docx");
        let r = call(&json!({ "op": "detect", "args": [fixture("sample.xlsx")] }).to_string());
        assert_eq!(r["ok"], "excel");
        let r = call(r#"{"op":"detectBytes","args":["a,b"]}"#);
        assert_eq!(r["ok"], J::Null);
        let r = call(r#"{"op":"detectBytes","args":["a,b","t.csv"]}"#);
        assert_eq!(r["ok"], "csv");
        let r = call(r#"{"op":"formats"}"#);
        assert!(r["ok"].as_array().unwrap().contains(&J::from("xlsb")));
        assert_eq!(call(r#"{"op":"formatOf","args":["a/b.PPTM"]}"#)["ok"], "pptx");
        assert_eq!(call(r#"{"op":"formatOf","args":["txt"]}"#)["ok"], J::Null);
    }

    #[test]
    fn extract_returns_assets() {
        let r = call(&json!({ "op": "extract", "args": [fixture("sample.docx")] }).to_string());
        let ok = &r["ok"];
        assert_eq!(ok["format"], "docx");
        let assets = ok["assets"].as_array().unwrap();
        assert_eq!(assets.len(), 1, "{}", r);
        assert_eq!(assets[0]["mediaType"], "image/png");
        assert_eq!(r["s"], 1);
        let r = call(&json!({ "op": "extract", "args": [fixture("sample.pdf")] }).to_string());
        assert_eq!(r["ok"]["assets"], json!([]));
    }

    #[test]
    fn jobs_return_now_or_later() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let r = call(r#"{"op":"formats","wait":1000}"#);
        assert!(r.get("ok").is_some());
        let pending = call(r#"{"op":"test.sleep","args":[200],"wait":1}"#);
        let id = pending["job"].as_u64().expect("a pending job");
        assert_eq!(count(), 1);
        let mut r = call(&format!(r#"{{"op":"job.wait","args":[{},5]}}"#, id));
        while r.get("job").is_some() {
            r = call(&format!(r#"{{"op":"job.wait","args":[{},50]}}"#, id));
        }
        assert_eq!(r["ok"], true);
        assert_eq!(count(), 0);
        // released jobs are dropped
        let pending = call(r#"{"op":"test.sleep","args":[100],"wait":1}"#);
        fad_release(pending["job"].as_u64().unwrap());
        assert_eq!(count(), 0);
        assert!(call(r#"{"op":"job.wait","args":[999999,1]}"#).get("fatal").is_some());
    }
}
