//! The mock backend: a simulated GPIO chip ("gpiochip0", label "fogu-mock")
//! with 28 lines named GPIO0..GPIO27, I2C buses where register devices can be
//! added (`gpio.mockI2c`), an SPI loopback (MISO wired to MOSI) and PWM
//! channels that only record their settings.
//!
//! - an output reads back what it drives;
//! - an input reads the level set by `gpio.mockSet(pin, v)` (the physical
//!   level), or its pull (up → 1, down/off → 0) when nothing was set;
//! - a level change on a watched input queues an edge event; with a debounce
//!   period the event comes once the level has been stable for that long
//!   (like the kernel's debounce), checked whenever the watch is polled.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value as J, json};

use crate::{Edge, EventQ, I2cBus, Line, LineCfg, PinRef, Pull, PwmOut, R, SpiDev, event_json, io_err, jbytes, lock};

pub const LINES: u32 = 28;
pub const CHIP: &str = "gpiochip0";
pub const LABEL: &str = "fogu-mock";

/// (an Instant, CLOCK_MONOTONIC at that instant): mock timestamps use the same
/// clock as the kernel's edge events.
static BASE: LazyLock<(Instant, u64)> = LazyLock::new(|| (Instant::now(), monotonic_ns()));
static IDS: AtomicU64 = AtomicU64::new(1);

#[cfg(target_os = "linux")]
fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes the timespec we pass.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

#[cfg(not(target_os = "linux"))]
fn monotonic_ns() -> u64 {
    1_000_000_000
}

fn ns(t: Instant) -> u64 {
    let (i0, n0) = *BASE;
    if t >= i0 { n0 + (t - i0).as_nanos() as u64 } else { n0.saturating_sub((i0 - t).as_nanos() as u64) }
}

struct MWatch {
    q: Arc<EventQ>,
    edge: Edge,
    debounce: Duration,
    /// the last stable logical level
    reported: u8,
    pending: Option<(u8, Instant)>,
    seq: u64,
}

struct MLine {
    owner: Option<u64>,
    consumer: String,
    cfg: LineCfg,
    ext: Option<u8>,
    last: u8,
    watch: Option<MWatch>,
}

impl MLine {
    fn phys(&self) -> u8 {
        if self.owner.is_some() && self.cfg.output {
            self.cfg.value ^ self.cfg.active_low as u8
        } else {
            self.ext.unwrap_or(if self.cfg.pull == Pull::Up { 1 } else { 0 })
        }
    }
    fn logical(&self) -> u8 {
        self.phys() ^ self.cfg.active_low as u8
    }
}

struct MI2c {
    regs: [u8; 256],
    ptr: u8,
}

struct State {
    lines: Vec<MLine>,
    i2c: HashMap<(u32, u16), MI2c>,
    pwm: HashMap<(u32, u32), J>,
}

static ST: LazyLock<Mutex<State>> = LazyLock::new(|| {
    Mutex::new(State {
        lines: (0..LINES)
            .map(|_| MLine { owner: None, consumer: String::new(), cfg: LineCfg::default(), ext: None, last: 0, watch: None })
            .collect(),
        i2c: HashMap::new(),
        pwm: HashMap::new(),
    })
});

fn name(off: u32) -> String {
    format!("GPIO{}", off)
}

fn emit(off: u32, w: &mut MWatch, level: u8, at: Instant) {
    let rising = level == 1;
    if w.edge.accepts(rising) {
        w.seq += 1;
        w.q.push(event_json(rising, ns(at), w.seq, off, &name(off)));
    }
}

/// Call after anything that may change a line's level: queues edge events.
fn changed(off: u32, l: &mut MLine) {
    let p = l.phys();
    if p == l.last {
        return;
    }
    l.last = p;
    let logical = l.logical();
    let now = Instant::now();
    if let Some(w) = &mut l.watch {
        if w.debounce.is_zero() {
            if logical != w.reported {
                w.reported = logical;
                emit(off, w, logical, now);
            }
        } else {
            w.pending = Some((logical, now));
        }
    }
}

fn pump_line(off: u32, l: &mut MLine) {
    if let Some(w) = &mut l.watch {
        if let Some((lvl, since)) = w.pending {
            if since.elapsed() >= w.debounce {
                w.pending = None;
                if lvl != w.reported {
                    w.reported = lvl;
                    emit(off, w, lvl, since + w.debounce);
                }
            }
        }
    }
}

