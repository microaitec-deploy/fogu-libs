//! The real backend (Linux): GPIO lines through the GPIO character device
//! (`/dev/gpiochipN`, uAPI v2 with a v1 fallback, via `gpiocdev`), hardware
//! PWM through sysfs (`/sys/class/pwm/pwmchipN`), I2C through `/dev/i2c-N`
//! (I2C_RDWR, SMBus quick for scans) and SPI through `/dev/spidevB.C`.
//!
//! The character device works on every Raspberry Pi (including the Pi 5,
//! whose GPIOs sit behind the RP1 chip where the old `/dev/gpiomem` register
//! access no longer works) and on any other Linux board.

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gpiocdev::Request;
use gpiocdev::line::{Bias, Direction, EdgeDetection, EdgeKind, Value};
use serde_json::{Value as J, json};

use crate::{Drive, Edge, EventQ, I2cBus, Line, LineCfg, PinRef, Pull, PwmOut, R, SpiDev, event_json, io_err, lock};

const PERMISSION_HINT: &str =
    "add your user to the gpio group: `sudo usermod -aG gpio $USER`, then log out and back in (or run `newgrp gpio`)";
const NOT_A_PI: &str = "no GPIO chip found (/dev/gpiochip*): this does not look like a Raspberry Pi or another Linux board with GPIO. \
For development on a PC use the mock backend: gpio.mock(true) or FOGU_GPIO_MOCK=1";

/// The board model (/proc/device-tree/model), e.g. "Raspberry Pi 4 Model B Rev 1.4".
pub fn model() -> J {
    match std::fs::read("/proc/device-tree/model").or_else(|_| std::fs::read("/sys/firmware/devicetree/base/model")) {
        Ok(b) => J::from(String::from_utf8_lossy(&b).trim_end_matches('\0').trim().to_string()),
        Err(_) => J::Null,
    }
}

fn is_pi5() -> bool {
    model().as_str().is_some_and(|m| m.contains("Raspberry Pi 5") || m.contains("Compute Module 5") || m.contains("Raspberry Pi 500"))
}

/// An error from the kernel, with hints for the usual causes.
fn explain(what: &str, path: &Path, e: &dyn std::fmt::Display) -> String {
    let s = e.to_string();
    if s.contains("os error 13") || s.contains("ermission denied") {
        return io_err!("{}: permission denied on {}: {}", what, path.display(), PERMISSION_HINT);
    }
    if s.contains("os error 2)") || s.contains("No such file") {
        return io_err!("{}: {} not found", what, path.display());
    }
    io_err!("{}: {}", what, s)
}

fn chip_paths() -> Result<Vec<PathBuf>, String> {
    let mut v: Vec<PathBuf> = match std::fs::read_dir("/dev") {
        Ok(d) => d
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("gpiochip")))
            .collect(),
        Err(e) => return Err(io_err!("cannot list /dev: {}", e)),
    };
    v.sort_by(|a, b| gpiocdev::chip::path_compare(a, b));
    if v.is_empty() {
        return Err(io_err!("{}", NOT_A_PI));
    }
    Ok(v)
}

fn open_chip(p: &Path) -> Result<gpiocdev::Chip, String> {
    // a plain open first: its io::Error tells permission problems apart
    if let Err(e) = File::open(p) {
        return Err(explain("gpio", p, &e));
    }
    gpiocdev::Chip::from_path(p).map_err(|e| explain("gpio", p, &e))
}

fn bias_name(b: Option<Bias>) -> J {
    match b {
        Some(Bias::PullUp) => J::from("up"),
        Some(Bias::PullDown) => J::from("down"),
        Some(Bias::Disabled) => J::from("off"),
        None => J::Null,
    }
}

pub fn chips() -> R {
    let mut out = vec![];
    for p in chip_paths()? {
        let c = open_chip(&p)?;
        let i = c.info().map_err(|e| explain("gpio", &p, &e))?;
        out.push(json!({ "name": i.name, "label": i.label, "path": p.display().to_string(), "lines": i.num_lines }));
    }
    Ok(J::Array(out))
}

