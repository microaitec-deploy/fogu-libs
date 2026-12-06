//! Native core of the Fogu `gpio` library: GPIO lines through the Linux GPIO
//! character device (`/dev/gpiochipN`, the `gpiocdev` crate), hardware PWM
//! (sysfs `/sys/class/pwm`), software PWM (a thread toggling a line), I2C
//! (`/dev/i2c-N`) and SPI (`/dev/spidevB.C`) for the Raspberry Pi, plus a
//! **mock backend** (a simulated 28-line chip, I2C register devices and an SPI
//! loopback) for development and tests on any PC.
//!
//! Fogu reaches it only through `fogu:ffi`, with a tiny generic C ABI (see
//! `include/fogu_gpio.h`):
//!
//! - `fgpio_call(request_json) -> response_json` runs one operation:
//!   `{"op": "line.write", "args": [...]}` → `{"ok": value}`, `{"err": msg}`
//!   (an operational error: the Fogu side returns an `error` value) or
//!   `{"fatal": msg}` (a programming error: the Fogu side stops the program).
//! - lines, watches, PWM outputs and buses live in a handle registry and
//!   travel as `{"$h": id, …}`; `fgpio_release(handle)` frees one,
//!   `fgpio_count()` counts the live ones. Every handle is also released when
//!   the process exits (an `atexit` hook): lines go back to the kernel, PWM
//!   outputs are disabled.
//!
//! No call blocks: edge events are read by one thread per watched line and
//! queued; the Fogu side drains the queue cooperatively (`watch.poll`).
//! Binary data travels as `{"$b": "<hex>"}`, durations from Fogu as `{"$d": ns}`.

use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString, c_char};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};
use std::time::Duration;

use serde_json::{Map, Value as J, json};

pub mod mock;
#[cfg(target_os = "linux")]
pub mod real;
#[cfg(not(target_os = "linux"))]
#[path = "real_stub.rs"]
pub mod real;
pub mod softpwm;

pub const VERSION: &str = "0.1.0";

pub type R = Result<J, String>;

/// Marks an error message as operational (an `error` value on the Fogu side).
pub const ERR_PREFIX: &str = "\u{1}error-value:";

#[macro_export]
macro_rules! io_err {
    ($($t:tt)*) => {
        format!("{}{}", $crate::ERR_PREFIX, format!($($t)*))
    };
}

/// Locks a mutex, ignoring poisoning (a panicking thread must not wedge the library).
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ===================================================================
// line configuration, events
// ===================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pull {
    /// leave the bias as the kernel / firmware set it
    AsIs,
    Up,
    Down,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drive {
    PushPull,
    OpenDrain,
    OpenSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Rising,
    Falling,
    Both,
}

