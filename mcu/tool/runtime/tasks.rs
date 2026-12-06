// ==== tasks: a preemptive scheduler (runtime/tasks.rs) =================================
// `mcu.task(f, { stack, priority, name })` (or `fg f()`) runs a Fogu function
// on its own stack. The highest-priority ready task runs; equals share the CPU
// in 1 ms slices (the tick interrupt switches them), and a task that waits —
// delay, delayUntil, yield, a channel's receive / send, a mutex's lock — gives
// the CPU up at once. Switches can happen between any two statements, so the
// console and template building are protected (preemption is held off while a
// print runs), and shared counters want `mcu.atomic` / `mcu.mutex` (whose lock
// lends its priority to a lower task holding it: priority inheritance). The
// main program is task 0 (priority 1); its handlers keep running at its waits.
// Each task has a stack from a pool sized by the compiler (TASK_POOL), a guard
// word at its bottom (checked at every switch: "task stack overflow" stops the
// program), a high-water mark and its CPU time. Every switch goes through one
// routine per CPU: the PendSV exception on the Cortex-M (RP2040, STM32: the
// tick is SysTick), a full-register frame on the ATmega328P (the tick is
// Timer0's; `yield` builds the same frame and returns with reti). The ESP
// chips use tasks_esp.rs (esp-rtos).

const NTASK: usize = crate::TASK_SLOTS + 1;
const T_FREE: u8 = 0;
const T_READY: u8 = 1;
const T_WAITING: u8 = 2;
const T_STOPPED: u8 = 3;

#[derive(Clone, Copy)]
struct TaskRec {
    sp: usize,
    base: usize,
    size: usize,
    state: u8,
    prio: u8,
    /// Its own priority (`prio` may be raised by a mutex it holds).
    base_prio: u8,
    wake_at: u32,
    name: Str,
    f: Option<fn()>,
    switches: u32,
    /// CPU time in µs.
    run_us: u32,
}
const NO_TASK: TaskRec = TaskRec { sp: 0, base: 0, size: 0, state: T_FREE, prio: 1, base_prio: 1, wake_at: 0, name: Str::EMPTY, f: None, switches: 0, run_us: 0 };
/// Preemption held off (prints, template building): the tick does not switch.
static mut NO_PREEMPT: u8 = 0;
/// When the running task got the CPU (µs), for its CPU time.
static mut RAN_SINCE: u32 = 0;
static mut SCHED_START: u32 = 0;

static mut TASKS: [TaskRec; NTASK] = [NO_TASK; NTASK];
static mut NTASKS: usize = 1; // task 0 is the main program
static mut CURRENT: usize = 0;
static mut POOL: [u8; crate::TASK_POOL] = [0; crate::TASK_POOL];
static mut POOL_USED: usize = 0;
const GUARD: u32 = 0xDEAD_BEEF;
const FILL: u8 = 0xA5;

#[derive(Clone, Copy)]
pub struct TaskHandle(pub u8);

pub const fn tasks_supported() -> bool {
    cfg!(any(target_arch = "arm", target_arch = "avr"))
}

/// Creates a task; false when tasks are not available on this chip or the pool is full.
pub fn task_new(f: fn(), stack: i32, prio: i32, name: Str) -> TaskHandle {
    if !tasks_supported() {
        return TaskHandle(0xFF);
    }
    unsafe {
        let size = (stack.max(64) as usize + 15) & !15;
        if NTASKS >= NTASK || POOL_USED + size > crate::TASK_POOL {
            fail(E_NO_UNIT, 0);
        }
        if NTASKS == 1 {
            // the main program becomes task 0 (ready, priority 1; its stack is the main stack)
            TASKS[0].state = T_READY;
            TASKS[0].prio = 1;
            TASKS[0].base_prio = 1;
            TASKS[0].name = Str::of_lossy(b"main");
            SCHED_START = micros_u32();
            RAN_SINCE = SCHED_START;
            arch::preempt_start();
        }
        let i = NTASKS;
        NTASKS += 1;
        let base = (&raw mut POOL as *mut u8 as usize) + POOL_USED;
        POOL_USED += size;
        // fill for the high-water mark, the guard at the bottom
        core::ptr::write_bytes(base as *mut u8, FILL, size);
        core::ptr::write_volatile(base as *mut u32, GUARD);
        let t = &mut TASKS[i];
        *t = TaskRec { sp: 0, base, size, state: T_READY, prio: prio.clamp(0, 3) as u8, base_prio: prio.clamp(0, 3) as u8, wake_at: 0, name, f: Some(f), switches: 0, run_us: 0 };
        t.sp = arch::init_stack(base + size);
        TaskHandle(i as u8)
    }
}