/// The chip a value names: 0 / "gpiochip0" / "/dev/gpiochip0" / a label ("pinctrl-rp1").
fn chip_path(v: &J) -> Result<PathBuf, String> {
    match v {
        J::Number(n) => Ok(PathBuf::from(format!("/dev/gpiochip{}", n))),
        J::String(s) if s.starts_with('/') => Ok(PathBuf::from(s)),
        J::String(s) if s.starts_with("gpiochip") => Ok(PathBuf::from(format!("/dev/{}", s))),
        J::String(s) if s.parse::<u32>().is_ok() => Ok(PathBuf::from(format!("/dev/gpiochip{}", s))),
        J::String(s) => {
            for p in chip_paths()? {
                if let Ok(c) = gpiocdev::Chip::from_path(&p) {
                    if c.info().is_ok_and(|i| i.label == *s) {
                        return Ok(p);
                    }
                }
            }
            Err(io_err!("no GPIO chip labelled \"{}\" (see gpio.chips())", s))
        }
        _ => Err(format!("option chip: expected a number, a name or a path, got {}", v)),
    }
}

/// The chip of the 40-pin header: BCM numbers are line offsets on it.
fn main_chip() -> Result<PathBuf, String> {
    let paths = chip_paths()?;
    const LABELS: [&str; 5] = ["pinctrl-rp1", "pinctrl-bcm2712", "pinctrl-bcm2711", "pinctrl-bcm2835", "raspberrypi-exp-gpio"];
    let mut found: Vec<(usize, PathBuf)> = vec![];
    let mut first_err = None;
    for p in &paths {
        match open_chip(p) {
            Ok(c) => {
                if let Ok(i) = c.info() {
                    if let Some(rank) = LABELS.iter().position(|l| *l == i.label) {
                        found.push((rank, p.clone()));
                    }
                }
            }
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    found.sort();
    if let Some((rank, p)) = found.into_iter().next() {
        if rank < 4 {
            return Ok(p);
        }
    }
    if let Some(e) = first_err {
        return Err(e);
    }
    Ok(paths[0].clone())
}

pub fn lines(chip: Option<&J>) -> R {
    let paths = match chip {
        Some(c) => vec![chip_path(c)?],
        None => chip_paths()?,
    };
    let mut out = vec![];
    for p in paths {
        let c = open_chip(&p)?;
        let cname = c.name();
        for i in c.line_info_iter().map_err(|e| explain("gpio", &p, &e))? {
            let i = i.map_err(|e| explain("gpio", &p, &e))?;
            out.push(json!({
                "chip": cname,
                "offset": i.offset,
                "name": i.name,
                "used": i.used,
                "consumer": i.consumer,
                "direction": if i.direction == Direction::Output { "out" } else { "in" },
                "activeLow": i.active_low,
                "bias": bias_name(i.bias),
            }));
        }
    }
    Ok(J::Array(out))
}

pub fn find(name: &str) -> R {
    chip_paths()?;
    match gpiocdev::find_named_line(name) {
        Some(f) => Ok(json!({ "chip": f.chip.file_name().map(|n| n.to_string_lossy().to_string()), "offset": f.info.offset, "name": f.info.name })),
        None => Ok(J::Null),
    }
}

// ---------- lines ----------

struct Watching {
    stop: Arc<AtomicBool>,
    q: Arc<EventQ>,
    th: Option<JoinHandle<()>>,
}

impl Watching {
    fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.th.take() {
            let _ = t.join();
        }
    }
}

pub struct CdevLine {
    req: Arc<Request>,
    chip: String,
    offset: u32,
    name: String,
    cfg: Mutex<LineCfg>,
    watching: Mutex<Option<Watching>>,
}

fn apply(c: &mut gpiocdev::request::Config, cfg: &LineCfg) {
    if cfg.output {
        c.as_output(if cfg.value == 1 { Value::Active } else { Value::Inactive });
        c.with_drive(match cfg.drive {
            Drive::PushPull => gpiocdev::line::Drive::PushPull,
            Drive::OpenDrain => gpiocdev::line::Drive::OpenDrain,
            Drive::OpenSource => gpiocdev::line::Drive::OpenSource,
        });
    } else {
        c.as_input();
    }
    if cfg.active_low {
        c.as_active_low();
    } else {
        c.as_active_high();
    }
    match cfg.pull {
        Pull::AsIs => {}
        Pull::Up => {
            c.with_bias(Bias::PullUp);
        }
        Pull::Down => {
            c.with_bias(Bias::PullDown);
        }
        Pull::Off => {
            c.with_bias(Bias::Disabled);
        }
    }
}

fn line_name(chip: &Path, offset: u32) -> String {
    gpiocdev::Chip::from_path(chip)
        .ok()
        .and_then(|c| c.line_info(offset).ok())
        .map(|i| i.name)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| format!("line {}", offset))
}