fn offset_of(r: &PinRef) -> Result<u32, String> {
    match r {
        PinRef::Bcm(n) if *n < LINES => Ok(*n),
        PinRef::Bcm(n) => Err(io_err!("GPIO{} does not exist on the mock chip (GPIO0-GPIO{})", n, LINES - 1)),
        PinRef::Name(s) => Err(io_err!("no GPIO line named \"{}\" (mock chip: GPIO0-GPIO{})", s, LINES - 1)),
    }
}

fn check_chip(chip: Option<&J>) -> Result<(), String> {
    match chip {
        None | Some(J::Null) => Ok(()),
        Some(J::Number(n)) if n.as_u64() == Some(0) => Ok(()),
        Some(J::String(s)) if s == CHIP || s == "/dev/gpiochip0" || s == LABEL || s == "0" => Ok(()),
        Some(c) => Err(io_err!("GPIO chip {} not found (the mock backend has only {})", c, CHIP)),
    }
}

pub struct MockLine {
    id: u64,
    off: u32,
}

impl MockLine {
    fn with<T>(&self, f: impl FnOnce(&mut MLine) -> Result<T, String>) -> Result<T, String> {
        let mut st = lock(&ST);
        let l = &mut st.lines[self.off as usize];
        if l.owner != Some(self.id) {
            return Err(io_err!("GPIO{} is closed", self.off));
        }
        f(l)
    }
}

pub fn open_line(r: &PinRef, chip: Option<&J>, cfg: LineCfg, consumer: &str) -> Result<Arc<dyn Line>, String> {
    check_chip(chip)?;
    let off = offset_of(r)?;
    LazyLock::force(&BASE);
    let id = IDS.fetch_add(1, Ordering::Relaxed);
    let mut st = lock(&ST);
    let l = &mut st.lines[off as usize];
    if l.owner.is_some() {
        return Err(io_err!("GPIO{} is busy: already used by \"{}\" (close the other pin first)", off, l.consumer));
    }
    l.owner = Some(id);
    l.consumer = consumer.to_string();
    let mut c = cfg;
    if c.pull == Pull::AsIs {
        c.pull = l.cfg.pull;
    }
    l.cfg = c;
    changed(off, l);
    Ok(Arc::new(MockLine { id, off }))
}

impl Line for MockLine {
    fn info(&self) -> J {
        let st = lock(&ST);
        let l = &st.lines[self.off as usize];
        let mut j = l.cfg.to_json();
        j["chip"] = J::from(CHIP);
        j["offset"] = J::from(self.off);
        j["name"] = J::from(name(self.off));
        j["backend"] = J::from("mock");
        j["consumer"] = J::from(l.consumer.clone());
        j["watching"] = J::Bool(l.watch.is_some());
        j
    }
    fn offset(&self) -> u32 {
        self.off
    }
    fn name(&self) -> String {
        name(self.off)
    }
    fn read(&self) -> Result<u8, String> {
        self.with(|l| Ok(l.logical()))
    }
    fn write(&self, v: u8) -> Result<(), String> {
        let off = self.off;
        self.with(|l| {
            if !l.cfg.output {
                return Err(io_err!("GPIO{} is an input: request it with gpio.output() or call setOutput() first", off));
            }
            l.cfg.value = v;
            changed(off, l);
            Ok(())
        })
    }
    fn configure(&self, cfg: LineCfg) -> Result<(), String> {
        let off = self.off;
        self.with(|l| {
            let mut c = cfg;
            if c.pull == Pull::AsIs {
                c.pull = l.cfg.pull;
            }
            if c.output {
                l.watch = None;
            }
            l.cfg = c;
            changed(off, l);
            Ok(())
        })
    }
    fn config(&self) -> LineCfg {
        lock(&ST).lines[self.off as usize].cfg
    }
    fn watch(&self, edge: Edge, debounce: Duration, q: Arc<EventQ>) -> Result<(), String> {
        let off = self.off;
        self.with(|l| {
            if l.watch.is_some() {
                return Err(io_err!("GPIO{} is already watched: close the other watch first", off));
            }
            l.cfg.output = false;
            changed(off, l);
            let reported = l.logical();
            l.watch = Some(MWatch { q, edge, debounce, reported, pending: None, seq: 0 });
            Ok(())
        })
    }
    fn unwatch(&self) {
        let _ = self.with(|l| {
            l.watch = None;
            Ok(())
        });
    }
    fn pump(&self) {
        let off = self.off;
        let _ = self.with(|l| {
            pump_line(off, l);
            Ok(())
        });
    }
}