/// The task's function runs here on the new stack, then the task stops.
extern "C" fn task_trampoline() {
    unsafe {
        let i = CURRENT;
        if let Some(f) = TASKS[i].f {
            f();
        }
        TASKS[i].state = T_STOPPED;
    }
    loop {
        yield_now();
    }
}

/// Picks the next runnable task: the highest priority, round-robin among
/// equals. Called with interrupts masked, inside the switch.
fn pick_next() -> usize {
    unsafe {
        let cur = CURRENT;
        let now = micros_u32();
        let mut best: Option<usize> = None;
        let mut best_prio = 0u8;
        for k in 1..=NTASKS {
            let i = (cur + k) % NTASKS;
            let t = &mut TASKS[i];
            let runnable = match t.state {
                T_READY => true,
                T_WAITING => {
                    if now.wrapping_sub(t.wake_at) as i32 >= 0 {
                        t.state = T_READY;
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if runnable && (best.is_none() || t.prio > best_prio) {
                best = Some(i);
                best_prio = t.prio;
            }
        }
        best.unwrap_or(cur)
    }
}

/// The switch itself (from the PendSV / tick / yield frame): saves `sp` for the
/// current task, accounts its CPU time, picks the next and returns its stack pointer.
extern "C" fn sched_switch(sp: usize) -> usize {
    unsafe {
        let cur = CURRENT;
        TASKS[cur].sp = sp;
        if cur != 0 && core::ptr::read_volatile(TASKS[cur].base as *const u32) != GUARD {
            fail(E_STACK, 0);
        }
        let now = micros_u32();
        let ran = now.wrapping_sub(RAN_SINCE);
        if (ran as i32) > 0 {
            TASKS[cur].run_us = TASKS[cur].run_us.wrapping_add(ran);
        }
        RAN_SINCE = now;
        let next = pick_next();
        if next != cur {
            TASKS[next].switches = TASKS[next].switches.wrapping_add(1);
            CURRENT = next;
        }
        TASKS[next].sp
    }
}

/// The tick (every ms): time slice over, or a sleeping task due → switch now,
/// unless a print holds preemption off (then at the next tick).
pub fn sched_tick() {
    unsafe {
        if NTASKS > 1 && NO_PREEMPT == 0 {
            arch::request_switch();
        }
    }
}

/// Gives the CPU up: the highest-priority ready task runs (this one again when none is better).
pub fn yield_now() {
    unsafe {
        if NTASKS <= 1 {
            return;
        }
    }
    arch::yield_switch();
}

/// `mcu.delay` inside a task: sleeps this task until `until` (µs), letting the
/// others run; the main task's handlers run at its own waits.
pub fn task_sleep_until(until: u32) {
    unsafe {
        let cur = CURRENT;
        TASKS[cur].state = T_WAITING;
        TASKS[cur].wake_at = until;
    }
    yield_now(); // with nothing else runnable the scheduler keeps this task (its loop re-checks the time)
}

/// Is this code running in a task other than the main program?
pub fn in_task() -> bool {
    unsafe { NTASKS > 1 && CURRENT != 0 }
}

pub fn task_count() -> i32 {
    unsafe { NTASKS as i32 - 1 }
}

/// Prints and template building: no preemption in the middle (a nesting count).
pub fn task_out_lock() {
    unsafe { NO_PREEMPT = NO_PREEMPT.saturating_add(1) };
}
pub fn task_out_unlock() {
    unsafe {
        if NO_PREEMPT > 0 {
            NO_PREEMPT -= 1;
        }
    }
}

/// The running task's index (0 = the main program) and priority, for the mutexes.
pub fn task_current() -> usize {
    unsafe { CURRENT }
}
pub fn task_prio(i: usize) -> u8 {
    unsafe { (*(&raw const TASKS)).get(i).map(|t| t.prio).unwrap_or(1) }
}
/// Priority inheritance: task `i` runs at least at `p` until `task_unboost`.
pub fn task_boost(i: usize, p: u8) {
    unsafe {
        if let Some(t) = (*(&raw mut TASKS)).get_mut(i) {
            if t.prio < p {
                t.prio = p;
            }
        }
    }
}
/// A task sleeping in a mutex's `lock` is woken by the `unlock` that handed it the lock.
pub fn task_wake(i: usize) {
    unsafe {
        if let Some(t) = (*(&raw mut TASKS)).get_mut(i) {
            if t.state == T_WAITING {
                t.state = T_READY;
            }
        }
    }
}
/// How long a mutex waiter sleeps before looking again (woken earlier by the unlock).
pub fn mutex_wait_us() -> u32 {
    20_000
}
pub fn task_unboost(i: usize) {
    unsafe {
        if let Some(t) = (*(&raw mut TASKS)).get_mut(i) {
            t.prio = t.base_prio;
        }
    }
}

/// `mcu.delayUntil(ms)`: waits until `millis()` reaches `ms` (a periodic task's
/// next slot, free of drift); returns at once when it is past.
pub fn delay_until(ms: i32) {
    let left = ms.wrapping_sub(millis());
    if left > 0 {
        delay_ms(left);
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
        self.t().is_some_and(|t| t.state == T_READY || t.state == T_WAITING)
    }
    /// Stops it (it will not run again; its stack is not reused).
    pub fn stop(self) {
        if let Some(t) = self.t() {
            t.state = T_STOPPED;
        }
    }
    pub fn name(self) -> Str {
        self.t().map(|t| t.name).unwrap_or(Str::EMPTY)
    }
    /// Bytes of its stack ever used (the high-water mark).
    pub fn stack_used(self) -> i32 {
        match self.t() {
            Some(t) => stack_used(t) as i32,
            None => -1,
        }
    }
    pub fn stack_size(self) -> i32 {
        self.t().map(|t| t.size as i32).unwrap_or(-1)
    }
    pub fn switches(self) -> i32 {
        self.t().map(|t| t.switches as i32).unwrap_or(-1)
    }
    /// Its share of the CPU since the scheduler started, in percent.
    pub fn cpu(self) -> i32 {
        match self.t() {
            Some(t) => cpu_percent(t.run_us),
            None => -1,
        }
    }
}

fn cpu_percent(run_us: u32) -> i32 {
    let total = micros_u32().wrapping_sub(unsafe { SCHED_START }).max(1);
    ((run_us as u64 * 100) / total as u64) as i32
}
/// `mcu.cpuMain()`: the main program's share (it idles in its waits: what no task needed).
pub fn cpu_main() -> i32 {
    unsafe { cpu_percent(TASKS[0].run_us) }
}

fn stack_used(t: &TaskRec) -> usize {
    let mut i = 4; // after the guard
    while i < t.size && unsafe { core::ptr::read_volatile((t.base + i) as *const u8) } == FILL {
        i += 1;
    }
    t.size - i
}

/// `mcu.taskInfo(i)`: "name: state, used/size bytes, N switches".
pub fn task_info(i: i32) -> Str {
    unsafe {
        let Some(t) = (*(&raw const TASKS)).get(i as usize + 1).filter(|t| t.f.is_some()) else { return Str::EMPTY };
        let mut s = t.name;
        s.push_bytes_lossy(b": ");
        s.push_bytes_lossy(match t.state {
            T_READY => b"ready",
            T_WAITING => b"waiting",
            _ => b"stopped",
        });
        s.push_bytes_lossy(b", stack ");
        s.push_int_lossy(stack_used(t) as i32);
        s.push_lossy(b'/');
        s.push_int_lossy(t.size as i32);
        s.push_bytes_lossy(b", ");
        s.push_int_lossy(t.switches as i32);
        s.push_bytes_lossy(b" switches, cpu ");
        s.push_int_lossy(cpu_percent(t.run_us));
        s.push_lossy(b'%');
        s
    }
}

// ---- the switch, per CPU ----------------------------------------------------------------

/// Cortex-M (RP2040, STM32): every switch is the PendSV exception (the lowest
/// priority): it pushes r4..r11 and the exception return value on the task's
/// stack, calls `sched_switch`, and returns into the next task's frame. A new
/// task's stack holds an exception frame that returns into the trampoline.
#[cfg(target_arch = "arm")]
mod arch {
    const ICSR: u32 = 0xE000_ED04;
    const SHPR3: u32 = 0xE000_ED20;
    const SYST_CSR: u32 = 0xE000_E010;
    pub fn request_switch() {
        unsafe { core::ptr::write_volatile(ICSR as *mut u32, 1 << 28) }; // PENDSVSET
    }
    pub fn yield_switch() {
        request_switch();
        cortex_m::asm::dsb();
        cortex_m::asm::isb(); // PendSV runs here (interrupts are on in thread code)
    }
    /// PendSV at the lowest priority; on the RP2040 SysTick becomes the 1 ms tick.
    pub fn preempt_start() {
        unsafe {
            let v = core::ptr::read_volatile(SHPR3 as *const u32);
            core::ptr::write_volatile(SHPR3 as *mut u32, v | (0xFF << 16));
            if cfg!(rp2040) {
                core::ptr::write_volatile((SYST_CSR + 4) as *mut u32, super::board::CLOCK_HZ / 1000 - 1); // RVR
                core::ptr::write_volatile((SYST_CSR + 8) as *mut u32, 0);
                core::ptr::write_volatile(SYST_CSR as *mut u32, 0b111); // processor clock, interrupt, enable
            }
        }
    }
    /// Thumb-1 (the M0+ and the M3/M4 alike).
    #[unsafe(naked)]
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn PendSV() {
        core::arch::naked_asm!(
            "push {{r4-r7, lr}}",
            "mov r4, r8", "mov r5, r9", "mov r6, r10", "mov r7, r11",
            "push {{r4-r7}}",
            "mov r0, sp",
            "bl {switch}",
            "mov sp, r0",
            "pop {{r4-r7}}",
            "mov r8, r4", "mov r9, r5", "mov r10, r6", "mov r11, r7",
            "pop {{r4-r7, pc}}",
            switch = sym super::sched_switch,
        )
    }
    #[cfg(rp2040)]
    #[cortex_m_rt::exception]
    fn SysTick() {
        super::sched_tick();
    }
    /// 8 words of exception frame (r0-r3, r12, lr, pc = the trampoline, xPSR with
    /// the Thumb bit) under 9 words of PendSV frame (r8-r11, r4-r7, EXC_RETURN).
    pub fn init_stack(top: usize) -> usize {
        let top = top & !7;
        let frame = top - 8 * 4;
        let sp = frame - 9 * 4;
        unsafe {
            for k in 0..17 {
                core::ptr::write_volatile((sp + 4 * k) as *mut u32, 0);
            }
            core::ptr::write_volatile((sp + 8 * 4) as *mut u32, 0xFFFF_FFF9); // return to thread mode, main stack
            core::ptr::write_volatile((frame + 6 * 4) as *mut u32, (super::task_trampoline as usize as u32) & !1); // pc
            core::ptr::write_volatile((frame + 7 * 4) as *mut u32, 0x0100_0000); // xPSR: Thumb
        }
        sp
    }
}

/// ATmega328P: the tick (Timer0 compare A, every ms) and `yield` save all 32
/// registers and SREG on the task's stack, call `sched_switch` and return with
/// `reti` into the next task's frame (so interrupts come back on either way).
#[cfg(target_arch = "avr")]
mod arch {
    pub fn request_switch() {}
    pub fn preempt_start() {}
    pub fn yield_switch() {
        unsafe { yield_frame() };
    }
    macro_rules! save_all {
        () => {
            concat!(
                "push r0\n", "in r0, 0x3f\n", "push r0\n",
                "push r1\n", "clr r1\n",
                "push r2\n", "push r3\n", "push r4\n", "push r5\n", "push r6\n", "push r7\n", "push r8\n", "push r9\n",
                "push r10\n", "push r11\n", "push r12\n", "push r13\n", "push r14\n", "push r15\n", "push r16\n", "push r17\n",
                "push r18\n", "push r19\n", "push r20\n", "push r21\n", "push r22\n", "push r23\n", "push r24\n", "push r25\n",
                "push r26\n", "push r27\n", "push r28\n", "push r29\n", "push r30\n", "push r31\n",
                "in r24, 0x3d\n", "in r25, 0x3e\n",
            )
        };
    }
    macro_rules! restore_all {
        () => {
            concat!(
                "out 0x3d, r24\n", "out 0x3e, r25\n",
                "pop r31\n", "pop r30\n", "pop r29\n", "pop r28\n", "pop r27\n", "pop r26\n",
                "pop r25\n", "pop r24\n", "pop r23\n", "pop r22\n", "pop r21\n", "pop r20\n", "pop r19\n", "pop r18\n",
                "pop r17\n", "pop r16\n", "pop r15\n", "pop r14\n", "pop r13\n", "pop r12\n", "pop r11\n", "pop r10\n",
                "pop r9\n", "pop r8\n", "pop r7\n", "pop r6\n", "pop r5\n", "pop r4\n", "pop r3\n", "pop r2\n",
                "pop r1\n", "pop r0\n", "out 0x3f, r0\n", "pop r0\n",
                "reti\n",
            )
        };
    }
    /// The tick: Timer0 compare A (the millisecond, then a switch when due).
    #[unsafe(naked)]
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn __vector_14() {
        core::arch::naked_asm!(
            save_all!(),
            "call {tick}",
            restore_all!(),
            tick = sym tick_switch,
        )
    }
    /// `yield`: the same frame, interrupts off while it is built (reti turns them on again).
    #[unsafe(naked)]
    unsafe extern "C" fn yield_frame() {
        core::arch::naked_asm!(
            "cli",
            save_all!(),
            "call {sw}",
            restore_all!(),
            sw = sym super::sched_switch,
        )
    }
    extern "C" fn tick_switch(sp: usize) -> usize {
        super::tick_ms();
        unsafe {
            if super::NTASKS > 1 && super::NO_PREEMPT == 0 {
                return super::sched_switch(sp);
            }
        }
        sp
    }
    /// A frame `restore_all` pops into a first call of the trampoline: 33 bytes
    /// (r0, SREG with interrupts on, r1, r2 … r31, pushed in that order so r0 sits
    /// highest) under the trampoline's address.
    pub fn init_stack(top: usize) -> usize {
        let w = tramp_word();
        unsafe {
            let t = top - 1;
            core::ptr::write_volatile(t as *mut u8, (w & 0xFF) as u8);
            core::ptr::write_volatile((t - 1) as *mut u8, (w >> 8) as u8);
            for k in 2..35 {
                core::ptr::write_volatile((t - k) as *mut u8, 0);
            }
            core::ptr::write_volatile((t - 3) as *mut u8, 0x80); // SREG: I
            t - 35
        }
    }
    #[unsafe(naked)]
    extern "C" fn tramp_word() -> u16 {
        core::arch::naked_asm!(
            "ldi r24, pm_lo8(__fogu_task_tramp)",
            "ldi r25, pm_hi8(__fogu_task_tramp)",
            "ret",
        )
    }
    #[unsafe(no_mangle)]
    extern "C" fn __fogu_task_tramp() {
        super::task_trampoline();
    }
}

/// RISC-V and Xtensa: the ESP chips run tasks_esp.rs instead.
#[cfg(not(any(target_arch = "arm", target_arch = "avr")))]
mod arch {
    pub fn request_switch() {}
    pub fn preempt_start() {}
    pub fn yield_switch() {}
    pub fn init_stack(top: usize) -> usize {
        top
    }
}