impl Edge {
    pub fn accepts(self, rising: bool) -> bool {
        match self {
            Edge::Both => true,
            Edge::Rising => rising,
            Edge::Falling => !rising,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Edge::Rising => "rising",
            Edge::Falling => "falling",
            Edge::Both => "both",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineCfg {
    pub output: bool,
    /// the logical value driven by an output
    pub value: u8,
    pub pull: Pull,
    pub active_low: bool,
    pub drive: Drive,
}

impl Default for LineCfg {
    fn default() -> Self {
        LineCfg { output: false, value: 0, pull: Pull::AsIs, active_low: false, drive: Drive::PushPull }
    }
}

impl LineCfg {
    pub fn to_json(&self) -> J {
        json!({
            "mode": if self.output { "out" } else { "in" },
            "pull": match self.pull { Pull::AsIs => J::Null, Pull::Up => "up".into(), Pull::Down => "down".into(), Pull::Off => "off".into() },
            "activeLow": self.active_low,
            "drive": match self.drive { Drive::PushPull => "push-pull", Drive::OpenDrain => "open-drain", Drive::OpenSource => "open-source" },
        })
    }
}

/// An edge event, as sent to Fogu.
pub fn event_json(rising: bool, ns: u64, seq: u64, offset: u32, name: &str) -> J {
    json!({
        "edge": if rising { "rising" } else { "falling" },
        "value": if rising { 1 } else { 0 },
        "ns": ns,
        "seq": seq,
        "offset": offset,
        "name": name,
    })
}

/// The queue of a watched line: filled by a native thread (or by the mock),
/// drained by `watch.poll`. When full, the oldest events are dropped.
pub struct EventQ {
    inner: Mutex<QInner>,
}

struct QInner {
    q: VecDeque<J>,
    cap: usize,
    dropped: u64,
    total: u64,
    closed: Option<String>,
}

impl EventQ {
    pub fn new(cap: usize) -> Arc<EventQ> {
        Arc::new(EventQ {
            inner: Mutex::new(QInner { q: VecDeque::new(), cap: cap.max(1), dropped: 0, total: 0, closed: None }),
        })
    }
    pub fn push(&self, ev: J) {
        let mut g = lock(&self.inner);
        if g.closed.is_some() {
            return;
        }
        if g.q.len() >= g.cap {
            g.q.pop_front();
            g.dropped += 1;
        }
        g.total += 1;
        g.q.push_back(ev);
    }
    /// Closes the queue (`why` is the error the Fogu side gets once it is empty).
    pub fn close(&self, why: &str) {
        let mut g = lock(&self.inner);
        if g.closed.is_none() {
            g.closed = Some(why.to_string());
        }
    }
    /// Up to `max` events; an error when the queue is closed and empty.
    pub fn poll(&self, max: usize) -> Result<Vec<J>, String> {
        let mut g = lock(&self.inner);
        if g.q.is_empty() {
            if let Some(why) = &g.closed {
                return Err(why.clone());
            }
        }
        let n = max.min(g.q.len());
        Ok(g.q.drain(..n).collect())
    }
    pub fn info(&self) -> J {
        let g = lock(&self.inner);
        json!({ "queued": g.q.len(), "dropped": g.dropped, "total": g.total, "closed": g.closed.is_some() })
    }
}

// ===================================================================
// device traits (implemented by the mock and by the real backend)
// ===================================================================

/// One requested GPIO line.
pub trait Line: Send + Sync {
    /// {chip, offset, name, backend, ...cfg}
    fn info(&self) -> J;
    fn offset(&self) -> u32;
    fn name(&self) -> String;
    /// the logical value (0/1; active-low inverts)
    fn read(&self) -> Result<u8, String>;
    fn write(&self, v: u8) -> Result<(), String>;
    fn configure(&self, cfg: LineCfg) -> Result<(), String>;
    fn config(&self) -> LineCfg;
    /// Starts delivering edge events into `q` (the line becomes an input).
    fn watch(&self, edge: Edge, debounce: Duration, q: Arc<EventQ>) -> Result<(), String>;
    /// Stops the current watch, if any.
    fn unwatch(&self);
    /// Called before a watch queue is polled (the mock emits debounced edges here).
    fn pump(&self) {}
}

/// A hardware PWM channel.
pub trait PwmOut: Send + Sync {
    /// period and duty in ns, polarity inversed?, enabled?
    fn apply(&self, period: u64, duty: u64, inversed: bool, enabled: bool) -> Result<(), String>;
    fn describe(&self) -> J;
}

pub trait I2cBus: Send + Sync {
    /// writes `w` (if any) then reads `n` bytes (if any) with a repeated start
    fn transfer(&self, addr: u16, w: &[u8], n: usize) -> Result<Vec<u8>, String>;
    /// addresses that answer (0x08..=0x77)
    fn scan(&self) -> Result<Vec<u16>, String>;
    fn bus(&self) -> u32;
}

pub trait SpiDev: Send + Sync {
    fn transfer(&self, tx: &[u8], speed: u32) -> Result<Vec<u8>, String>;
    fn configure(&self, mode: u8, bits: u8, speed: u32) -> Result<(), String>;
    fn describe(&self) -> J;
}

// ===================================================================
// handle registry
// ===================================================================

pub struct Watch {
    pub line: Weak<dyn Line>,
    pub q: Arc<EventQ>,
    pub edge: Edge,
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(l) = self.line.upgrade() {
            l.unwatch();
        }
        self.q.close("watch closed");
    }
}

pub struct Pwm {
    pub dev: Box<dyn PwmOut>,
    pub st: Mutex<PwmState>,
}

#[derive(Clone, Copy, Debug)]
pub struct PwmState {
    pub period: u64,
    pub duty: u64,
    pub inversed: bool,
    pub enabled: bool,
}

impl Drop for Pwm {
    fn drop(&mut self) {
        let st = *lock(&self.st);
        let _ = self.dev.apply(st.period, 0, st.inversed, false);
    }
}

pub enum Obj {
    Line(Arc<dyn Line>),
    Watch(Watch),
    Pwm(Pwm),
    SoftPwm(softpwm::SoftPwm),
    I2c(Box<dyn I2cBus>),
    Spi(Box<dyn SpiDev>),
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static REG: LazyLock<Mutex<HashMap<u64, Arc<Obj>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn put(o: Obj, tag: &str, fields: Vec<(&str, J)>) -> J {
    install_exit_hook();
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

pub fn release(id: u64) {
    let o = lock(&REG).remove(&id);
    drop(o);
}

pub fn release_all() {
    let all: Vec<Arc<Obj>> = lock(&REG).drain().map(|(_, v)| v).collect();
    // watches and PWM first, then lines and buses
    let (first, rest): (Vec<_>, Vec<_>) = all.into_iter().partition(|o| matches!(**o, Obj::Watch(_) | Obj::SoftPwm(_) | Obj::Pwm(_)));
    drop(first);
    drop(rest);
}

fn count() -> u64 {
    lock(&REG).len() as u64
}

#[cfg(target_os = "linux")]
fn install_exit_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    extern "C" fn at_exit() {
        let _ = std::panic::catch_unwind(release_all);
    }
    ONCE.call_once(|| unsafe {
        libc::atexit(at_exit);
    });
}

#[cfg(not(target_os = "linux"))]
fn install_exit_hook() {}

macro_rules! obj_as {
    ($v:expr, $variant:ident, $what:expr) => {
        match get($v).as_deref() {
            Some(Obj::$variant(_)) => get($v).unwrap(),
            Some(_) => return Err(format!("{}: wrong handle type", $what)),
            None => return Err(io_err!("{}: closed", $what)),
        }
    };
}

fn line_arg(v: &J, what: &str) -> Result<Arc<dyn Line>, String> {
    match get(v).as_deref() {
        Some(Obj::Line(l)) => Ok(l.clone()),
        Some(_) => Err(format!("{}: not a pin", what)),
        None => Err(io_err!("{}: the pin is closed", what)),
    }
}

// ===================================================================
// argument helpers
// ===================================================================

pub fn opt<'a>(o: &'a J, k: &str) -> Option<&'a J> {
    o.as_object()?.get(k).filter(|v| !v.is_null())
}

fn opt_str<'a>(o: &'a J, k: &str) -> Option<&'a str> {
    opt(o, k).and_then(J::as_str)
}

