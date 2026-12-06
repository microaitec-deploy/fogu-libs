
// ==== tasks on the ESP chips: esp-rtos (runtime/tasks_esp.rs) =====================
// The same `mcu.task` API as tasks.rs, on esp-rtos's preemptive scheduler
// (Espressif's pure-Rust RTOS that esp-radio runs on) through the
// esp-radio-rtos-driver interface: tasks with priorities, time slicing among
// equal priorities, sleeps that give the CPU up, and both cores on the ESP32.
// Fogu priority p (0..3; the main program is 1) is esp-rtos priority p + 1.
// A preempted task may be in the middle of anything, so what the runtime
// shares (the console queue, the output sink of prints and templates, the
// event bits, atomics, mutexes, channels) is locked: `MULTICORE` is true
// when tasks exist, and print statements take `out_lock` (a recursive mutex).

use core::ffi::c_void;
use esp_radio_rtos_driver as rtos;
use esp_radio_rtos_driver::semaphore::{SemaphoreHandle, SemaphoreKind};

const NTASK: usize = crate::TASK_SLOTS + 1;
const T_FREE: u8 = 0;
const T_RUNNING: u8 = 1;
const T_STOPPED: u8 = 3;

#[derive(Clone, Copy)]
struct TaskRec {
    ptr: Option<rtos::ThreadPtr>,
    state: u8,
    prio: u8,
    size: usize,
    name: Str,
    f: Option<fn()>,
}
const NO_TASK: TaskRec = TaskRec { ptr: None, state: T_FREE, prio: 1, size: 0, name: Str::EMPTY, f: None };
static mut TASKS: [TaskRec; NTASK] = [NO_TASK; NTASK];
static mut NTASKS: usize = 1;
static mut MAIN_PTR: Option<rtos::ThreadPtr> = None;
static mut OUT_LOCK: Option<SemaphoreHandle> = None;

#[derive(Clone, Copy)]
pub struct TaskHandle(pub u8);

pub const fn tasks_supported() -> bool {
    true
}

fn tasks_init() {
    unsafe {
        if MAIN_PTR.is_some() {
            return;
        }
        rtos_start();
        MAIN_PTR = Some(rtos::current_task());
        esp_rtos::CurrentThreadHandle::get().set_priority(2); // Fogu priority 1
        *(&raw mut OUT_LOCK) = Some(SemaphoreHandle::new(SemaphoreKind::RecursiveMutex));
    }
}

extern "C" fn task_entry(param: *mut c_void) {
    let i = param as usize;
    unsafe {
        if let Some(f) = TASKS[i].f {
            f();
        }
        TASKS[i].state = T_STOPPED;
        rtos::schedule_task_deletion(None);
    }
    loop {
        rtos::usleep(1_000_000);
    }
}

/// Creates a running task.
pub fn task_new(f: fn(), stack: i32, prio: i32, name: Str) -> TaskHandle {
    tasks_init();
    unsafe {
        if NTASKS >= NTASK {
            fail(E_NO_UNIT, 0);
        }
        let i = NTASKS;
        NTASKS += 1;
        let size = (stack.max(1024) as usize + 15) & !15;
        TASKS[i] = TaskRec { ptr: None, state: T_RUNNING, prio: prio.clamp(0, 3) as u8, size, name, f: Some(f) };
        let n = core::str::from_utf8(name.as_bytes()).unwrap_or("task");
        let ptr = rtos::task_create(n, task_entry, i as *mut c_void, prio.clamp(0, 3) as u32 + 1, None, size);
        TASKS[i].ptr = Some(ptr);
        TaskHandle(i as u8)
    }
}

/// Lets the other tasks run.
pub fn yield_now() {
    if unsafe { MAIN_PTR.is_some() } {
        rtos::yield_task();
    }
}

/// `mcu.delay` in a task: sleep until `until` (µs of `micros`).
pub fn task_sleep_until(until: u32) {
    let d = until.wrapping_sub(micros_u32());
    if (d as i32) > 0 {
        rtos::usleep(d);
    }
}

pub fn in_task() -> bool {
    unsafe { MAIN_PTR.is_some_and(|m| rtos::current_task() != m) }
}

pub fn task_count() -> i32 {
    unsafe { NTASKS as i32 - 1 }
}

pub fn sched_tick() {}
pub fn task_current() -> usize {
    unsafe { (*(&raw const TASKS)).iter().position(|t| t.ptr.is_some() && t.ptr == Some(rtos::current_task())).unwrap_or(0) }
}
pub fn task_prio(i: usize) -> u8 {
    unsafe { (*(&raw const TASKS)).get(i).map(|t| t.prio).unwrap_or(1) }
}
/// esp-rtos sets a priority only for the running thread: no inheritance here (its scheduler's rules).
pub fn task_boost(_i: usize, _p: u8) {}
pub fn task_unboost(_i: usize) {}
pub fn task_wake(_i: usize) {}
/// esp-rtos: the waiter polls the lock every 200 µs (no hand-off wake-up through its driver).
pub fn mutex_wait_us() -> u32 {
    200
}
pub fn delay_until(ms: i32) {
    let left = ms.wrapping_sub(millis());
    if left > 0 {
        delay_ms(left);
    }
}
pub fn cpu_main() -> i32 {
    -1
}

/// Printing and template building take this (recursive) lock, so a preempting task cannot interleave bytes.
pub fn task_out_lock() {
    if let Some(l) = unsafe { (*(&raw const OUT_LOCK)).as_ref() } {
        l.take(None);
    }
}
pub fn task_out_unlock() {
    if let Some(l) = unsafe { (*(&raw const OUT_LOCK)).as_ref() } {
        l.give();
    }
}

impl TaskHandle {
    pub const NONE: TaskHandle = TaskHandle(0xFF);
    fn t(self) -> Option<&'static mut TaskRec> {
        unsafe { (*(&raw mut TASKS)).get_mut(self.0 as usize).filter(|t| t.f.is_some()) }
    }
    pub fn ok(self) -> bool {
        self.0 != 0xFF
    }
    pub fn running(self) -> bool {
        self.t().is_some_and(|t| t.state == T_RUNNING)
    }
    pub fn stop(self) {
        if let Some(t) = self.t() {
            if t.state == T_RUNNING {
                t.state = T_STOPPED;
                if let Some(p) = t.ptr.take() {
                    unsafe { rtos::schedule_task_deletion(Some(p)) };
                }
            }
        }
    }
    pub fn name(self) -> Str {
        self.t().map(|t| t.name).unwrap_or(Str::EMPTY)
    }
    /// esp-rtos does not report stack use: -1.
    pub fn stack_used(self) -> i32 {
        -1
    }
    pub fn stack_size(self) -> i32 {
        self.t().map(|t| t.size as i32).unwrap_or(-1)
    }
    pub fn switches(self) -> i32 {
        -1
    }
    /// esp-rtos does not report CPU time per task: -1.
    pub fn cpu(self) -> i32 {
        -1
    }
}

/// `mcu.taskInfo(i)`: "name: running | stopped, priority p, stack N".
pub fn task_info(i: i32) -> Str {
    unsafe {
        let Some(t) = (*(&raw const TASKS)).get(i as usize + 1).filter(|t| t.f.is_some()) else { return Str::EMPTY };
        let mut s = t.name;
        s.push_bytes_lossy(b": ");
        s.push_bytes_lossy(if t.state == T_RUNNING { b"running" } else { b"stopped" });
        s.push_bytes_lossy(b", priority ");
        s.push_int_lossy(t.prio as i32);
        s.push_bytes_lossy(b", stack ");
        s.push_int_lossy(t.size as i32);
        s
    }
}