pub fn open_line(r: &PinRef, chip: Option<&J>, cfg: LineCfg, consumer: &str) -> Result<Arc<dyn Line>, String> {
    let (path, offset) = match r {
        PinRef::Bcm(n) => (
            match chip {
                Some(c) => chip_path(c)?,
                None => main_chip()?,
            },
            *n,
        ),
        PinRef::Name(s) => {
            chip_paths()?;
            match gpiocdev::find_named_line(s) {
                Some(f) => (f.chip.clone(), f.info.offset),
                None => return Err(io_err!("no GPIO line named \"{}\" (see gpio.lines())", s)),
            }
        }
    };
    let c = open_chip(&path)?;
    let n = c.info().map(|i| i.num_lines).unwrap_or(0);
    if offset >= n {
        return Err(io_err!("{} has no line {} (it has {} lines)", path.display(), offset, n));
    }
    let name = line_name(&path, offset);
    let mut cfgr = gpiocdev::request::Config::default();
    cfgr.on_chip(&path).with_line(offset);
    apply(&mut cfgr, &cfg);
    let req = Request::from_config(cfgr).with_consumer(consumer).request().map_err(|e| {
        let s = e.to_string();
        if s.contains("os error 16") || s.contains("busy") {
            let by = c.line_info(offset).map(|i| i.consumer).unwrap_or_default();
            io_err!(
                "{} ({} line {}) is busy: already used by \"{}\" — another program, a kernel driver or a dtoverlay (i2c, spi, w1-gpio, pwm…) owns it",
                name,
                path.display(),
                offset,
                by
            )
        } else {
            explain(&format!("cannot request {}", name), &path, &e)
        }
    })?;
    let chip_name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    Ok(Arc::new(CdevLine { req: Arc::new(req), chip: chip_name, offset, name, cfg: Mutex::new(cfg), watching: Mutex::new(None) }))
}

impl CdevLine {
    fn reconfigure(&self, cfg: &LineCfg, edge: Option<EdgeDetection>, debounce: Option<Duration>) -> Result<(), gpiocdev::Error> {
        let mut c = self.req.config();
        c.with_line(self.offset);
        apply(&mut c, cfg);
        c.with_edge_detection(edge);
        if let Some(d) = debounce {
            c.with_debounce_period(d);
        } else if !cfg.output {
            c.with_debounce_period(Duration::ZERO);
        }
        self.req.reconfigure(&c)
    }
    fn stop_watch(&self) {
        let w = lock(&self.watching).take();
        if let Some(w) = w {
            w.q.close("watch closed");
            w.stop();
        }
    }
}

