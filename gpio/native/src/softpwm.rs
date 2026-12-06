//! Software PWM: a thread that toggles a requested output line. Good for LED
//! dimming and slow loads (up to a few kHz); the timing jitter of a Linux
//! thread (tens of µs, more under load) makes it unsuitable for precise
//! servo control — use a hardware PWM channel for that.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::{Line, LineCfg, PwmState, io_err, lock};

/// The shortest period accepted (10 kHz).
pub const MIN_PERIOD_NS: u64 = 100_000;

pub struct SoftPwm {
    line: Arc<dyn Line>,
    st: Arc<Mutex<PwmState>>,
    stop: Arc<AtomicBool>,
    cycles: Arc<AtomicU64>,
    th: Option<JoinHandle<()>>,
}

fn check(st: &PwmState) -> Result<(), String> {
    if st.period < MIN_PERIOD_NS {
        return Err(io_err!("software PWM: the period must be at least 100 µs (10 kHz); use a hardware PWM channel for faster signals"));
    }
    Ok(())
}

impl SoftPwm {
    pub fn start(line: Arc<dyn Line>, st: PwmState) -> Result<SoftPwm, String> {
        check(&st)?;
        let c = line.config();
        if !c.output {
            line.configure(LineCfg { output: true, value: 0, ..c })?;
        }
        let shared = Arc::new(Mutex::new(st));
        let stop = Arc::new(AtomicBool::new(false));
        let cycles = Arc::new(AtomicU64::new(0));
        let (l2, s2, stop2, c2) = (line.clone(), shared.clone(), stop.clone(), cycles.clone());
        let th = std::thread::Builder::new()
            .name("fogu-gpio-softpwm".into())
            .spawn(move || run(l2, s2, stop2, c2))
            .map_err(|e| io_err!("software PWM: cannot start a thread: {}", e))?;
        Ok(SoftPwm { line, st: shared, stop, cycles, th: Some(th) })
    }

    pub fn state(&self) -> PwmState {
        *lock(&self.st)
    }

    pub fn set(&self, st: PwmState) {
        *lock(&self.st) = st;
        if let Some(t) = &self.th {
            t.thread().unpark();
        }
    }

    pub fn check_set(&self, st: PwmState) -> Result<(), String> {
        check(&st)?;
        self.set(st);
        Ok(())
    }

    pub fn cycles(&self) -> u64 {
        self.cycles.load(Ordering::Relaxed)
    }
}

fn sleep_until(t: Instant, stop: &AtomicBool) {
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        if now >= t {
            return;
        }
        std::thread::park_timeout(t - now);
    }
}

fn run(line: Arc<dyn Line>, st: Arc<Mutex<PwmState>>, stop: Arc<AtomicBool>, cycles: Arc<AtomicU64>) {
    let mut last: Option<u8> = None;
    let set = |v: u8, last: &mut Option<u8>| {
        if *last != Some(v) {
            if line.write(v).is_err() {
                return false;
            }
            *last = Some(v);
        }
        true
    };
    let mut next = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let s = *lock(&st);
        let (on, off) = if s.inversed { (0u8, 1u8) } else { (1u8, 0u8) };
        let period = Duration::from_nanos(s.period.max(MIN_PERIOD_NS));
        if !s.enabled || s.duty == 0 {
            if !set(off, &mut last) {
                break;
            }
            // idle: wake up when set() changes something (or every 50 ms)
            std::thread::park_timeout(Duration::from_millis(50));
            next = Instant::now();
            continue;
        }
        if s.duty >= s.period {
            if !set(on, &mut last) {
                break;
            }
            std::thread::park_timeout(Duration::from_millis(50));
            next = Instant::now();
            continue;
        }
        let start = next.max(Instant::now() - period);
        if !set(on, &mut last) {
            break;
        }
        sleep_until(start + Duration::from_nanos(s.duty), &stop);
        if !set(off, &mut last) {
            break;
        }
        next = start + period;
        cycles.fetch_add(1, Ordering::Relaxed);
        sleep_until(next, &stop);
    }
}

impl Drop for SoftPwm {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.th.take() {
            t.thread().unpark();
            let _ = t.join();
        }
        let inversed = lock(&self.st).inversed;
        let _ = self.line.write(if inversed { 1 } else { 0 });
    }
}