impl Drop for MockLine {
    fn drop(&mut self) {
        let mut st = lock(&ST);
        let l = &mut st.lines[self.off as usize];
        if l.owner == Some(self.id) {
            if let Some(w) = l.watch.take() {
                w.q.close("pin closed");
            }
            l.owner = None;
            l.consumer.clear();
            l.cfg.output = false;
            changed(self.off, l);
        }
    }
}

// ---------- test hooks (gpio.mockSet / mockGet / mockState / mockReset) ----------

pub fn set_level(r: &PinRef, v: u8) -> R {
    let off = offset_of(r)?;
    let mut st = lock(&ST);
    let l = &mut st.lines[off as usize];
    if l.owner.is_some() && l.cfg.output {
        return Err(io_err!("mockSet: GPIO{} is an output driven by the program", off));
    }
    l.ext = Some(v);
    changed(off, l);
    Ok(J::Null)
}

pub fn get_level(r: &PinRef) -> R {
    let off = offset_of(r)?;
    Ok(J::from(lock(&ST).lines[off as usize].phys()))
}

pub fn state(r: &PinRef) -> R {
    let off = offset_of(r)?;
    let st = lock(&ST);
    let l = &st.lines[off as usize];
    let mut j = l.cfg.to_json();
    j["offset"] = J::from(off);
    j["name"] = J::from(name(off));
    j["used"] = J::Bool(l.owner.is_some());
    j["consumer"] = J::from(l.consumer.clone());
    j["level"] = J::from(l.phys());
    j["external"] = l.ext.map(J::from).unwrap_or(J::Null);
    j["watching"] = J::Bool(l.watch.is_some());
    Ok(j)
}

pub fn reset() -> R {
    let mut st = lock(&ST);
    for (i, l) in st.lines.iter_mut().enumerate() {
        l.ext = None;
        if l.owner.is_none() {
            l.cfg = LineCfg::default();
        }
        changed(i as u32, l);
    }
    st.i2c.clear();
    st.pwm.clear();
    Ok(J::Null)
}

pub fn chips() -> J {
    json!([{ "name": CHIP, "label": LABEL, "path": "/dev/gpiochip0", "lines": LINES, "mock": true }])
}

pub fn lines(chip: Option<&J>) -> R {
    check_chip(chip)?;
    let st = lock(&ST);
    Ok(J::Array(
        st.lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                json!({
                    "chip": CHIP,
                    "offset": i,
                    "name": name(i as u32),
                    "used": l.owner.is_some(),
                    "consumer": l.consumer,
                    "direction": if l.owner.is_some() && l.cfg.output { "out" } else { "in" },
                    "activeLow": l.cfg.active_low,
                })
            })
            .collect(),
    ))
}

pub fn find(n: &str) -> R {
    match crate::pin_ref(&J::from(n)) {
        Ok(PinRef::Bcm(off)) if off < LINES && n.to_ascii_uppercase().starts_with("GPIO") => Ok(json!({ "chip": CHIP, "offset": off, "name": name(off) })),
        _ => Ok(J::Null),
    }
}

// ---------- PWM ----------

pub struct MockPwm {
    chip: u32,
    channel: u32,
    pin: Option<u32>,
}

/// The PWM channel of a GPIO on the Pi 0-4 (pwmchip0).
pub fn pi4_channel(pin: u32) -> Option<u32> {
    match pin {
        12 | 18 | 40 => Some(0),
        13 | 19 | 41 | 45 => Some(1),
        _ => None,
    }
}

pub fn pwm_open(pin: Option<u32>, chip: Option<u32>, channel: Option<u32>) -> Result<Box<dyn PwmOut>, String> {
    let channel = match (channel, pin) {
        (Some(c), _) => c,
        (None, Some(p)) => pi4_channel(p).ok_or_else(|| io_err!("GPIO{} has no hardware PWM (GPIO12/18 → channel 0, GPIO13/19 → channel 1); use gpio.softPwm({}) instead", p, p))?,
        (None, None) => 0,
    };
    if channel > 3 {
        return Err(io_err!("PWM channel {} does not exist (mock pwmchip: channels 0-3)", channel));
    }
    let chip = chip.unwrap_or(0);
    let mut st = lock(&ST);
    if st.pwm.contains_key(&(chip, channel)) {
        return Err(io_err!("PWM channel {} of pwmchip{} is busy", channel, chip));
    }
    st.pwm.insert((chip, channel), json!({}));
    Ok(Box::new(MockPwm { chip, channel, pin }))
}