impl Line for CdevLine {
    fn info(&self) -> J {
        let mut j = lock(&self.cfg).to_json();
        j["chip"] = J::from(self.chip.clone());
        j["offset"] = J::from(self.offset);
        j["name"] = J::from(self.name.clone());
        j["backend"] = J::from("cdev");
        j["watching"] = J::Bool(lock(&self.watching).is_some());
        j
    }
    fn offset(&self) -> u32 {
        self.offset
    }
    fn name(&self) -> String {
        self.name.clone()
    }
    fn read(&self) -> Result<u8, String> {
        match self.req.value(self.offset) {
            Ok(Value::Active) => Ok(1),
            Ok(Value::Inactive) => Ok(0),
            Err(e) => Err(io_err!("read {}: {}", self.name, e)),
        }
    }
    fn write(&self, v: u8) -> Result<(), String> {
        let mut c = lock(&self.cfg);
        if !c.output {
            return Err(io_err!("{} is an input: request it with gpio.output() or call setOutput() first", self.name));
        }
        self.req
            .set_value(self.offset, if v == 1 { Value::Active } else { Value::Inactive })
            .map_err(|e| io_err!("write {}: {}", self.name, e))?;
        c.value = v;
        Ok(())
    }
    fn configure(&self, cfg: LineCfg) -> Result<(), String> {
        if cfg.output {
            self.stop_watch();
        }
        self.reconfigure(&cfg, None, None).map_err(|e| io_err!("configure {}: {}", self.name, e))?;
        *lock(&self.cfg) = cfg;
        Ok(())
    }
    fn config(&self) -> LineCfg {
        *lock(&self.cfg)
    }
    fn watch(&self, edge: Edge, debounce: Duration, q: Arc<EventQ>) -> Result<(), String> {
        if lock(&self.watching).is_some() {
            return Err(io_err!("{} is already watched: close the other watch first", self.name));
        }
        let mut cfg = *lock(&self.cfg);
        cfg.output = false;
        let det = match edge {
            Edge::Rising => EdgeDetection::RisingEdge,
            Edge::Falling => EdgeDetection::FallingEdge,
            Edge::Both => EdgeDetection::BothEdges,
        };
        // kernel debounce (uAPI v2); without it, debounce in the thread
        let mut soft = None;
        let r = if debounce.is_zero() {
            self.reconfigure(&cfg, Some(det), None)
        } else {
            match self.reconfigure(&cfg, Some(det), Some(debounce)) {
                Ok(()) => Ok(()),
                Err(_) => {
                    soft = Some(debounce);
                    self.reconfigure(&cfg, Some(EdgeDetection::BothEdges), None)
                }
            }
        };
        r.map_err(|e| io_err!("watch {}: cannot enable edge detection: {}", self.name, e))?;
        *lock(&self.cfg) = cfg;
        let stop = Arc::new(AtomicBool::new(false));
        let (req, q2, stop2, off, name) = (self.req.clone(), q.clone(), stop.clone(), self.offset, self.name.clone());
        let th = std::thread::Builder::new()
            .name("fogu-gpio-watch".into())
            .spawn(move || watch_loop(req, q2, stop2, off, name, edge, soft))
            .map_err(|e| io_err!("watch: cannot start a thread: {}", e))?;
        *lock(&self.watching) = Some(Watching { stop, q, th: Some(th) });
        Ok(())
    }
    fn unwatch(&self) {
        self.stop_watch();
        let cfg = *lock(&self.cfg);
        let _ = self.reconfigure(&cfg, None, None);
    }
}

fn watch_loop(req: Arc<Request>, q: Arc<EventQ>, stop: Arc<AtomicBool>, off: u32, name: String, edge: Edge, soft: Option<Duration>) {
    let mut seq = 0u64;
    let mut reported = match req.value(off) {
        Ok(Value::Active) => 1u8,
        _ => 0u8,
    };
    // software debounce: (level, kernel timestamp, seen at)
    let mut pending: Option<(u8, u64, Instant)> = None;
    while !stop.load(Ordering::Relaxed) {
        let wait = match (soft, pending) {
            (Some(d), Some((_, _, at))) => d.saturating_sub(at.elapsed()).max(Duration::from_micros(100)),
            _ => Duration::from_millis(50),
        };
        match req.wait_edge_event(wait.min(Duration::from_millis(50))) {
            Ok(true) => match req.read_edge_event() {
                Ok(ev) => {
                    let rising = ev.kind == EdgeKind::Rising;
                    if soft.is_some() {
                        pending = Some((rising as u8, ev.timestamp_ns, Instant::now()));
                    } else {
                        seq += 1;
                        q.push(event_json(rising, ev.timestamp_ns, seq, off, &name));
                    }
                }
                Err(e) => {
                    q.close(&format!("watch {}: {}", name, e));
                    return;
                }
            },
            Ok(false) => {}
            Err(e) => {
                q.close(&format!("watch {}: {}", name, e));
                return;
            }
        }
        if let (Some(d), Some((lvl, ts, at))) = (soft, pending) {
            if at.elapsed() >= d {
                pending = None;
                if lvl != reported {
                    reported = lvl;
                    if edge.accepts(lvl == 1) {
                        seq += 1;
                        q.push(event_json(lvl == 1, ts + d.as_nanos() as u64, seq, off, &name));
                    }
                }
            }
        }
    }
}