fn opt_bool(o: &J, k: &str) -> Result<Option<bool>, String> {
    match opt(o, k) {
        None => Ok(None),
        Some(J::Bool(b)) => Ok(Some(*b)),
        Some(J::Number(n)) => Ok(Some(n.as_f64().unwrap_or(0.0) != 0.0)),
        Some(v) => Err(format!("option {}: expected a bool, got {}", k, v)),
    }
}

/// A logical level: 0/1, true/false, "high"/"low".
pub fn level(v: &J, what: &str) -> Result<u8, String> {
    match v {
        J::Bool(b) => Ok(*b as u8),
        J::Number(n) => Ok((n.as_f64().unwrap_or(0.0) != 0.0) as u8),
        J::String(s) if s.eq_ignore_ascii_case("high") || s == "1" || s.eq_ignore_ascii_case("on") => Ok(1),
        J::String(s) if s.eq_ignore_ascii_case("low") || s == "0" || s.eq_ignore_ascii_case("off") => Ok(0),
        _ => Err(format!("{}: expected 0/1, true/false or \"high\"/\"low\", got {}", what, v)),
    }
}

/// A duration: {"$d": ns} (a Fogu duration) or a number of milliseconds.
pub fn duration(v: &J, what: &str) -> Result<Duration, String> {
    if let Some(ns) = v.as_object().and_then(|m| m.get("$d")).and_then(J::as_f64) {
        return Ok(Duration::from_nanos(ns.max(0.0) as u64));
    }
    match v.as_f64() {
        Some(ms) if ms >= 0.0 => Ok(Duration::from_nanos((ms * 1e6) as u64)),
        _ => Err(format!("{}: expected a duration (10ms) or milliseconds, got {}", what, v)),
    }
}

fn u32_arg(v: Option<&J>, what: &str) -> Result<u32, String> {
    v.and_then(J::as_u64).filter(|n| *n <= u32::MAX as u64).map(|n| n as u32).ok_or_else(|| format!("{}: expected a non-negative int", what))
}

pub fn bytes_arg(v: &J, what: &str) -> Result<Vec<u8>, String> {
    if let Some(h) = v.as_object().and_then(|m| m.get("$b")).and_then(J::as_str) {
        return unhex(h).ok_or_else(|| format!("{}: bad bytes", what));
    }
    match v {
        // a list of bytes, buffers and strs, joined
        J::Array(l) => {
            let mut out = vec![];
            for x in l {
                match x {
                    J::Number(_) => out.push(
                        x.as_u64().filter(|n| *n <= 255).ok_or_else(|| format!("{}: list items must be bytes (0-255), got {}", what, x))? as u8,
                    ),
                    J::Object(_) | J::String(_) | J::Array(_) => out.extend(bytes_arg(x, what)?),
                    _ => return Err(format!("{}: list items must be bytes (0-255), got {}", what, x)),
                }
            }
            Ok(out)
        }
        J::Number(n) => n.as_u64().filter(|n| *n <= 255).map(|n| vec![n as u8]).ok_or_else(|| format!("{}: a byte must be 0-255", what)),
        J::String(s) => Ok(s.as_bytes().to_vec()),
        _ => Err(format!("{}: expected a buffer, a list of bytes or a str, got {}", what, v)),
    }
}

pub fn hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push(H[(x >> 4) as usize] as char);
        s.push(H[(x & 15) as usize] as char);
    }
    s
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

pub fn jbytes(b: &[u8]) -> J {
    json!({ "$b": hex(b) })
}

fn parse_pull(o: &J) -> Result<Pull, String> {
    match opt(o, "pull").or_else(|| opt(o, "bias")) {
        None => Ok(Pull::AsIs),
        Some(J::String(s)) => match s.to_ascii_lowercase().as_str() {
            "up" | "pullup" | "pull-up" => Ok(Pull::Up),
            "down" | "pulldown" | "pull-down" => Ok(Pull::Down),
            "off" | "none" | "disabled" | "disable" | "float" => Ok(Pull::Off),
            "as-is" | "asis" => Ok(Pull::AsIs),
            _ => Err(format!("option pull: expected \"up\", \"down\" or \"off\", got \"{}\"", s)),
        },
        Some(J::Bool(false)) => Ok(Pull::Off),
        Some(v) => Err(format!("option pull: expected \"up\", \"down\" or \"off\", got {}", v)),
    }
}

