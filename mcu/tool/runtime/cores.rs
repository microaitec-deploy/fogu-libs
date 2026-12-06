
// ==== the second core, channels, atomics, mutexes (runtime/cores.rs) ============
// `mcu.spawn(f, { core: 1 })` runs a Fogu function on the other core of the
// ESP32 (esp-hal's CpuControl) or the RP2040 (the boot ROM's FIFO launch
// sequence). Core 1 code may use pins, waits, math, printing, channels,
// atomics and mutexes; the compiler refuses the shared peripherals and plain
// shared globals there. Channels are single-producer single-consumer rings
// (one core sends, the other receives); atomics and mutexes work from both
// cores and from handlers. Only linked into programs that use them.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// The chips without atomic read-modify-write (Cortex-M0+, RISC-V without the
/// A extension, the AVR) share the runtime's `critical` instead: interrupts
/// off on this core and, with two cores, the SIO / esp-hal lock.
fn next_index(counter: &'static mut usize, max: usize) -> usize {
    let i = critical(|| {
        let i = *counter;
        *counter += 1;
        i
    });
    if i >= max {
        fail(E_NO_UNIT, 0);
    }
    i
}

static mut CORE1_FN: Option<fn()> = None;
static CORE1_RUNNING: AtomicBool = AtomicBool::new(false);

/// The core this code runs on: 0 (the main program) or 1.
pub fn core_id() -> i32 {
    core_id_hw() as i32
}

fn core1_entry() {
    CORE1_RUNNING.store(true, Ordering::SeqCst);
    if let Some(f) = unsafe { CORE1_FN } {
        f();
    }
    CORE1_RUNNING.store(false, Ordering::SeqCst);
}

/// `mcu.coreRunning()`: whether the function given to `spawn` is still running.
pub fn core1_running() -> bool {
    CORE1_RUNNING.load(Ordering::SeqCst)
}

#[cfg(target_arch = "xtensa")]
mod hw {
    use super::*;
    use esp_hal::system::{CpuControl, Stack};
    static mut STACK: Stack<{ crate::CORE1_STACK }> = Stack::new();
    pub fn spawn_core1(f: fn()) -> bool {
        if CORE1_RUNNING.load(Ordering::SeqCst) {
            return false;
        }
        unsafe {
            CORE1_FN = Some(f);
            let mut cc = CpuControl::new(esp_hal::peripherals::CPU_CTRL::steal());
            match cc.start_app_core(&mut *(&raw mut STACK), core1_entry) {
                Ok(guard) => {
                    core::mem::forget(guard); // dropping it would park the core
                    core::mem::forget(cc);
                    true
                }
                Err(_) => false,
            }
        }
    }
}