impl Drop for CdevLine {
    fn drop(&mut self) {
        let w = lock(&self.watching).take();
        if let Some(w) = w {
            w.q.close("pin closed");
            w.stop();
        }
        // the request (and so the line) is released when the last Arc goes
    }
}

// ---------- hardware PWM (sysfs) ----------

const PWM_HINT: &str = "enable hardware PWM in /boot/firmware/config.txt (e.g. `dtoverlay=pwm-2chan` for GPIO18 + GPIO19, \
or `dtoverlay=pwm,pin=12,func=4` for GPIO12) and reboot";

fn pwm_chip_dir(n: u32) -> PathBuf {
    PathBuf::from(format!("/sys/class/pwm/pwmchip{}", n))
}

/// The Pi 5's RP1 PWM0 controller (4 channels).
fn pi5_pwm_chip() -> Option<u32> {
    let mut four = None;
    for e in std::fs::read_dir("/sys/class/pwm").ok()?.flatten() {
        let n = e.file_name().to_string_lossy().strip_prefix("pwmchip").and_then(|x| x.parse::<u32>().ok());
        let Some(n) = n else { continue };
        let dev = std::fs::read_link(e.path().join("device")).map(|p| p.display().to_string()).unwrap_or_default();
        if dev.contains("1f00098000") {
            return Some(n);
        }
        if std::fs::read_to_string(e.path().join("npwm")).is_ok_and(|s| s.trim() == "4") {
            four.get_or_insert(n);
        }
    }
    four
}

pub struct SysfsPwm {
    chip: u32,
    channel: u32,
    pin: Option<u32>,
    dir: PathBuf,
    exported: bool,
    last: Mutex<(u64, u64, bool, bool)>,
}

fn write_attr(p: &Path, v: &str) -> std::io::Result<()> {
    std::fs::write(p, v)
}

pub fn pwm_open(pin: Option<u32>, chip: Option<u32>, channel: Option<u32>) -> Result<Box<dyn PwmOut>, String> {
    let pi5 = is_pi5();
    let channel = match (channel, pin) {
        (Some(c), _) => c,
        (None, Some(p)) if pi5 => match p {
            12 => 0,
            13 => 1,
            18 => 2,
            19 => 3,
            _ => return Err(io_err!("GPIO{} has no hardware PWM on the Pi 5 (GPIO12/13/18/19 → channels 0-3); use gpio.softPwm({}) instead", p, p)),
        },
        (None, Some(p)) => crate::mock::pi4_channel(p)
            .ok_or_else(|| io_err!("GPIO{} has no hardware PWM (GPIO12/18 → channel 0, GPIO13/19 → channel 1); use gpio.softPwm({}) instead", p, p))?,
        (None, None) => 0,
    };
    let chip = match chip {
        Some(c) => c,
        None if pi5 => pi5_pwm_chip().unwrap_or(0),
        None => 0,
    };
    let base = pwm_chip_dir(chip);
    if !base.exists() {
        return Err(io_err!("no PWM controller {}: {}", base.display(), PWM_HINT));
    }
    let npwm = std::fs::read_to_string(base.join("npwm")).ok().and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0);
    if npwm > 0 && channel >= npwm {
        return Err(io_err!("pwmchip{} has {} channel(s); channel {} does not exist", chip, npwm, channel));
    }
    let dir = base.join(format!("pwm{}", channel));
    let mut exported = false;
    if !dir.exists() {
        write_attr(&base.join("export"), &channel.to_string()).map_err(|e| {
            let s = e.to_string();
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                io_err!("PWM: permission denied on {}/export: {}", base.display(), PERMISSION_HINT)
            } else if s.contains("os error 16") {
                io_err!("PWM channel {} of pwmchip{} is busy", channel, chip)
            } else {
                io_err!("PWM: cannot export channel {} of pwmchip{}: {}", channel, chip, e)
            }
        })?;
        exported = true;
    }
    // udev fixes the permissions of the new files a moment after the export
    let t0 = Instant::now();
    loop {
        let ok = OpenOptions::new().write(true).open(dir.join("period")).is_ok();
        if ok {
            break;
        }
        if t0.elapsed() > Duration::from_secs(2) {
            return Err(io_err!("PWM: cannot write {}/period: {}", dir.display(), PERMISSION_HINT));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let cur = |n: &str| std::fs::read_to_string(dir.join(n)).ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0);
    let last = (cur("period"), cur("duty_cycle"), false, false);
    Ok(Box::new(SysfsPwm { chip, channel, pin, dir, exported, last: Mutex::new(last) }))
}