fn parse_drive(o: &J) -> Result<Drive, String> {
    match opt_str(o, "drive") {
        None => Ok(Drive::PushPull),
        Some(s) => match s.to_ascii_lowercase().replace(['_', ' '], "-").as_str() {
            "push-pull" | "pushpull" => Ok(Drive::PushPull),
            "open-drain" | "opendrain" => Ok(Drive::OpenDrain),
            "open-source" | "opensource" => Ok(Drive::OpenSource),
            _ => Err(format!("option drive: expected \"push-pull\", \"open-drain\" or \"open-source\", got \"{}\"", s)),
        },
    }
}

fn parse_edge(v: &J) -> Result<Edge, String> {
    match v.as_str().unwrap_or("both").to_ascii_lowercase().as_str() {
        "both" | "change" | "any" => Ok(Edge::Both),
        "rising" | "rise" | "up" => Ok(Edge::Rising),
        "falling" | "fall" | "down" => Ok(Edge::Falling),
        s => Err(format!("watch: edge must be \"rising\", \"falling\" or \"both\", got \"{}\"", s)),
    }
}

/// The line configuration from the options of gpio.output / gpio.input.
fn parse_cfg(output: bool, o: &J) -> Result<LineCfg, String> {
    let value = match opt(o, "initial").or_else(|| opt(o, "value")) {
        Some(v) => level(v, "option initial")?,
        None => 0,
    };
    Ok(LineCfg {
        output,
        value,
        pull: parse_pull(o)?,
        active_low: opt_bool(o, "activeLow")?.unwrap_or(false),
        drive: parse_drive(o)?,
    })
}

// ===================================================================
// pin names
// ===================================================================

/// The 40-pin header: physical pin → BCM GPIO number.
pub const HEADER: [(u32, u32); 26] = [
    (3, 2), (5, 3), (7, 4), (8, 14), (10, 15), (11, 17), (12, 18), (13, 27), (15, 22), (16, 23), (18, 24), (19, 10), (21, 9),
    (22, 25), (23, 11), (24, 8), (26, 7), (27, 0), (28, 1), (29, 5), (31, 6), (32, 12), (33, 13), (35, 19), (36, 16), (37, 26),
];

pub fn physical_to_bcm(p: u32) -> Option<u32> {
    HEADER.iter().find(|(h, _)| *h == p).map(|(_, b)| *b).or(match p {
        38 => Some(20),
        40 => Some(21),
        _ => None,
    })
}

/// What a pin argument names: a BCM number, or a line name to look up.
#[derive(Debug, Clone, PartialEq)]
pub enum PinRef {
    Bcm(u32),
    Name(String),
}

/// 17, "17", "GPIO17", "BCM17", "PIN11" / "BOARD11" / "P1-11" (header pins), or a line name.
pub fn pin_ref(v: &J) -> Result<PinRef, String> {
    match v {
        J::Number(n) => n.as_u64().filter(|n| *n < 10000).map(|n| PinRef::Bcm(n as u32)).ok_or_else(|| format!("pin: expected a GPIO number or a line name, got {}", v)),
        J::String(s) => {
            let t = s.trim();
            let up = t.to_ascii_uppercase();
            if let Ok(n) = t.parse::<u32>() {
                return Ok(PinRef::Bcm(n));
            }
            for p in ["GPIO", "BCM"] {
                if let Some(rest) = up.strip_prefix(p) {
                    if let Ok(n) = rest.trim_start_matches(['_', '-']).parse::<u32>() {
                        return Ok(PinRef::Bcm(n));
                    }
                }
            }
            for p in ["PIN", "BOARD", "P1-", "J8-"] {
                if let Some(rest) = up.strip_prefix(p) {
                    if let Ok(n) = rest.trim_start_matches(['_', '-']).parse::<u32>() {
                        return physical_to_bcm(n)
                            .map(PinRef::Bcm)
                            .ok_or_else(|| io_err!("header pin {} is not a GPIO (power, ground or ID EEPROM pin)", n));
                    }
                }
            }
            if t.is_empty() {
                return Err("pin: empty name".into());
            }
            Ok(PinRef::Name(t.to_string()))
        }
        _ => Err(format!("pin: expected a GPIO number or a line name, got {}", v)),
    }
}

// ===================================================================
// backend switch
// ===================================================================