#[cfg(all(target_arch = "arm", rp2040))]
mod hw {
    use super::*;
    const SIO: u32 = 0xD000_0000;
    static mut STACK: [u32; crate::CORE1_STACK / 4] = [0; crate::CORE1_STACK / 4];
    fn fifo_write(v: u32) {
        while rd(SIO + 0x50) & (1 << 1) == 0 {} // FIFO_ST.RDY
        wr(SIO + 0x54, v);
        cortex_m::asm::sev();
    }
    fn fifo_read() -> u32 {
        while rd(SIO + 0x50) & 1 == 0 {
            cortex_m::asm::wfe();
        }
        rd(SIO + 0x58)
    }
    fn fifo_drain() {
        while rd(SIO + 0x50) & 1 != 0 {
            let _ = rd(SIO + 0x58);
        }
    }
    extern "C" fn core1_start() -> ! {
        core1_entry();
        loop {
            cortex_m::asm::wfe();
        }
    }
    /// The launch handshake of the RP2040 datasheet (2.8.2): 0, 0, 1, the vector
    /// table, the stack pointer and the entry point, each echoed by core 1.
    pub fn spawn_core1(f: fn()) -> bool {
        if CORE1_RUNNING.load(Ordering::SeqCst) {
            return false;
        }
        unsafe {
            CORE1_FN = Some(f);
            let vtor = rd(0xE000_ED08);
            let sp = (&raw const STACK as u32) + crate::CORE1_STACK as u32;
            let entry = core1_start as *const () as u32;
            let cmds = [0u32, 0, 1, vtor, sp, entry];
            let mut seq = 0;
            let mut tries = 0u32;
            while seq < cmds.len() {
                let cmd = cmds[seq];
                if cmd == 0 {
                    fifo_drain();
                    cortex_m::asm::sev();
                }
                fifo_write(cmd);
                let resp = fifo_read();
                seq = if resp == cmd { seq + 1 } else { 0 };
                tries += 1;
                if tries > 64 {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(not(any(target_arch = "xtensa", all(target_arch = "arm", rp2040))))]
mod hw {
    pub fn spawn_core1(_f: fn()) -> bool {
        false
    }
}

/// `mcu.spawn(f, { core: 1 })`: true when the core started.
pub fn spawn_core1(f: fn()) -> bool {
    hw::spawn_core1(f)
}

// ---- channels: single-producer single-consumer rings ----------------------------

#[derive(Clone, Copy)]
pub enum Val {
    I(i32),
    S(Str),
    B(Bytes),
}

// the AVR's 2 KB of RAM: 2 channels of 4 slots, 4 atomics, 2 mutexes
#[cfg(target_arch = "avr")]
const CH_CAP: usize = 4;
#[cfg(not(target_arch = "avr"))]
const CH_CAP: usize = 16;
pub struct ChanData {
    slots: [Val; CH_CAP],
    head: AtomicUsize,
    tail: AtomicUsize,
    cap: usize,
}

#[cfg(target_arch = "avr")]
const NCH: usize = 2;
#[cfg(not(target_arch = "avr"))]
const NCH: usize = 8;
const EMPTY_CH: ChanData = ChanData { slots: [Val::I(0); CH_CAP], head: AtomicUsize::new(0), tail: AtomicUsize::new(0), cap: 0 };
static mut CHANS: [ChanData; NCH] = [const { EMPTY_CH }; NCH];
static mut NCHANS: usize = 0;

#[derive(Clone, Copy)]
pub struct Chan(pub u8);

impl Chan {
    pub const NONE: Chan = Chan(0xFF);

    /// `mcu.channel(capacity)`: up to 16 values waiting.
    pub fn new(capacity: i32) -> Chan {
        let i = next_index(unsafe { &mut *(&raw mut NCHANS) }, NCH);
        unsafe {
            CHANS[i].cap = (capacity.clamp(1, CH_CAP as i32)) as usize;
        }
        Chan(i as u8)
    }
    fn c(self) -> &'static ChanData {
        match unsafe { (*(&raw const CHANS)).get(self.0 as usize) } {
            Some(c) if c.cap > 0 => c,
            _ => fail(E_NET, 0),
        }
    }
    pub fn count(self) -> i32 {
        let c = self.c();
        c.head.load(Ordering::Acquire).wrapping_sub(c.tail.load(Ordering::Acquire)) as i32
    }
    pub fn available(self) -> bool {
        self.count() > 0
    }
    pub fn full(self) -> bool {
        self.count() as usize >= self.c().cap
    }
    /// Queues `v`; false when the channel is full. (Several senders: under the lock.)
    pub fn try_send(self, v: Val) -> bool {
        let c = self.c();
        critical(|| {
            let head = c.head.load(Ordering::Relaxed);
            if head.wrapping_sub(c.tail.load(Ordering::Acquire)) >= c.cap {
                return false;
            }
            unsafe {
                let p = (&raw const c.slots[head % c.cap]) as *mut Val;
                core::ptr::write_volatile(p, v);
            }
            c.head.store(head.wrapping_add(1), Ordering::Release);
            true
        })
    }
    /// Sends, waiting while the channel is full (the main core runs its handlers meanwhile).
    pub fn send(self, v: Val) {
        while !self.try_send(v) {
            wait_a_bit();
        }
    }
    pub fn try_receive(self) -> Option<Val> {
        let c = self.c();
        critical(|| {
            let tail = c.tail.load(Ordering::Relaxed);
            if c.head.load(Ordering::Acquire) == tail {
                return None;
            }
            let v = unsafe { core::ptr::read_volatile(&raw const c.slots[tail % c.cap]) };
            c.tail.store(tail.wrapping_add(1), Ordering::Release);
            Some(v)
        })
    }
    /// Receives, waiting for a value.
    pub fn receive(self) -> Val {
        loop {
            if let Some(v) = self.try_receive() {
                return v;
            }
            wait_a_bit();
        }
    }
}

/// Waiting on the main core runs the handlers; on core 1 it just pauses.
fn wait_a_bit() {
    if core_id() == 0 {
        poll();
    }
    delay_us(50); // in a task this yields to the others
}

pub fn val_int(v: Val) -> i32 {
    match v {
        Val::I(i) => i,
        Val::S(s) => s.parse_int().unwrap_or(0),
        Val::B(b) => b.len(),
    }
}
pub fn val_str(v: Val) -> Str {
    match v {
        Val::S(s) => s,
        Val::I(i) => int_to_str(i),
        Val::B(b) => b.text(),
    }
}
pub fn val_bytes(v: Val) -> Bytes {
    match v {
        Val::B(b) => b,
        Val::S(s) => s.bytes(),
        Val::I(i) => Bytes::of(&i.to_le_bytes()),
    }
}

fn int_to_str(i: i32) -> Str {
    let s = str_begin(0);
    print_int(i);
    str_end(s)
}

// ---- atomics and mutexes ------------------------------------------------------------

#[cfg(target_arch = "avr")]
const NATOM: usize = 4;
#[cfg(not(target_arch = "avr"))]
const NATOM: usize = 16;
static mut ATOMS: [i32; NATOM] = [0; NATOM];
static mut NATOMS: usize = 0;

/// `mcu.atomic(v)`: an int both cores (and handlers) may change.
#[derive(Clone, Copy)]
pub struct Atomic(pub u8);

impl Atomic {
    pub const NONE: Atomic = Atomic(0xFF);
    pub fn new(v: i32) -> Atomic {
        let i = next_index(unsafe { &mut *(&raw mut NATOMS) }, NATOM);
        unsafe { core::ptr::write_volatile(&raw mut ATOMS[i], v) };
        Atomic(i as u8)
    }
    fn p(self) -> *mut i32 {
        if self.0 as usize >= NATOM {
            fail(E_UNSET, 0);
        }
        unsafe { (&raw mut ATOMS[self.0 as usize]) as *mut i32 }
    }
    pub fn get(self) -> i32 {
        let p = self.p();
        critical(|| unsafe { core::ptr::read_volatile(p) })
    }
    pub fn set(self, v: i32) {
        let p = self.p();
        critical(|| unsafe { core::ptr::write_volatile(p, v) });
    }
    /// Adds `d` and returns the new value (a read-modify-write under the lock).
    pub fn add(self, d: i32) -> i32 {
        let p = self.p();
        critical(|| unsafe {
            let v = core::ptr::read_volatile(p).wrapping_add(d);
            core::ptr::write_volatile(p, v);
            v
        })
    }
}

#[cfg(target_arch = "avr")]
const NMUTEX: usize = 2;
#[cfg(not(target_arch = "avr"))]
const NMUTEX: usize = 8;
static mut MUTEXES: [bool; NMUTEX] = [false; NMUTEX];
/// The task holding each mutex (index + 1; 0 = none), for priority inheritance.
static mut MUTEX_OWNER: [u8; NMUTEX] = [0; NMUTEX];
/// The tasks waiting for each mutex (a bit per task index): `unlock` hands the
/// lock to the highest-priority one of them, so the task that just released it
/// cannot take it again first.
static mut MUTEX_WAIT: [u16; NMUTEX] = [0; NMUTEX];
static mut NMUTEXES: usize = 0;

/// `mcu.mutex()`: `lock()` waits, `tryLock()` does not, `unlock()`.
#[derive(Clone, Copy)]
pub struct Mutex(pub u8);

impl Mutex {
    pub const NONE: Mutex = Mutex(0xFF);
    pub fn new() -> Mutex {
        let i = next_index(unsafe { &mut *(&raw mut NMUTEXES) }, NMUTEX);
        Mutex(i as u8)
    }
    fn p(self) -> *mut bool {
        if self.0 as usize >= NMUTEX {
            fail(E_UNSET, 0);
        }
        unsafe { (&raw mut MUTEXES[self.0 as usize]) as *mut bool }
    }
    pub fn try_lock(self) -> bool {
        let p = self.p();
        let i = self.0 as usize;
        critical(|| unsafe {
            if core::ptr::read_volatile(p) {
                false
            } else {
                core::ptr::write_volatile(p, true);
                MUTEX_OWNER[i] = task_current() as u8 + 1;
                true
            }
        })
    }
    /// Waits for the lock; a lower-priority task holding it runs at this task's
    /// priority meanwhile (priority inheritance), so a middle one cannot starve it.
    pub fn lock(self) {
        let i = self.0 as usize;
        let me = task_current();
        loop {
            if self.try_lock() {
                return;
            }
            let owner = unsafe { MUTEX_OWNER[i] };
            if owner as usize == me + 1 {
                return; // handed over by the task that unlocked it
            }
            critical(|| unsafe { MUTEX_WAIT[i] |= 1 << (me & 15) });
            if owner > 0 {
                task_boost(owner as usize - 1, task_prio(me));
            }
            // a task sleeps until the unlock hands it the lock (20 ms at most); without
            // a scheduler (or on core 1) the wait polls
            let w = mutex_wait_us();
            if w == 0 || !in_task() {
                wait_a_bit();
            } else {
                task_sleep_until(micros_u32().wrapping_add(w));
            }
        }
    }
    pub fn unlock(self) {
        let p = self.p();
        let i = self.0 as usize;
        let (owner, next) = critical(|| unsafe {
            let o = MUTEX_OWNER[i];
            // the highest-priority waiter gets the lock at once
            let mut best: Option<usize> = None;
            let w = MUTEX_WAIT[i];
            for k in 0..16 {
                if w & (1 << k) != 0 && best.is_none_or(|b| task_prio(k) > task_prio(b)) {
                    best = Some(k);
                }
            }
            match best {
                Some(k) => {
                    MUTEX_WAIT[i] &= !(1 << k);
                    MUTEX_OWNER[i] = k as u8 + 1;
                }
                None => {
                    core::ptr::write_volatile(p, false);
                    MUTEX_OWNER[i] = 0;
                }
            }
            (o, best)
        });
        if owner > 0 {
            task_unboost(owner as usize - 1);
        }
        if let Some(k) = next {
            task_wake(k);
            yield_now(); // the new holder runs now if it is the higher one
        }
    }
    pub fn locked(self) -> bool {
        let p = self.p();
        critical(|| unsafe { core::ptr::read_volatile(p) })
    }
}