impl PwmOut for SysfsPwm {
    fn apply(&self, period: u64, duty: u64, inversed: bool, enabled: bool) -> Result<(), String> {
        let mut last = lock(&self.last);
        let e = |what: &str, err: std::io::Error| io_err!("PWM {}: cannot set {}: {}", self.dir.display(), what, err);
        if last.3 && (!enabled || inversed != last.2) {
            write_attr(&self.dir.join("enable"), "0").map_err(|x| e("enable", x))?;
            last.3 = false;
        }
        // the duty cycle must never exceed the period
        if period < last.1 {
            write_attr(&self.dir.join("duty_cycle"), &duty.to_string()).map_err(|x| e("duty_cycle", x))?;
            write_attr(&self.dir.join("period"), &period.to_string()).map_err(|x| e("period", x))?;
        } else {
            if period != last.0 {
                write_attr(&self.dir.join("period"), &period.to_string()).map_err(|x| e("period", x))?;
            }
            write_attr(&self.dir.join("duty_cycle"), &duty.to_string()).map_err(|x| e("duty_cycle", x))?;
        }
        last.0 = period;
        last.1 = duty;
        if inversed != last.2 || !last.3 {
            // polarity can only change while disabled; some controllers do not support it
            let p = if inversed { "inversed" } else { "normal" };
            if let Err(x) = write_attr(&self.dir.join("polarity"), p) {
                if inversed {
                    return Err(e("polarity", x));
                }
            }
            last.2 = inversed;
        }
        if enabled && !last.3 {
            write_attr(&self.dir.join("enable"), "1").map_err(|x| e("enable", x))?;
            last.3 = true;
        }
        Ok(())
    }
    fn describe(&self) -> J {
        json!({ "chip": self.chip, "channel": self.channel, "pin": self.pin, "path": self.dir.display().to_string() })
    }
}

impl Drop for SysfsPwm {
    fn drop(&mut self) {
        let _ = write_attr(&self.dir.join("enable"), "0");
        if self.exported {
            let _ = write_attr(&pwm_chip_dir(self.chip).join("unexport"), &self.channel.to_string());
        }
    }
}

// ---------- I2C ----------

const I2C_RDWR: u64 = 0x0707;
const I2C_SLAVE: u64 = 0x0703;
const I2C_SMBUS: u64 = 0x0720;
const I2C_M_RD: u16 = 0x0001;

#[repr(C)]
struct I2cMsg {
    addr: u16,
    flags: u16,
    len: u16,
    buf: *mut u8,
}

#[repr(C)]
struct I2cRdwr {
    msgs: *mut I2cMsg,
    nmsgs: u32,
}

#[repr(C)]
struct SmbusIoctl {
    read_write: u8,
    command: u8,
    size: u32,
    data: *mut u8,
}

pub struct DevI2c {
    bus: u32,
    f: Mutex<File>,
}

fn errno() -> std::io::Error {
    std::io::Error::last_os_error()
}