static MOCK_ON: LazyLock<AtomicBool> = LazyLock::new(|| {
    let on = std::env::var("FOGU_GPIO_MOCK").map(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false")).unwrap_or(false);
    AtomicBool::new(on || !cfg!(target_os = "linux"))
});

pub fn mock_on() -> bool {
    MOCK_ON.load(Ordering::SeqCst)
}

// ===================================================================
// operations
// ===================================================================

fn line_handle(l: Arc<dyn Line>) -> J {
    let info = l.info();
    let mut fields = vec![];
    if let J::Object(m) = &info {
        for k in ["chip", "offset", "name"] {
            if let Some(v) = m.get(k) {
                fields.push((k, v.clone()));
            }
        }
    }
    put(Obj::Line(l), "line", fields)
}

fn open_line(a: &[J], output: bool) -> R {
    let pin = a.first().ok_or("pin: missing")?;
    let empty = J::Null;
    let o = a.get(1).unwrap_or(&empty);
    let cfg = parse_cfg(output, o)?;
    let r = pin_ref(pin)?;
    let consumer = opt_str(o, "consumer").unwrap_or("fogu-gpio").to_string();
    let chip = opt(o, "chip").cloned();
    let line: Arc<dyn Line> = if mock_on() {
        mock::open_line(&r, chip.as_ref(), cfg, &consumer)?
    } else {
        real::open_line(&r, chip.as_ref(), cfg, &consumer)?
    };
    Ok(line_handle(line))
}

fn watch(a: &[J]) -> R {
    let l = line_arg(a.first().unwrap_or(&J::Null), "watch")?;
    let edge = parse_edge(a.get(1).unwrap_or(&J::Null))?;
    let empty = J::Null;
    let o = a.get(2).unwrap_or(&empty);
    let debounce = match opt(o, "debounce") {
        Some(v) => duration(v, "option debounce")?,
        None => Duration::ZERO,
    };
    let cap = match opt(o, "queue") {
        Some(v) => u32_arg(Some(v), "option queue")? as usize,
        None => 4096,
    };
    let q = EventQ::new(cap);
    l.watch(edge, debounce, q.clone())?;
    let w = Watch { line: Arc::downgrade(&l), q, edge };
    Ok(put(Obj::Watch(w), "watch", vec![("edge", J::from(edge.name())), ("debounce", J::from(debounce.as_nanos() as u64))]))
}

fn watch_poll(a: &[J]) -> R {
    let o = obj_as!(a.first().unwrap_or(&J::Null), Watch, "watch");
    let Obj::Watch(w) = &*o else { unreachable!() };
    if let Some(l) = w.line.upgrade() {
        l.pump();
    }
    let max = a.get(1).and_then(J::as_u64).unwrap_or(1000) as usize;
    match w.q.poll(max) {
        Ok(evs) => Ok(J::Array(evs)),
        Err(why) => Err(io_err!("{}", why)),
    }
}

/// period (ns) from {freq} or {period}; duty (ns) from {duty: 0..1} or {pulse}.
fn pwm_params(o: &J, cur: Option<PwmState>) -> Result<PwmState, String> {
    let mut st = cur.unwrap_or(PwmState { period: 1_000_000, duty: 0, inversed: false, enabled: true });
    let old_period = st.period;
    let ratio = if old_period > 0 { st.duty as f64 / old_period as f64 } else { 0.0 };
    if let Some(f) = opt(o, "freq").or_else(|| opt(o, "frequency")) {
        let hz = f.as_f64().filter(|h| *h > 0.0).ok_or_else(|| format!("option freq: expected a frequency in Hz > 0, got {}", f))?;
        st.period = (1e9 / hz).round().max(1.0) as u64;
    }
    if let Some(p) = opt(o, "period") {
        st.period = duration(p, "option period")?.as_nanos().max(1) as u64;
    }
    if st.period != old_period && cur.is_some() {
        // keep the duty ratio when only the frequency changes
        st.duty = (ratio * st.period as f64).round() as u64;
    }
    if let Some(d) = opt(o, "duty") {
        let x = d.as_f64().ok_or_else(|| format!("option duty: expected a number 0..1, got {}", d))?;
        if !(0.0..=1.0).contains(&x) {
            return Err(io_err!("duty must be between 0 and 1 (got {})", x));
        }
        st.duty = (x * st.period as f64).round() as u64;
    }
    if let Some(p) = opt(o, "pulse") {
        st.duty = duration(p, "option pulse")?.as_nanos() as u64;
    }
    if st.duty > st.period {
        return Err(io_err!("the pulse ({} ns) is longer than the period ({} ns)", st.duty, st.period));
    }
    if let Some(p) = opt_str(o, "polarity") {
        st.inversed = match p {
            "normal" => false,
            "inversed" | "inverted" => true,
            _ => return Err(format!("option polarity: expected \"normal\" or \"inversed\", got \"{}\"", p)),
        };
    }
    if let Some(e) = opt_bool(o, "enabled")? {
        st.enabled = e;
    }
    Ok(st)
}

fn pwm_state_json(st: &PwmState) -> J {
    json!({
        "period": st.period,
        "pulse": st.duty,
        "freq": if st.period > 0 { 1e9 / st.period as f64 } else { 0.0 },
        "duty": if st.period > 0 { st.duty as f64 / st.period as f64 } else { 0.0 },
        "polarity": if st.inversed { "inversed" } else { "normal" },
        "enabled": st.enabled,
    })
}

fn pwm_open(a: &[J]) -> R {
    let target = a.first().cloned().unwrap_or(J::Null);
    let empty = J::Null;
    let o = a.get(1).unwrap_or(&empty);
    let chip = opt(o, "chip").map(|v| u32_arg(Some(v), "option chip")).transpose()?;
    let channel = opt(o, "channel").map(|v| u32_arg(Some(v), "option channel")).transpose()?;
    let pin = if target.is_null() {
        None
    } else {
        match pin_ref(&target)? {
            PinRef::Bcm(n) => Some(n),
            PinRef::Name(n) => return Err(io_err!("pwm: \"{}\" is not a GPIO number", n)),
        }
    };
    let dev: Box<dyn PwmOut> = if mock_on() { mock::pwm_open(pin, chip, channel)? } else { real::pwm_open(pin, chip, channel)? };
    let st = pwm_params(o, None)?;
    dev.apply(st.period, st.duty, st.inversed, st.enabled)?;
    let d = dev.describe();
    let p = Pwm { dev, st: Mutex::new(st) };
    let mut fields = vec![];
    for k in ["chip", "channel", "pin"] {
        if let Some(v) = d.get(k) {
            fields.push((k, v.clone()));
        }
    }
    Ok(put(Obj::Pwm(p), "pwm", fields))
}

fn pwm_set(a: &[J]) -> R {
    let o = obj_as!(a.first().unwrap_or(&J::Null), Pwm, "pwm");
    let Obj::Pwm(p) = &*o else { unreachable!() };
    let cur = *lock(&p.st);
    let st = pwm_params(a.get(1).unwrap_or(&J::Null), Some(cur))?;
    p.dev.apply(st.period, st.duty, st.inversed, st.enabled)?;
    *lock(&p.st) = st;
    Ok(pwm_state_json(&st))
}

fn pwm_info(a: &[J]) -> R {
    let o = obj_as!(a.first().unwrap_or(&J::Null), Pwm, "pwm");
    let Obj::Pwm(p) = &*o else { unreachable!() };
    let mut j = pwm_state_json(&lock(&p.st));
    if let (J::Object(m), J::Object(d)) = (&mut j, p.dev.describe()) {
        m.extend(d);
    }
    Ok(j)
}

fn soft_start(a: &[J]) -> R {
    let l = line_arg(a.first().unwrap_or(&J::Null), "softPwm")?;
    let st = pwm_params(a.get(1).unwrap_or(&J::Null), None)?;
    let s = softpwm::SoftPwm::start(l, st)?;
    Ok(put(Obj::SoftPwm(s), "softpwm", vec![]))
}

fn soft_set(a: &[J]) -> R {
    let o = obj_as!(a.first().unwrap_or(&J::Null), SoftPwm, "softPwm");
    let Obj::SoftPwm(s) = &*o else { unreachable!() };
    let cur = s.state();
    let st = pwm_params(a.get(1).unwrap_or(&J::Null), Some(cur))?;
    s.check_set(st)?;
    Ok(pwm_state_json(&st))
}

fn soft_info(a: &[J]) -> R {
    let o = obj_as!(a.first().unwrap_or(&J::Null), SoftPwm, "softPwm");
    let Obj::SoftPwm(s) = &*o else { unreachable!() };
    let mut j = pwm_state_json(&s.state());
    if let J::Object(m) = &mut j {
        m.insert("cycles".into(), J::from(s.cycles()));
        m.insert("software".into(), J::Bool(true));
    }
    Ok(j)
}

fn i2c_open(a: &[J]) -> R {
    let bus = u32_arg(Some(a.first().unwrap_or(&J::from(1))), "i2c bus")?;
    let b: Box<dyn I2cBus> = if mock_on() { mock::i2c_open(bus)? } else { real::i2c_open(bus)? };
    Ok(put(Obj::I2c(b), "i2c", vec![("bus", J::from(bus))]))
}

fn i2c_addr(v: Option<&J>) -> Result<u16, String> {
    let a = u32_arg(v, "i2c address")?;
    if a > 0x7f {
        return Err(io_err!("i2c address 0x{:x} is out of range (7-bit addresses: 0x00-0x7f)", a));
    }
    Ok(a as u16)
}

fn i2c_transfer(a: &[J]) -> R {
    let o = obj_as!(a.first().unwrap_or(&J::Null), I2c, "i2c");
    let Obj::I2c(b) = &*o else { unreachable!() };
    let addr = i2c_addr(a.get(1))?;
    let w = match a.get(2) {
        None | Some(J::Null) => vec![],
        Some(v) => bytes_arg(v, "i2c write")?,
    };
    let n = a.get(3).and_then(J::as_u64).unwrap_or(0) as usize;
    if w.is_empty() && n == 0 {
        return Err("i2c: nothing to write or read".into());
    }
    if n > 8192 || w.len() > 8192 {
        return Err(io_err!("i2c: transfers are limited to 8192 bytes"));
    }
    let r = b.transfer(addr, &w, n)?;
    Ok(jbytes(&r))
}

fn i2c_scan(a: &[J]) -> R {
    let o = obj_as!(a.first().unwrap_or(&J::Null), I2c, "i2c");
    let Obj::I2c(b) = &*o else { unreachable!() };
    Ok(J::Array(b.scan()?.into_iter().map(J::from).collect()))
}

fn spi_cfg(o: &J) -> Result<(u8, u8, u32), String> {
    let mut mode = match opt(o, "mode") {
        Some(v) => u32_arg(Some(v), "option mode")?,
        None => 0,
    };
    if mode > 3 {
        return Err(io_err!("spi mode must be 0-3 (got {})", mode));
    }
    if opt_bool(o, "lsbFirst")?.unwrap_or(false) {
        mode |= 0x08;
    }
    if opt_bool(o, "csHigh")?.unwrap_or(false) {
        mode |= 0x04;
    }
    let bits = match opt(o, "bits") {
        Some(v) => u32_arg(Some(v), "option bits")?,
        None => 8,
    };
    if bits == 0 || bits > 32 {
        return Err(io_err!("spi bits per word must be 1-32 (got {})", bits));
    }
    let speed = match opt(o, "speed") {
        Some(v) => v.as_f64().filter(|s| *s >= 1.0).ok_or_else(|| format!("option speed: expected Hz, got {}", v))? as u32,
        None => 1_000_000,
    };
    Ok((mode as u8, bits as u8, speed))
}

fn spi_open(a: &[J]) -> R {
    let bus = u32_arg(Some(a.first().unwrap_or(&J::from(0))), "spi bus")?;
    let cs = u32_arg(Some(a.get(1).unwrap_or(&J::from(0))), "spi chip select")?;
    let (mode, bits, speed) = spi_cfg(a.get(2).unwrap_or(&J::Null))?;
    let d: Box<dyn SpiDev> = if mock_on() { mock::spi_open(bus, cs)? } else { real::spi_open(bus, cs)? };
    d.configure(mode, bits, speed)?;
    Ok(put(Obj::Spi(d), "spi", vec![("bus", J::from(bus)), ("cs", J::from(cs))]))
}

fn spi_transfer(a: &[J]) -> R {
    let o = obj_as!(a.first().unwrap_or(&J::Null), Spi, "spi");
    let Obj::Spi(d) = &*o else { unreachable!() };
    let tx = bytes_arg(a.get(1).unwrap_or(&J::Null), "spi transfer")?;
    let speed = a.get(2).and_then(J::as_f64).unwrap_or(0.0) as u32;
    if tx.is_empty() {
        return Ok(jbytes(&[]));
    }
    Ok(jbytes(&d.transfer(&tx, speed)?))
}

fn spi_configure(a: &[J]) -> R {
    let o = obj_as!(a.first().unwrap_or(&J::Null), Spi, "spi");
    let Obj::Spi(d) = &*o else { unreachable!() };
    let (mode, bits, speed) = spi_cfg(a.get(1).unwrap_or(&J::Null))?;
    d.configure(mode, bits, speed)?;
    Ok(d.describe())
}

fn spi_info(a: &[J]) -> R {
    let o = obj_as!(a.first().unwrap_or(&J::Null), Spi, "spi");
    let Obj::Spi(d) = &*o else { unreachable!() };
    Ok(d.describe())
}

fn info() -> R {
    Ok(json!({
        "backend": if mock_on() { "mock" } else { "cdev" },
        "mock": mock_on(),
        "model": real::model(),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "version": VERSION,
    }))
}

fn dispatch(op: &str, a: &[J]) -> R {
    let first = a.first().unwrap_or(&J::Null);
    match op {
        "version" => Ok(J::from(VERSION)),
        "info" => info(),
        "mock" => {
            if let Some(b) = first.as_bool() {
                if !b && !cfg!(target_os = "linux") {
                    return Err(io_err!("the real GPIO backend needs Linux; only the mock backend works on {}", std::env::consts::OS));
                }
                MOCK_ON.store(b, Ordering::SeqCst);
            }
            Ok(J::Bool(mock_on()))
        }
        "mock.set" => mock::set_level(&pin_ref(first)?, level(a.get(1).unwrap_or(&J::Null), "mockSet")?),
        "mock.get" => mock::get_level(&pin_ref(first)?),
        "mock.state" => mock::state(&pin_ref(first)?),
        "mock.reset" => mock::reset(),
        "mock.i2c" => mock::add_i2c(
            u32_arg(Some(first), "mockI2c bus")?,
            i2c_addr(a.get(1))?,
            match a.get(2) {
                None | Some(J::Null) => vec![],
                Some(v) => bytes_arg(v, "mockI2c registers")?,
            },
        ),
        "mock.i2cRegs" => mock::i2c_regs(u32_arg(Some(first), "bus")?, i2c_addr(a.get(1))?),
        "physical" => Ok(physical_to_bcm(u32_arg(Some(first), "physical pin")?).map(J::from).unwrap_or(J::Null)),
        "pin" => match pin_ref(first)? {
            PinRef::Bcm(n) => Ok(J::from(n)),
            PinRef::Name(s) => Ok(J::from(s)),
        },
        "chips" => {
            if mock_on() {
                Ok(mock::chips())
            } else {
                real::chips()
            }
        }
        "lines" => {
            let chip = if first.is_null() { None } else { Some(first) };
            if mock_on() { mock::lines(chip) } else { real::lines(chip) }
        }
        "find" => {
            let name = first.as_str().ok_or("find: expected a line name")?;
            if mock_on() { mock::find(name) } else { real::find(name) }
        }
        "output" => open_line(a, true),
        "input" => open_line(a, false),
        "line.read" => Ok(J::from(line_arg(first, "read")?.read()?)),
        "line.write" => {
            let v = level(a.get(1).unwrap_or(&J::Null), "write")?;
            line_arg(first, "write")?.write(v)?;
            Ok(J::from(v))
        }
        "line.toggle" => {
            let l = line_arg(first, "toggle")?;
            let c = l.config();
            if !c.output {
                return Err(io_err!("toggle: {} is an input", l.name()));
            }
            let v = 1 - c.value;
            l.write(v)?;
            Ok(J::from(v))
        }
        "line.configure" => {
            let l = line_arg(first, "configure")?;
            let output = match a.get(1).and_then(J::as_str) {
                Some("out") | Some("output") => true,
                Some("in") | Some("input") => false,
                other => return Err(format!("configure: mode must be \"in\" or \"out\", got {:?}", other)),
            };
            let o = a.get(2).cloned().unwrap_or(J::Null);
            let mut cfg = parse_cfg(output, &o)?;
            let cur = l.config();
            if opt(&o, "activeLow").is_none() {
                cfg.active_low = cur.active_low;
            }
            if output && opt(&o, "initial").is_none() && opt(&o, "value").is_none() {
                cfg.value = if cur.output { cur.value } else { l.read().unwrap_or(0) };
            }
            l.configure(cfg)?;
            Ok(l.info())
        }
        "line.info" => Ok(line_arg(first, "info")?.info()),
        "line.watch" => watch(a),
        "watch.poll" => watch_poll(a),
        "watch.info" => {
            let o = obj_as!(first, Watch, "watch");
            let Obj::Watch(w) = &*o else { unreachable!() };
            let mut j = w.q.info();
            j["edge"] = J::from(w.edge.name());
            Ok(j)
        }
        "pwm.open" => pwm_open(a),
        "pwm.set" => pwm_set(a),
        "pwm.info" => pwm_info(a),
        "softpwm.start" => soft_start(a),
        "softpwm.set" => soft_set(a),
        "softpwm.info" => soft_info(a),
        "i2c.open" => i2c_open(a),
        "i2c.transfer" => i2c_transfer(a),
        "i2c.scan" => i2c_scan(a),
        "spi.open" => spi_open(a),
        "spi.transfer" => spi_transfer(a),
        "spi.configure" => spi_configure(a),
        "spi.info" => spi_info(a),
        "closeAll" => {
            let n = count();
            release_all();
            Ok(J::from(n))
        }
        _ => Err(format!("gpio: unknown operation '{}'", op)),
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
        Err(e) => return json!({ "fatal": format!("gpio: bad request: {}", e) }).to_string(),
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
            None => json!({ "fatal": format!("gpio: {}", e) }),
        },
    };
    resp.to_string()
}