impl PwmOut for MockPwm {
    fn apply(&self, period: u64, duty: u64, inversed: bool, enabled: bool) -> Result<(), String> {
        let mut st = lock(&ST);
        if let Some(e) = st.pwm.get_mut(&(self.chip, self.channel)) {
            *e = json!({ "period": period, "duty": duty, "inversed": inversed, "enabled": enabled });
        }
        Ok(())
    }
    fn describe(&self) -> J {
        json!({ "chip": self.chip, "channel": self.channel, "pin": self.pin, "mock": true })
    }
}

impl Drop for MockPwm {
    fn drop(&mut self) {
        lock(&ST).pwm.remove(&(self.chip, self.channel));
    }
}

// ---------- I2C ----------

pub struct MockI2c {
    bus: u32,
}

pub fn i2c_open(bus: u32) -> Result<Box<dyn I2cBus>, String> {
    Ok(Box::new(MockI2c { bus }))
}

/// gpio.mockI2c(bus, addr, regs?) — a device with 256 8-bit registers and an
/// auto-incrementing register pointer (like most sensors and EEPROMs):
/// a write [reg, data…] sets the pointer then stores data; a read returns the
/// registers from the pointer on.
pub fn add_i2c(bus: u32, addr: u16, init: Vec<u8>) -> R {
    let mut regs = [0u8; 256];
    for (i, b) in init.iter().take(256).enumerate() {
        regs[i] = *b;
    }
    lock(&ST).i2c.insert((bus, addr), MI2c { regs, ptr: 0 });
    Ok(J::Null)
}

pub fn i2c_regs(bus: u32, addr: u16) -> R {
    match lock(&ST).i2c.get(&(bus, addr)) {
        Some(d) => Ok(jbytes(&d.regs)),
        None => Ok(J::Null),
    }
}

impl I2cBus for MockI2c {
    fn transfer(&self, addr: u16, w: &[u8], n: usize) -> Result<Vec<u8>, String> {
        let mut st = lock(&ST);
        let Some(d) = st.i2c.get_mut(&(self.bus, addr)) else {
            return Err(io_err!("i2c-{}: no device answered at 0x{:02x} (check the wiring and the address)", self.bus, addr));
        };
        if let Some((reg, data)) = w.split_first() {
            d.ptr = *reg;
            for b in data {
                d.regs[d.ptr as usize] = *b;
                d.ptr = d.ptr.wrapping_add(1);
            }
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(d.regs[d.ptr as usize]);
            d.ptr = d.ptr.wrapping_add(1);
        }
        Ok(out)
    }
    fn scan(&self) -> Result<Vec<u16>, String> {
        let st = lock(&ST);
        let mut v: Vec<u16> = st.i2c.keys().filter(|(b, a)| *b == self.bus && (0x08..=0x77).contains(a)).map(|(_, a)| *a).collect();
        v.sort();
        Ok(v)
    }
    fn bus(&self) -> u32 {
        self.bus
    }
}

// ---------- SPI ----------

pub struct MockSpi {
    bus: u32,
    cs: u32,
    cfg: Mutex<(u8, u8, u32, u64)>,
}

pub fn spi_open(bus: u32, cs: u32) -> Result<Box<dyn SpiDev>, String> {
    Ok(Box::new(MockSpi { bus, cs, cfg: Mutex::new((0, 8, 1_000_000, 0)) }))
}

impl SpiDev for MockSpi {
    /// a loopback: MISO wired to MOSI
    fn transfer(&self, tx: &[u8], _speed: u32) -> Result<Vec<u8>, String> {
        lock(&self.cfg).3 += 1;
        Ok(tx.to_vec())
    }
    fn configure(&self, mode: u8, bits: u8, speed: u32) -> Result<(), String> {
        let mut c = lock(&self.cfg);
        c.0 = mode;
        c.1 = bits;
        c.2 = speed;
        Ok(())
    }
    fn describe(&self) -> J {
        let c = *lock(&self.cfg);
        json!({ "bus": self.bus, "cs": self.cs, "mode": c.0 & 3, "lsbFirst": c.0 & 8 != 0, "csHigh": c.0 & 4 != 0, "bits": c.1, "speed": c.2, "transfers": c.3, "device": format!("/dev/spidev{}.{}", self.bus, self.cs), "mock": true })
    }
}