pub fn i2c_open(bus: u32) -> Result<Box<dyn I2cBus>, String> {
    let p = PathBuf::from(format!("/dev/i2c-{}", bus));
    match OpenOptions::new().read(true).write(true).open(&p) {
        Ok(f) => Ok(Box::new(DevI2c { bus, f: Mutex::new(f) })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(io_err!(
            "{} not found: enable I2C with `sudo raspi-config nonint do_i2c 0` (or `dtparam=i2c_arm=on` in /boot/firmware/config.txt) and reboot",
            p.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Err(io_err!(
            "permission denied on {}: add your user to the i2c group: `sudo usermod -aG i2c $USER`, then log out and back in",
            p.display()
        )),
        Err(e) => Err(io_err!("cannot open {}: {}", p.display(), e)),
    }
}

impl I2cBus for DevI2c {
    fn transfer(&self, addr: u16, w: &[u8], n: usize) -> Result<Vec<u8>, String> {
        let f = lock(&self.f);
        let mut wbuf = w.to_vec();
        let mut rbuf = vec![0u8; n];
        let mut msgs = Vec::with_capacity(2);
        if !wbuf.is_empty() {
            msgs.push(I2cMsg { addr, flags: 0, len: wbuf.len() as u16, buf: wbuf.as_mut_ptr() });
        }
        if n > 0 {
            msgs.push(I2cMsg { addr, flags: I2C_M_RD, len: n as u16, buf: rbuf.as_mut_ptr() });
        }
        let mut data = I2cRdwr { msgs: msgs.as_mut_ptr(), nmsgs: msgs.len() as u32 };
        // SAFETY: the messages point into buffers that outlive the call.
        let r = unsafe { libc::ioctl(f.as_raw_fd(), I2C_RDWR as _, &mut data as *mut I2cRdwr) };
        if r < 0 {
            let e = errno();
            return Err(match e.raw_os_error() {
                Some(libc::ENXIO) | Some(libc::EREMOTEIO) | Some(libc::EIO) => {
                    io_err!("i2c-{}: no device answered at 0x{:02x} (check the wiring, the pull-ups and the address)", self.bus, addr)
                }
                Some(libc::ETIMEDOUT) => io_err!("i2c-{}: timeout talking to 0x{:02x} (bus stuck? check the wiring)", self.bus, addr),
                _ => io_err!("i2c-{} 0x{:02x}: {}", self.bus, addr, e),
            });
        }
        Ok(rbuf)
    }
    /// Like `i2cdetect -y`: an SMBus quick write, or a byte read for 0x30-0x37
    /// and 0x50-0x5f (EEPROMs that a quick write could corrupt). Addresses a
    /// kernel driver owns are listed too.
    fn scan(&self) -> Result<Vec<u16>, String> {
        let f = lock(&self.f);
        let fd = f.as_raw_fd();
        let mut out = vec![];
        for addr in 0x08u16..=0x77 {
            // SAFETY: plain ioctls on our own fd.
            let r = unsafe { libc::ioctl(fd, I2C_SLAVE as _, addr as libc::c_ulong) };
            if r < 0 {
                if errno().raw_os_error() == Some(libc::EBUSY) {
                    out.push(addr);
                }
                continue;
            }
            let read = (0x30..=0x37).contains(&addr) || (0x50..=0x5f).contains(&addr);
            let mut block = [0u8; 34];
            let mut d = if read {
                SmbusIoctl { read_write: 1, command: 0, size: 1, data: block.as_mut_ptr() }
            } else {
                SmbusIoctl { read_write: 0, command: 0, size: 0, data: std::ptr::null_mut() }
            };
            // SAFETY: `block` outlives the call.
            let r = unsafe { libc::ioctl(fd, I2C_SMBUS as _, &mut d as *mut SmbusIoctl) };
            if r >= 0 {
                out.push(addr);
            }
        }
        Ok(out)
    }
    fn bus(&self) -> u32 {
        self.bus
    }
}

// ---------- SPI ----------

const SPI_IOC_WR_MODE: u64 = 0x4001_6b01;
const SPI_IOC_WR_BITS_PER_WORD: u64 = 0x4001_6b03;
const SPI_IOC_WR_MAX_SPEED_HZ: u64 = 0x4004_6b04;
const SPI_IOC_MESSAGE_1: u64 = 0x4020_6b00;

#[repr(C)]
#[derive(Default)]
struct SpiTransfer {
    tx_buf: u64,
    rx_buf: u64,
    len: u32,
    speed_hz: u32,
    delay_usecs: u16,
    bits_per_word: u8,
    cs_change: u8,
    tx_nbits: u8,
    rx_nbits: u8,
    word_delay_usecs: u8,
    pad: u8,
}

pub struct DevSpi {
    bus: u32,
    cs: u32,
    f: Mutex<File>,
    cfg: Mutex<(u8, u8, u32)>,
}

pub fn spi_open(bus: u32, cs: u32) -> Result<Box<dyn SpiDev>, String> {
    let p = PathBuf::from(format!("/dev/spidev{}.{}", bus, cs));
    match OpenOptions::new().read(true).write(true).open(&p) {
        Ok(f) => Ok(Box::new(DevSpi { bus, cs, f: Mutex::new(f), cfg: Mutex::new((0, 8, 1_000_000)) })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(io_err!(
            "{} not found: enable SPI with `sudo raspi-config nonint do_spi 0` (or `dtparam=spi=on` in /boot/firmware/config.txt; SPI1 needs `dtoverlay=spi1-1cs`) and reboot",
            p.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Err(io_err!(
            "permission denied on {}: add your user to the spi group: `sudo usermod -aG spi $USER`, then log out and back in",
            p.display()
        )),
        Err(e) => Err(io_err!("cannot open {}: {}", p.display(), e)),
    }
}

impl SpiDev for DevSpi {
    fn transfer(&self, tx: &[u8], speed: u32) -> Result<Vec<u8>, String> {
        let f = lock(&self.f);
        let (_, bits, s) = *lock(&self.cfg);
        let mut rx = vec![0u8; tx.len()];
        let t = SpiTransfer {
            tx_buf: tx.as_ptr() as usize as u64,
            rx_buf: rx.as_mut_ptr() as usize as u64,
            len: tx.len() as u32,
            speed_hz: if speed > 0 { speed } else { s },
            bits_per_word: bits,
            ..Default::default()
        };
        // SAFETY: tx and rx outlive the call and have `len` bytes.
        let r = unsafe { libc::ioctl(f.as_raw_fd(), SPI_IOC_MESSAGE_1 as _, &t as *const SpiTransfer) };
        if r < 0 {
            let e = errno();
            if e.raw_os_error() == Some(libc::EMSGSIZE) {
                return Err(io_err!(
                    "spidev{}.{}: transfer of {} bytes is larger than the spidev buffer (4096 by default; raise it with spidev.bufsiz=65536 in /boot/firmware/cmdline.txt)",
                    self.bus,
                    self.cs,
                    tx.len()
                ));
            }
            return Err(io_err!("spidev{}.{}: {}", self.bus, self.cs, e));
        }
        Ok(rx)
    }
    fn configure(&self, mode: u8, bits: u8, speed: u32) -> Result<(), String> {
        let f = lock(&self.f);
        let fd = f.as_raw_fd();
        let e = |what: &str| io_err!("spidev{}.{}: cannot set {}: {}", self.bus, self.cs, what, errno());
        // SAFETY: ioctls that read one value from the pointer.
        unsafe {
            if libc::ioctl(fd, SPI_IOC_WR_MODE as _, &mode as *const u8) < 0 {
                return Err(e("the mode"));
            }
            if libc::ioctl(fd, SPI_IOC_WR_BITS_PER_WORD as _, &bits as *const u8) < 0 {
                return Err(e("the bits per word"));
            }
            if libc::ioctl(fd, SPI_IOC_WR_MAX_SPEED_HZ as _, &speed as *const u32) < 0 {
                return Err(e("the speed"));
            }
        }
        *lock(&self.cfg) = (mode, bits, speed);
        Ok(())
    }
    fn describe(&self) -> J {
        let c = *lock(&self.cfg);
        json!({ "bus": self.bus, "cs": self.cs, "mode": c.0 & 3, "lsbFirst": c.0 & 8 != 0, "csHigh": c.0 & 4 != 0, "bits": c.1, "speed": c.2, "device": format!("/dev/spidev{}.{}", self.bus, self.cs) })
    }
}