thread_local! {
    static OUT: std::cell::RefCell<CString> = std::cell::RefCell::new(CString::default());
}

/// Runs one JSON request. The returned string belongs to the library and stays
/// valid until the next `fgpio_call` on the same thread (do not free it).
///
/// # Safety
/// `request` must be NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fgpio_call(request: *const c_char) -> *const c_char {
    let text = if request.is_null() {
        String::new()
    } else {
        // SAFETY: the caller passes a NUL-terminated string (see the header).
        unsafe { CStr::from_ptr(request) }.to_string_lossy().into_owned()
    };
    let out = std::panic::catch_unwind(|| call_json(&text)).unwrap_or_else(|_| "{\"fatal\":\"gpio: internal error\"}".into());
    let c = CString::new(out).unwrap_or_else(|_| CString::new("{\"fatal\":\"gpio: NUL in response\"}").unwrap());
    OUT.with(|o| {
        *o.borrow_mut() = c;
        o.borrow().as_ptr()
    })
}

/// Releases one native object (a line goes back to the kernel, a watch stops,
/// a PWM output is disabled, a bus is closed). Unknown handles are ignored.
#[unsafe(no_mangle)]
pub extern "C" fn fgpio_release(handle: u64) {
    let _ = std::panic::catch_unwind(|| release(handle));
}

/// How many native objects are alive (for leak checks).
#[unsafe(no_mangle)]
pub extern "C" fn fgpio_count() -> u64 {
    std::panic::catch_unwind(count).unwrap_or(0)
}

#[cfg(test)]
mod tests;
