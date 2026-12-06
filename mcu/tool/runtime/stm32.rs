//! Fogu MCU runtime for the STM32F1/F4: what the compiled Fogu program calls on the chip.
//!
//! Plain volatile register access (no HAL): clocks (PLL), GPIO, the serial
//! console (one USART, interrupt driven both ways), a 1 ms SysTick time base
//! with microsecond reads, external interrupts (EXTI), ADC1, timer PWM, I2C
//! and SPI. The chip family, the clock and the console USART come from
//! `board.rs`, generated per build.
//!
//! Clocks: F401 84 MHz and F411 100 MHz through the PLL (from the board's
//! HSE, else the internal HSI); F1 72 MHz from the 8 MHz crystal (HSE)
//! through the PLL, or 64 MHz from HSI/2 when no crystal starts. `--clock`
//! picks another PLL frequency, or the HSI alone (16 MHz F4, 8 MHz F1).
//! APB1 = HCLK/2, APB2 = HCLK, so every timer counts at HCLK.
//! Every interrupt goes to cortex-m-rt's `DefaultHandler` (no device crate),
//! which dispatches on the IRQ number.

use crate::board;
use core::ptr::{read_volatile, write_volatile};

#[inline(always)]
fn rd(a: u32) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}
#[inline(always)]
fn wr(a: u32, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}
#[inline(always)]
fn modify(a: u32, clear: u32, set: u32) {
    wr(a, (rd(a) & !clear) | set)
}

/// Reads a byte of a constant string.
#[inline(always)]
fn pbyte(p: *const u8) -> u8 {
    unsafe { *p }
}

pub fn critical<R>(f: impl FnOnce() -> R) -> R {
    cortex_m::interrupt::free(|_| f())
}

/// Sleeps until the next interrupt (SysTick wakes the core every millisecond).
fn idle() {
    cortex_m::asm::wfi();
}

// ---- RCC and clocks -------------------------------------------------------

const F4_RCC: u32 = 0x4002_3800;
const F4_AHB1ENR: u32 = F4_RCC + 0x30;
const F4_APB1ENR: u32 = F4_RCC + 0x40;
const F4_APB2ENR: u32 = F4_RCC + 0x44;

const F1_RCC: u32 = 0x4002_1000;
const F1_APB2ENR: u32 = F1_RCC + 0x18;
const F1_APB1ENR: u32 = F1_RCC + 0x1C;

fn apb1_on(bit: u32) {
    let r = if board::F4 { F4_APB1ENR } else { F1_APB1ENR };
    modify(r, 0, 1 << bit);
    let _ = rd(r);
}
fn apb2_on(bit: u32) {
    let r = if board::F4 { F4_APB2ENR } else { F1_APB2ENR };
    modify(r, 0, 1 << bit);
    let _ = rd(r);
}

/// The core clock after `clocks_init` (HCLK).
static mut HCLK: u32 = 8_000_000;

fn hclk() -> u32 {
    unsafe { read_volatile(&raw const HCLK) }
}
fn pclk1() -> u32 {
    hclk() / 2
}

fn clocks_init() {
    let mhz = board::CLOCK_HZ / 1_000_000;
    if board::F4 {
        // CFGR: AHB /1, APB1 /2, APB2 /1 (every timer counts at HCLK)
        modify(F4_RCC + 0x08, 0xFCF0, 0b100 << 10);
        if mhz == 16 {
            // --clock 16: the internal HSI alone, no PLL
            unsafe { write_volatile(&raw mut HCLK, 16_000_000) };
        } else {
            // PLL input 1 MHz (HSE / its MHz, or HSI 16 MHz / 16) × N / 4:
            // N = 336 → 84 MHz (F401), 400 → 100 MHz (F411)
            let n = mhz * 4;
            let q = (n + 47) / 48; // USB clock near 48 MHz (unused)
            let mut m = 16;
            let mut src = 0;
            if board::HSE_HZ != 0 && hse_start(board::HSE_BYPASS) {
                m = board::HSE_HZ / 1_000_000;
                src = 1 << 22;
            }
            apb1_on(28); // PWR
            modify(0x4000_7000, 0b11 << 14, if mhz > 84 { 0b11 << 14 } else { 0b10 << 14 }); // VOS
            let ws = (mhz - 1) / 30; // F401 at 84 MHz: 2, F411 at 100 MHz: 3 wait states at 3.3 V
            wr(0x4002_3C00, ws | (1 << 8) | (1 << 9) | (1 << 10)); // FLASH_ACR: latency, prefetch, I/D cache
            while rd(0x4002_3C00) & 0xF != ws {}
            wr(F4_RCC + 0x04, m | (n << 6) | (1 << 16) | src | (q << 24)); // PLLCFGR: M, N, P = 4, source, Q
            modify(F4_RCC, 0, 1 << 24); // PLLON
            while rd(F4_RCC) & (1 << 25) == 0 {}
            modify(F4_RCC + 0x08, 0b11, 0b10); // SW = PLL
            while (rd(F4_RCC + 0x08) >> 2) & 0b11 != 0b10 {}
            unsafe { write_volatile(&raw mut HCLK, board::CLOCK_HZ) };
        }
    } else if mhz == 8 {
        // --clock 8: the internal HSI alone, no PLL; APB1 /2, APB2 /1, ADC /6
        wr(F1_RCC + 0x04, (0b100 << 8) | (0b10 << 14));
        unsafe { write_volatile(&raw mut HCLK, 8_000_000) };
    } else {
        // the 8 MHz crystal × mhz/8 (72 MHz by default); else HSI/2 × mhz/4 (64 MHz at most)
        let hse = board::HSE_HZ == 8_000_000 && mhz % 8 == 0 && hse_start(board::HSE_BYPASS);
        let (src, mul, hz) = if hse {
            (1 << 16, mhz / 8, mhz * 1_000_000)
        } else {
            let k = if mhz > 64 { 16 } else { mhz / 4 };
            (0, k, k * 4_000_000)
        };
        let ws = if hz <= 24_000_000 { 0 } else if hz <= 48_000_000 { 1 } else { 2 };
        wr(0x4002_2000, ws | (1 << 4)); // FLASH_ACR: wait states, prefetch
        // CFGR: PLL source/multiplier (×2 = 0b0000), APB1 /2, APB2 /1, ADC /6
        wr(F1_RCC + 0x04, src | ((mul - 2) << 18) | (0b100 << 8) | (0b10 << 14));
        modify(F1_RCC, 0, 1 << 24); // PLLON
        while rd(F1_RCC) & (1 << 25) == 0 {}
        modify(F1_RCC + 0x04, 0b11, 0b10); // SW = PLL
        while (rd(F1_RCC + 0x04) >> 2) & 0b11 != 0b10 {}
        unsafe { write_volatile(&raw mut HCLK, hz) };
    }
    // keep the debug port alive while the core sleeps in WFI (ST-Link flashing)
    modify(0xE004_2004, 0, 0b111);
}

/// Starts the external clock (same RCC_CR bits on the F1 and F4); false
/// (and HSE off again) when it is not ready within about 20 ms.
fn hse_start(bypass: bool) -> bool {
    let cr = if board::F4 { F4_RCC } else { F1_RCC };
    modify(cr, 0, if bypass { 1 << 18 } else { 0 }); // HSEBYP
    modify(cr, 0, 1 << 16); // HSEON
    for _ in 0..100_000 {
        if rd(cr) & (1 << 17) != 0 {
            return true;
        }
    }
    modify(cr, (1 << 16) | (1 << 18), 0);
    false
}

fn gpio_clock_on(port: u8) {
    if board::F4 {
        modify(F4_AHB1ENR, 0, 1 << port);
        let _ = rd(F4_AHB1ENR); // the clock needs a couple of cycles
    } else {
        // IOPxEN = bit 2 + port; AFIOEN = bit 0
        modify(F1_APB2ENR, 0, (1 << (2 + port)) | 1);
        let _ = rd(F1_APB2ENR);
    }
}

fn nvic_enable(irq: u16) {
    wr(0xE000_E100 + 4 * (irq as u32 / 32), 1 << (irq % 32));
}

// ---- GPIO -----------------------------------------------------------------

/// A pin: port index (A = 0, B = 1, … H = 7) and number 0..15.
#[derive(Clone, Copy)]
pub struct Pin {
    port: u8,
    n: u8,
}

const NO_PORT: u8 = 0xFF;

impl Pin {
    /// Value of a global pin variable before its `const` line has run.
    pub const NONE: Pin = Pin { port: NO_PORT, n: 0 };

    pub const fn at(port: u8, n: u8) -> Pin {
        Pin { port, n }
    }

    fn base(self) -> u32 {
        if self.port == NO_PORT {
            fail(E_PIN_UNSET, 0);
        }
        if board::F4 {
            0x4002_0000 + 0x400 * self.port as u32
        } else {
            0x4001_0800 + 0x400 * self.port as u32
        }
    }

    fn reg_idr(self) -> u32 {
        self.base() + if board::F4 { 0x10 } else { 0x08 }
    }
    fn reg_odr(self) -> u32 {
        self.base() + if board::F4 { 0x14 } else { 0x0C }
    }
    fn reg_bsrr(self) -> u32 {
        self.base() + if board::F4 { 0x18 } else { 0x10 }
    }

    /// F1: writes the 4-bit CNF/MODE field of the pin.
    fn f1_config(self, nibble: u32) {
        let reg = self.base() + if self.n < 8 { 0x00 } else { 0x04 };
        let shift = (self.n as u32 % 8) * 4;
        modify(reg, 0xF << shift, nibble << shift);
    }

    /// F4: alternate function `af`, open drain or push-pull, pull (0 none, 1 up), fast.
    fn f4_af(self, af: u32, open_drain: bool, pull: u32) {
        let b = self.base();
        let s = self.n as u32 * 2;
        let (afr, sh) = if self.n < 8 { (b + 0x20, self.n as u32 * 4) } else { (b + 0x24, (self.n as u32 - 8) * 4) };
        modify(afr, 0xF << sh, af << sh);
        modify(b + 0x04, 1 << self.n, if open_drain { 1 << self.n } else { 0 }); // OTYPER
        modify(b + 0x08, 0b11 << s, 0b10 << s); // OSPEEDR: fast
        modify(b + 0x0C, 0b11 << s, pull << s); // PUPDR
        modify(b, 0b11 << s, 0b10 << s); // MODER: alternate function
    }

    /// Analog mode (ADC input).
    fn analog(self) {
        gpio_clock_on(self.port);
        if board::F4 {
            let s = self.n as u32 * 2;
            modify(self.base() + 0x0C, 0b11 << s, 0);
            modify(self.base(), 0b11 << s, 0b11 << s);
        } else {
            self.f1_config(0b0000);
        }
    }

    /// Push-pull output.
    pub fn output(self) -> Pin {
        let b = self.base();
        gpio_clock_on(self.port);
        if board::F4 {
            let s = self.n as u32 * 2;
            modify(b + 0x04, 1 << self.n, 0); // OTYPER: push-pull
            modify(b + 0x0C, 0b11 << s, 0); // PUPDR: none
            modify(b, 0b11 << s, 0b01 << s); // MODER: output
        } else {
            self.f1_config(0b0010); // output 2 MHz, push-pull
        }
        self
    }

    /// Input; `pull`: 0 = none (floating), 1 = pull-up, 2 = pull-down.
    pub fn input(self, pull: u32) -> Pin {
        let b = self.base();
        gpio_clock_on(self.port);
        if board::F4 {
            let s = self.n as u32 * 2;
            modify(b, 0b11 << s, 0); // MODER: input
            modify(b + 0x0C, 0b11 << s, pull << s); // PUPDR
        } else if pull == 0 {
            self.f1_config(0b0100); // floating input
        } else {
            self.f1_config(0b1000); // input with pull-up/down (chosen by ODR)
            if pull == 1 { self.high() } else { self.low() }
        }
        self
    }

    pub fn high(self) {
        wr(self.reg_bsrr(), 1 << self.n);
    }
    pub fn low(self) {
        wr(self.reg_bsrr(), 1 << (self.n as u32 + 16));
    }
    pub fn write(self, v: bool) {
        if v { self.high() } else { self.low() }
    }
    pub fn toggle(self) {
        if rd(self.reg_odr()) & (1 << self.n) != 0 { self.low() } else { self.high() }
    }
    pub fn read(self) -> bool {
        rd(self.reg_idr()) & (1 << self.n) != 0
    }
}

// ---- serial console -------------------------------------------------------

const SR: u32 = 0x00;
const DR: u32 = 0x04;
const BRR: u32 = 0x08;
const CR1: u32 = 0x0C;
const TXEIE: u32 = 1 << 7;
const RXNEIE: u32 = 1 << 5;

fn serial_init() {
    let (tx_port, tx_n) = board::TX;
    let (rx_port, rx_n) = board::RX;
    let (tx, rx) = (Pin::at(tx_port, tx_n), Pin::at(rx_port, rx_n));
    gpio_clock_on(tx_port);
    gpio_clock_on(rx_port);
    let pclk = if board::USART_NUM == 2 {
        apb1_on(17);
        pclk1()
    } else {
        apb2_on(if board::F4 { 4 } else { 14 });
        hclk()
    };
    if board::F4 {
        tx.f4_af(board::AF, false, 0);
        rx.f4_af(board::AF, false, 1);
    } else {
        tx.f1_config(0b1011); // alternate function push-pull, 50 MHz
        rx.f1_config(0b0100); // floating input
    }
    let u = board::USART;
    wr(u + BRR, (pclk + board::BAUD / 2) / board::BAUD);
    wr(u + CR1, (1 << 13) | (1 << 3) | (1 << 2) | RXNEIE); // UE | TE | RE | RX interrupt, 8N1
    nvic_enable(board::USART_IRQ);
}

fn putc_direct(b: u8) {
    let u = board::USART;
    while rd(u + SR) & (1 << 7) == 0 {} // TXE
    wr(u + DR, b as u32);
}

/// Queues a byte for the console; the USART interrupt sends it.
pub fn putc(b: u8) {
    if tx_push(b) {
        modify(board::USART + CR1, 0, TXEIE);
    } else {
        putc_direct(b);
    }
}

fn usart_isr() {
    let u = board::USART;
    let sr = rd(u + SR);
    if sr & ((1 << 5) | (1 << 3)) != 0 {
        rx_push((rd(u + DR) & 0xFF) as u8); // also clears an overrun
    }
    if sr & (1 << 7) != 0 && rd(u + CR1) & TXEIE != 0 {
        match tx_pop() {
            Some(b) => wr(u + DR, b as u32),
            None => modify(u + CR1, TXEIE, 0),
        }
    }
}

/// Next received byte, or -1 if none is waiting.
pub fn getc() -> i32 {
    rx_pop()
}

pub fn available() -> bool {
    rx_ready()
}

/// Waits until everything queued has gone out.
pub fn flush() {
    while !tx_empty() {
        core::hint::spin_loop();
    }
    while rd(board::USART + SR) & (1 << 6) == 0 {} // TC
}

// ---- time -----------------------------------------------------------------

static mut TICKS: u32 = 0;

#[cortex_m_rt::exception]
fn SysTick() {
    unsafe { write_volatile(&raw mut TICKS, read_volatile(&raw const TICKS).wrapping_add(1)) };
    sched_tick();
}

fn systick_init() {
    wr(0xE000_E014, hclk() / 1000 - 1); // RVR
    wr(0xE000_E018, 0); // CVR
    wr(0xE000_E010, 0b111); // CSR: enable, interrupt, core clock
}

fn ticks() -> u32 {
    unsafe { read_volatile(&raw const TICKS) }
}

/// Milliseconds since start (wraps after about 24 days).
pub fn millis() -> i32 {
    ticks() as i32
}

/// Microseconds since start: the tick count plus the SysTick counter.
fn micros_u32() -> u32 {
    let per_us = hclk() / 1_000_000;
    let reload = rd(0xE000_E014);
    loop {
        let t = ticks();
        let v = rd(0xE000_E018);
        if ticks() == t {
            return t.wrapping_mul(1000).wrapping_add((reload - v) / per_us);
        }
    }
}

// ---- external interrupts (EXTI) -------------------------------------------

/// Handler slot per EXTI line (0xFF: none) and the port of that line.
static mut EXTI_SLOT: [u8; 16] = [0xFF; 16];
static mut EXTI_PORT: [u8; 16] = [0; 16];

fn exti_base() -> u32 {
    if board::F4 { 0x4001_3C00 } else { 0x4001_0400 }
}

/// Calls handler `slot` (from `poll`) after an edge on `pin`: 1 rising,
/// 2 falling, 3 both. One pin per pin number (EXTI line) on the STM32.
pub fn on_edge(pin: Pin, edge: u8, slot: u8, debounce: bool) {
    let hw = edge_register(slot, edge, debounce) as u32;
    let n = pin.n as usize;
    let _ = pin.base();
    let exticr = if board::F4 {
        apb2_on(14); // SYSCFG
        0x4001_3808
    } else {
        gpio_clock_on(pin.port); // and AFIO
        0x4001_0008
    } + 4 * (n as u32 / 4);
    critical(|| {
        modify(exticr, 0xF << ((n % 4) * 4), (pin.port as u32) << ((n % 4) * 4));
        unsafe {
            EXTI_SLOT[n] = slot;
            EXTI_PORT[n] = pin.port;
        }
        let e = exti_base();
        modify(e + 0x08, 1 << n, if hw & 1 != 0 { 1 << n } else { 0 }); // RTSR
        modify(e + 0x0C, 1 << n, if hw & 2 != 0 { 1 << n } else { 0 }); // FTSR
        wr(e + 0x14, 1 << n); // clear a stale pending bit
        modify(e, 0, 1 << n); // IMR
    });
    nvic_enable(match n {
        0..=4 => 6 + n as u16,
        5..=9 => 23,
        _ => 40,
    });
}

/// The handler slot registered on `pin` (0xFF: none).
fn slot_of_pin(pin: Pin) -> u8 {
    let n = pin.n as usize;
    unsafe { if n < 16 && EXTI_PORT[n] == pin.port { EXTI_SLOT[n] } else { 0xFF } }
}
/// `pin.off()` / `pin.on()`: the EXTI line's interrupt mask.
pub fn pin_irq_enable(pin: Pin, on: bool) {
    let n = pin.n as u32;
    let e = exti_base();
    if on {
        wr(e + 0x14, 1 << n);
        modify(e, 0, 1 << n);
    } else {
        modify(e, 1 << n, 0);
    }
}
pub fn pin_irq_detach(pin: Pin) {
    pin_irq_enable(pin, false);
    unsafe { EXTI_SLOT[pin.n as usize] = 0xFF };
}
/// NVIC priority of the pin's EXTI interrupt: 0 (highest) .. 3.
pub fn pin_irq_priority(pin: Pin, prio: u8) {
    let irq = match pin.n {
        0..=4 => 6 + pin.n as u32,
        5..=9 => 23,
        _ => 40,
    };
    unsafe { core::ptr::write_volatile((0xE000_E400 + irq) as *mut u8, (prio.min(3) << 6) | 0x10) };
}
/// Interrupts masked / unmasked (PRIMASK).
pub fn irq_set(on: bool) {
    if on {
        unsafe { cortex_m::interrupt::enable() };
    } else {
        cortex_m::interrupt::disable();
    }
}

fn exti_isr() {
    let e = exti_base();
    let pr = rd(e + 0x14) & rd(e);
    wr(e + 0x14, pr);
    for n in 0..16 {
        if pr & (1 << n) != 0 {
            let (slot, port) = unsafe { (EXTI_SLOT[n], EXTI_PORT[n]) };
            if slot != 0xFF {
                edge_event(slot, Pin::at(port, n as u8).read());
            }
        }
    }
}

// ---- the hardware alarm of mcu.timer: TIM5 on the F4 (32-bit), TIM2 on the F1 (16-bit) ----

const ALARM_TIM: u32 = if board::F4 { 0x4000_0C00 } else { 0x4000_0000 };
static mut ALARM_ON: bool = false;

fn alarm_init() {
    if unsafe { ALARM_ON } {
        return;
    }
    apb1_on(if board::F4 { 3 } else { 0 });
    wr(ALARM_TIM + 0x28, hclk() / 1_000_000 - 1); // PSC: the timer clock is HCLK (APB1 /2 × 2): 1 MHz
    wr(ALARM_TIM + 0x2C, if board::F4 { 0xFFFF_FFFF } else { 0xFFFF }); // ARR
    wr(ALARM_TIM + 0x14, 1); // EGR: load the prescaler
    wr(ALARM_TIM + 0x10, 0); // SR
    wr(ALARM_TIM + 0x00, 1); // CR1: CEN
    nvic_enable(if board::F4 { 50 } else { 28 });
    unsafe { ALARM_ON = true };
}

/// The alarm at `at` (µs of `micros`): a compare on the free-running 1 MHz
/// counter; the F1's 16-bit timer takes at most 50 ms at a time (the
/// interrupt re-arms for the rest).
fn hw_alarm_set(at: u32) {
    alarm_init();
    let mut delta = at.wrapping_sub(micros_u32());
    if !board::F4 && delta > 50_000 {
        delta = 50_000;
    }
    let cnt = rd(ALARM_TIM + 0x24);
    wr(ALARM_TIM + 0x34, cnt.wrapping_add(delta.max(3)) & if board::F4 { 0xFFFF_FFFF } else { 0xFFFF }); // CCR1
    wr(ALARM_TIM + 0x10, 0); // clear CC1IF
    wr(ALARM_TIM + 0x0C, 1 << 1); // DIER: CC1IE
}
fn hw_alarm_stop() {
    if unsafe { ALARM_ON } {
        wr(ALARM_TIM + 0x0C, 0);
    }
}
fn timer_isr() {
    wr(ALARM_TIM + 0x10, 0);
    timers_isr();
}

#[cortex_m_rt::exception]
unsafe fn DefaultHandler(irqn: i16) {
    match irqn {
        6..=10 | 23 | 40 => exti_isr(),
        3 | 41 => rtc_wake_isr(),
        67 => usb_hid_isr(),
        28 | 50 => timer_isr(),
        37 | 38 | 39 | 71 => {
            if irqn == board::USART_IRQ as i16 {
                usart_isr()
            } else {
                uart_isr_hook(irqn)
            }
        }
        _ => {}
    }
}

// ---- ADC ------------------------------------------------------------------

/// An ADC1 channel (`mcu.adc(...)`).
#[derive(Clone, Copy)]
pub struct Adc {
    ch: u8,
}

const ADC: u32 = if board::F4 { 0x4001_2000 } else { 0x4001_2400 };
static mut ADC_ON: bool = false;
/// Supply voltage (VDDA) in mV, measured once through VREFINT on the F4.
static mut VDDA: i32 = 3300;

fn adc_init() {
    if unsafe { ADC_ON } {
        return;
    }
    if board::F4 {
        apb2_on(8);
        modify(0x4001_2304, (0b11 << 16) | (1 << 23), (0b01 << 16) | (1 << 23)); // CCR: /4, TSVREFE
        wr(ADC + 0x08, 1); // CR2: ADON
        delay_us(20);
    } else {
        apb2_on(9);
        // ADON, software trigger (EXTSEL = 111, EXTTRIG), TSVREFE
        wr(ADC + 0x08, 1 | (0b111 << 17) | (1 << 20) | (1 << 23));
        delay_us(20);
        modify(ADC + 0x08, 0, 1 << 3); // RSTCAL
        while rd(ADC + 0x08) & (1 << 3) != 0 {}
        modify(ADC + 0x08, 0, 1 << 2); // CAL
        while rd(ADC + 0x08) & (1 << 2) != 0 {}
    }
    // longest sampling time on every channel (480 / 239.5 cycles): fine for
    // the internal sensors and for high-impedance sources
    wr(ADC + 0x0C, 0x07FF_FFFF);
    wr(ADC + 0x10, 0x3FFF_FFFF);
    unsafe { ADC_ON = true };
    if board::F4 {
        let cal = unsafe { read_volatile(0x1FFF_7A2A as *const u16) } as i32; // VREFINT at 3.3 V
        let raw = adc_convert(17);
        if raw > 0 && cal > 0 {
            unsafe { VDDA = 3300 * cal / raw };
        }
    }
}

fn adc_convert(ch: u8) -> i32 {
    wr(ADC + 0x34, ch as u32); // SQR3: one conversion of `ch`
    let start = if board::F4 { 1 << 30 } else { 1 << 22 };
    modify(ADC + 0x08, 0, start); // SWSTART
    while rd(ADC) & (1 << 1) == 0 {} // EOC
    (rd(ADC + 0x4C) & 0xFFF) as i32
}

/// Bits of a raw reading.
pub const ADC_BITS: u32 = 12;

impl Adc {
    pub const NONE: Adc = Adc { ch: 0xFF };

    pub fn new(ch: u8, port: u8, n: u8) -> Adc {
        if port != NO_PORT {
            Pin::at(port, n).analog();
        }
        adc_init();
        Adc { ch }
    }
    /// Raw 12-bit value, 0..4095.
    pub fn read(self) -> i32 {
        if self.ch == 0xFF {
            fail(E_UNSET, 0);
        }
        adc_convert(self.ch)
    }
    pub fn read_ref(self, _internal: bool) -> i32 {
        self.read()
    }
    pub fn millivolts_ref(self, _internal: bool) -> i32 {
        self.millivolts()
    }
    pub fn millivolts(self) -> i32 {
        self.read() * unsafe { VDDA } / 4095
    }
}

/// Chip temperature in °C (internal sensor; F4 uses its factory calibration).
pub fn temperature() -> i32 {
    adc_init();
    if board::F4 {
        let ts = adc_convert(18);
        let vref = adc_convert(17);
        let c1 = unsafe { read_volatile(0x1FFF_7A2C as *const u16) } as i32; // at 30 °C, 3.3 V
        let c2 = unsafe { read_volatile(0x1FFF_7A2E as *const u16) } as i32; // at 110 °C
        let vcal = unsafe { read_volatile(0x1FFF_7A2A as *const u16) } as i32;
        let ts33 = if vref > 0 { ts * vcal / vref } else { ts };
        if c2 > c1 { 30 + (ts33 - c1) * 80 / (c2 - c1) } else { 0 }
    } else {
        let mv = adc_convert(16) * 3300 / 4095;
        (1430 - mv) * 10 / 43 + 25 // datasheet typical: 1.43 V at 25 °C, 4.3 mV/°C
    }
}

// ---- PWM (timers 1..4) ----------------------------------------------------

#[derive(Clone, Copy)]
pub struct Pwm {
    tim: u8,
    ch: u8,
}

/// Auto-reload of each timer (shared by its channels).
static mut TIM_ARR: [u32; 5] = [0; 5];

fn tim_base(t: u8) -> u32 {
    match t {
        1 => if board::F4 { 0x4001_0000 } else { 0x4001_2C00 },
        2 => 0x4000_0000,
        3 => 0x4000_0400,
        _ => 0x4000_0800,
    }
}

impl Pwm {
    pub const NONE: Pwm = Pwm { tim: 0, ch: 0 };

    /// Starts PWM on a pin (duty 0). Channels of one timer share its frequency.
    pub fn new(port: u8, n: u8, tim: u8, ch: u8, af: u8, freq: i32, line: u16) -> Pwm {
        let ticks = if freq > 0 { hclk() / freq as u32 } else { 0 };
        if ticks < 2 {
            fail(E_PWM_FREQ, line);
        }
        let psc = (ticks - 1) / 65536;
        if psc > 0xFFFF {
            fail(E_PWM_FREQ, line);
        }
        let arr = ticks / (psc + 1) - 1;
        let pin = Pin::at(port, n);
        gpio_clock_on(port);
        if board::F4 {
            pin.f4_af(af as u32, false, 0);
        } else {
            pin.f1_config(0b1011);
        }
        if tim == 1 {
            apb2_on(if board::F4 { 0 } else { 11 });
        } else {
            apb1_on(tim as u32 - 2);
        }
        let b = tim_base(tim);
        wr(b + 0x28, psc);
        wr(b + 0x2C, arr);
        unsafe { TIM_ARR[tim as usize] = arr };
        let c = ch as u32 - 1;
        let (ccmr, sh) = if c < 2 { (b + 0x18, c * 8) } else { (b + 0x1C, (c - 2) * 8) };
        modify(ccmr, 0xFF << sh, ((0b110 << 4) | (1 << 3)) << sh); // PWM mode 1, preload
        wr(b + 0x34 + 4 * c, 0);
        modify(b + 0x20, 0b11 << (c * 4), 1 << (c * 4)); // CCER: enable, active high
        if tim == 1 {
            modify(b + 0x44, 0, 1 << 15); // BDTR: main output enable
        }
        wr(b + 0x14, 1); // EGR: load PSC/ARR
        modify(b, 0, (1 << 7) | 1); // CR1: ARPE, CEN
        Pwm { tim, ch }
    }

    /// Duty in percent, 0..100.
    pub fn duty(self, pct: i32) {
        self.duty_fine(if pct < 0 { 0 } else if pct > 100 { 10000 } else { pct * 100 });
    }

    /// Duty in hundredths of a percent, 0..10000.
    pub fn duty_fine(self, v: i32) {
        if self.tim == 0 {
            fail(E_UNSET, 0);
        }
        let v = if v < 0 { 0 } else if v > 10000 { 10000 } else { v as u32 };
        let top = unsafe { TIM_ARR[self.tim as usize] } + 1;
        wr(tim_base(self.tim) + 0x34 + 4 * (self.ch as u32 - 1), (top as u64 * v as u64 / 10000) as u32);
    }
}

// ---- I2C (master, polled) -------------------------------------------------

#[derive(Clone, Copy)]
pub struct I2c {
    unit: u8,
}

fn i2c_base(u: u8) -> u32 {
    0x4000_5400 + 0x400 * (u as u32 - 1)
}

const I2C_CR1: u32 = 0x00;
const I2C_CR2: u32 = 0x04;
const I2C_DR: u32 = 0x10;
const I2C_SR1: u32 = 0x14;
const I2C_SR2: u32 = 0x18;
const I2C_CCR: u32 = 0x1C;
const I2C_TRISE: u32 = 0x20;
const START: u32 = 1 << 8;
const STOP: u32 = 1 << 9;
const ACK: u32 = 1 << 10;

impl I2c {
    pub const NONE: I2c = I2c { unit: 0 };

    pub fn new(unit: u8, sda: (u8, u8), sda_af: u8, scl: (u8, u8), scl_af: u8, freq: i32, line: u16) -> I2c {
        if !(10_000..=400_000).contains(&freq) {
            fail(E_I2C_FREQ, line);
        }
        let (d, c) = (Pin::at(sda.0, sda.1), Pin::at(scl.0, scl.1));
        gpio_clock_on(sda.0);
        gpio_clock_on(scl.0);
        if board::F4 {
            d.f4_af(sda_af as u32, true, 1);
            c.f4_af(scl_af as u32, true, 1);
        } else {
            if sda_af == 1 {
                modify(0x4001_0004, 0, 1 << 1); // AFIO_MAPR: I2C1 on PB8/PB9
            }
            d.f1_config(0b1111); // alternate function open drain, 50 MHz
            c.f1_config(0b1111);
        }
        apb1_on(20 + unit as u32);
        let b = i2c_base(unit);
        wr(b + I2C_CR1, 1 << 15); // software reset (clears a stuck BUSY)
        wr(b + I2C_CR1, 0);
        let p = pclk1();
        let mhz = p / 1_000_000;
        wr(b + I2C_CR2, mhz);
        let f = freq as u32;
        if f <= 100_000 {
            wr(b + I2C_CCR, (p / (2 * f)).max(4));
            wr(b + I2C_TRISE, mhz + 1);
        } else {
            wr(b + I2C_CCR, (1 << 15) | (p / (3 * f)).max(1));
            wr(b + I2C_TRISE, mhz * 300 / 1000 + 1);
        }
        wr(b + I2C_CR1, 1); // PE
        I2c { unit }
    }

    fn b(self) -> u32 {
        if self.unit == 0 {
            fail(E_UNSET, 0);
        }
        i2c_base(self.unit)
    }

    /// Waits for SR1 bits; false on NACK or after 10 ms.
    fn wait(self, bits: u32) -> bool {
        let b = self.b();
        let start = micros_u32();
        loop {
            let s = rd(b + I2C_SR1);
            if s & bits != 0 {
                return true;
            }
            if s & (1 << 10) != 0 {
                modify(b + I2C_SR1, 1 << 10, 0); // AF: not acknowledged
                return false;
            }
            if micros_u32().wrapping_sub(start) > 10_000 {
                return false;
            }
        }
    }

    fn stop(self) {
        let b = self.b();
        modify(b + I2C_CR1, 0, STOP);
        let start = micros_u32();
        while rd(b + I2C_SR2) & (1 << 1) != 0 && micros_u32().wrapping_sub(start) < 10_000 {}
    }

    /// START + address; true when the device acknowledged.
    fn address(self, addr: u8, read: bool) -> bool {
        let b = self.b();
        modify(b + I2C_CR1, 0, START);
        if !self.wait(1) {
            return false;
        }
        wr(b + I2C_DR, ((addr as u32) << 1) | read as u32);
        self.wait(1 << 1)
    }

    fn clear_addr(self) {
        let b = self.b();
        let _ = rd(b + I2C_SR1);
        let _ = rd(b + I2C_SR2);
    }

    /// Writes `data` to the device; true when every byte was acknowledged
    /// (with no data: whether a device answers at that address).
    pub fn write(self, addr: i32, data: Bytes, line: u16) -> bool {
        let ok = self.transfer(byte(addr, line), data, 0).is_some();
        ok
    }

    /// Writes `data` (if any), then reads `n` bytes with a repeated START.
    /// Empty bytes when the device did not answer.
    pub fn write_read(self, addr: i32, data: Bytes, n: i32, line: u16) -> Bytes {
        let a = byte(addr, line);
        let _ = Bytes::zeros(n, line);
        self.transfer(a, data, n as usize).unwrap_or(Bytes::EMPTY)
    }

    fn transfer(self, addr: u8, data: Bytes, n: usize) -> Option<Bytes> {
        let b = self.b();
        let r = (|| {
            if data.len() > 0 || n == 0 {
                if !self.address(addr, false) {
                    return None;
                }
                self.clear_addr();
                for &x in data.as_slice() {
                    if !self.wait(1 << 7) {
                        return None;
                    }
                    wr(b + I2C_DR, x as u32);
                }
                if data.len() > 0 && !self.wait(1 << 2) {
                    return None;
                }
            }
            let mut out = Bytes::EMPTY;
            if n > 0 {
                if !self.address(addr, true) {
                    return None;
                }
                out = Bytes::zeros(n as i32, 0);
                if n == 1 {
                    modify(b + I2C_CR1, ACK, 0);
                    self.clear_addr();
                    modify(b + I2C_CR1, 0, STOP);
                } else {
                    modify(b + I2C_CR1, 0, ACK);
                    self.clear_addr();
                }
                for (i, x) in out.as_mut_slice().iter_mut().enumerate() {
                    if !self.wait(1 << 6) {
                        return None;
                    }
                    *x = rd(b + I2C_DR) as u8;
                    if n > 1 && i + 2 == n {
                        modify(b + I2C_CR1, ACK, STOP); // NACK the last byte, then STOP
                    }
                }
                return Some(out);
            }
            Some(out)
        })();
        self.stop();
        r
    }
}

// ---- SPI (master, polled) -------------------------------------------------

#[derive(Clone, Copy)]
pub struct SpiHw {
    base: u32,
    unit: u8,
    pclk: u32,
}

impl SpiHw {
    pub const NONE: SpiHw = SpiHw { base: 0, unit: 0, pclk: 0 };

    pub fn new(unit: u8, af: u8, sck: (u8, u8), mosi: (u8, u8), miso: (u8, u8), _line: u16) -> SpiHw {
        let (k, o, i) = (Pin::at(sck.0, sck.1), Pin::at(mosi.0, mosi.1), Pin::at(miso.0, miso.1));
        for p in [sck.0, mosi.0, miso.0] {
            gpio_clock_on(p);
        }
        if board::F4 {
            k.f4_af(af as u32, false, 0);
            o.f4_af(af as u32, false, 0);
            i.f4_af(af as u32, false, 1);
        } else {
            k.f1_config(0b1011);
            o.f1_config(0b1011);
            i.f1_config(0b1000); // input with pull-up
            i.high();
        }
        let (base, pclk) = match unit {
            1 => {
                apb2_on(12);
                (0x4001_3000, hclk())
            }
            2 => {
                apb1_on(14);
                (0x4000_3800, pclk1())
            }
            _ => {
                apb1_on(15);
                (0x4000_3C00, pclk1())
            }
        };
        SpiHw { base, unit, pclk }
    }
    pub fn unit(&self) -> usize {
        self.unit as usize
    }
    /// The hardware sends LSB first by itself (LSBFIRST).
    pub const LSB_IN_HARDWARE: bool = true;
    /// Clock divider, mode and bit order; returns the clock the divider gives.
    pub fn configure(&self, freq: u32, mode: u8, lsb: bool) -> u32 {
        let f = freq.max(1);
        let mut br = 0;
        while br < 7 && self.pclk >> (br + 1) > f {
            br += 1;
        }
        // master, software NSS, clock divider, mode (CPOL/CPHA), bit order; SPE off while changing
        wr(self.base, (1 << 2) | (1 << 9) | (1 << 8) | (br << 3) | (mode as u32 & 3) | ((lsb as u32) << 7));
        modify(self.base, 0, 1 << 6);
        self.pclk >> (br + 1)
    }
    /// Clocks `buf` out and the answer back in, in place.
    pub fn xfer(&self, buf: &mut [u8]) {
        if self.base == 0 {
            fail(E_UNSET, 0);
        }
        for x in buf {
            while rd(self.base + 0x08) & (1 << 1) == 0 {} // TXE
            wr(self.base + 0x0C, *x as u32);
            while rd(self.base + 0x08) & 1 == 0 {} // RXNE
            *x = rd(self.base + 0x0C) as u8;
        }
        while rd(self.base + 0x08) & (1 << 7) != 0 {} // BSY
    }
}

// ---- reset, watchdog, sleep --------------------------------------------------------

const RCC_CSR: u32 = if board::F4 { F4_RCC + 0x74 } else { F1_RCC + 0x24 };
const PWR: u32 = 0x4000_7000;
const RTC: u32 = 0x4000_2800;
const IWDG: u32 = 0x4000_3000;
const LSI_HZ: u32 = if board::F4 { 32_000 } else { 40_000 };

/// Why the chip last started (the RCC's reset flags, cleared after reading).
pub fn reset_reason_bytes() -> &'static [u8] {
    let f = rd(RCC_CSR);
    wr(RCC_CSR, f | (1 << 24)); // RMVF
    if f & ((1 << 29) | (1 << 30)) != 0 {
        b"watchdog"
    } else if f & (1 << 28) != 0 {
        b"software"
    } else if f & (1 << 27) != 0 {
        b"power-on"
    } else if board::F4 && f & (1 << 25) != 0 {
        b"brown-out"
    } else if f & (1 << 26) != 0 {
        b"reset-pin"
    } else {
        b"unknown"
    }
}

/// A system reset (AIRCR.SYSRESETREQ).
pub fn reset_now() -> ! {
    flush();
    cortex_m::peripheral::SCB::sys_reset()
}

fn lsi_on() {
    modify(RCC_CSR, 0, 1); // LSION
    while rd(RCC_CSR) & (1 << 1) == 0 {} // LSIRDY
}

/// The independent watchdog (LSI): `ms` of timeout, returns what the divider gives. Cannot be stopped.
pub fn wdt_start(ms: u32) -> u32 {
    lsi_on();
    let mut pr = 0u32;
    let mut reload;
    loop {
        reload = ms as u64 * LSI_HZ as u64 / 1000 / (4u64 << pr);
        if reload <= 4095 || pr == 6 {
            break;
        }
        pr += 1;
    }
    let reload = (reload.max(1).min(4095)) as u32;
    wr(IWDG + 0x00, 0x5555); // KR: access PR and RLR
    wr(IWDG + 0x04, pr);
    wr(IWDG + 0x08, reload);
    while rd(IWDG + 0x0C) != 0 {} // SR: the update done
    wr(IWDG + 0x00, 0xCCCC); // start
    wr(IWDG + 0x00, 0xAAAA); // reload
    (reload as u64 * (4u64 << pr) * 1000 / LSI_HZ as u64) as u32
}
pub fn wdt_feed() {
    wr(IWDG + 0x00, 0xAAAA);
}

static mut WOKE: bool = false;

/// RTC wake-up interrupt (F4: RTC_WKUP, EXTI 22; F1: RTC alarm, EXTI 17).
fn rtc_wake_isr() {
    unsafe { WOKE = true };
    let e = exti_base();
    wr(e + 0x14, if board::F4 { 1 << 22 } else { 1 << 17 }); // PR
    if board::F4 {
        wr(RTC + 0x24, 0xCA);
        wr(RTC + 0x24, 0x53);
        modify(RTC + 0x08, 1 << 10, 0); // CR: WUTE off
        modify(RTC + 0x0C, 1 << 10, 0); // ISR: WUTF
        wr(RTC + 0x24, 0xFF);
    } else {
        modify(RTC + 0x04, 1 << 1, 0); // CRL: ALRF
    }
}

/// Stop mode for `ms` (the RTC on the LSI wakes the chip; `wake` low/high edges
/// through its EXTI line too). The clocks are set up again afterwards and
/// `millis` is moved on by the time slept. The LSI is ±10 %: not a calendar.
pub fn deep_sleep(ms: u32, wake: Pin) {
    flush();
    apb1_on(28); // PWR
    if !board::F4 {
        apb1_on(27); // BKP
    }
    modify(PWR, 0, 1 << 8); // DBP
    lsi_on();
    let bdcr = if board::F4 { F4_RCC + 0x70 } else { F1_RCC + 0x20 };
    if (rd(bdcr) >> 8) & 0b11 != 0b10 {
        modify(bdcr, 0, 1 << 16); // BDRST: another source was chosen before
        modify(bdcr, 1 << 16, 0);
        modify(bdcr, 0b11 << 8, 0b10 << 8); // RTCSEL = LSI
    }
    modify(bdcr, 0, 1 << 15); // RTCEN
    let e = exti_base();
    let line = if board::F4 { 22 } else { 17 };
    if board::F4 {
        wr(RTC + 0x24, 0xCA); // WPR: unlock
        wr(RTC + 0x24, 0x53);
        modify(RTC + 0x08, 1 << 10, 0); // WUTE off
        while rd(RTC + 0x0C) & (1 << 2) == 0 {} // WUTWF
        // RTC/16 = 2 kHz up to 32 s, else the 1 Hz ck_spre (the prescalers at their reset values: 32 kHz / 128 / 256)
        let (sel, ticks) = if ms <= 32_000 { (0b000, (ms as u64 * LSI_HZ as u64 / 16 / 1000).max(1)) } else { (0b100, (ms as u64 / 1000).max(1)) };
        wr(RTC + 0x14, (ticks - 1).min(0xFFFF) as u32); // WUTR
        modify(RTC + 0x08, 0b111, sel); // WUCKSEL
        modify(RTC + 0x0C, 1 << 10, 0); // WUTF
        modify(RTC + 0x08, 0, (1 << 14) | (1 << 10)); // WUTIE, WUTE
        wr(RTC + 0x24, 0xFF);
        nvic_enable(3);
    } else {
        while rd(RTC + 0x04) & (1 << 5) == 0 {} // RTOFF
        modify(RTC + 0x04, 1 << 3, 0); // RSF: wait for a sync
        while rd(RTC + 0x04) & (1 << 3) == 0 {}
        modify(RTC + 0x04, 0, 1 << 4); // CNF: configure
        wr(RTC + 0x08, 0);
        wr(RTC + 0x0C, LSI_HZ / 1000 - 1); // PRL: 1 ms per count
        wr(RTC + 0x18, 0);
        wr(RTC + 0x1C, 0); // CNT = 0
        wr(RTC + 0x20, ms >> 16);
        wr(RTC + 0x24, ms & 0xFFFF); // ALR = ms
        wr(RTC + 0x00, 1 << 1); // CRH: ALRIE
        modify(RTC + 0x04, (1 << 4) | (1 << 1), 0); // leave CNF, clear ALRF
        while rd(RTC + 0x04) & (1 << 5) == 0 {} // RTOFF
        nvic_enable(41);
    }
    modify(e + 0x08, 0, 1 << line); // RTSR
    wr(e + 0x14, 1 << line);
    modify(e, 0, 1 << line); // IMR
    // the wake pin: both edges on its EXTI line, kept afterwards only if a handler had it
    let mut wake_n = 16;
    if wake.port != NO_PORT {
        wake_n = wake.n as usize;
        if unsafe { EXTI_SLOT[wake_n] } == 0xFF {
            on_edge(wake, 3, 0xFF, false);
        }
    }
    unsafe { WOKE = false };
    modify(PWR, 1 << 1, (1 << 0) | (1 << 2)); // CR: stop (PDDS = 0), LPDS, CWUF
    modify(0xE000_ED10, 0, 1 << 2); // SCR: SLEEPDEEP
    let t0 = ticks();
    let mut left_early = false;
    loop {
        cortex_m::asm::wfi();
        if unsafe { read_volatile(&raw const WOKE) } {
            break;
        }
        if wake_n < 16 && rd(e + 0x14) & (1 << wake_n) == 0 && unsafe { EXTI_SLOT[wake_n] } == 0xFF {
            // the pin's interrupt ran (exti_isr cleared it): wake
            left_early = true;
            break;
        }
    }
    modify(0xE000_ED10, 1 << 2, 0);
    clocks_init(); // stop mode leaves the HSI selected
    if wake_n < 16 && unsafe { EXTI_SLOT[wake_n] } == 0xFF {
        modify(e, 1 << wake_n, 0); // IMR off again
    }
    if board::F4 {
        wr(RTC + 0x24, 0xCA);
        wr(RTC + 0x24, 0x53);
        modify(RTC + 0x08, (1 << 14) | (1 << 10), 0);
        wr(RTC + 0x24, 0xFF);
    } else {
        wr(RTC + 0x00, 0);
    }
    modify(e, 1 << line, 0);
    // the time slept: all of `ms`, or (woken by the pin) what the RTC counted
    let slept = if left_early && !board::F4 { rd(RTC + 0x1C) & 0xFFFF } else { ms };
    let _ = t0;
    unsafe { write_volatile(&raw mut TICKS, read_volatile(&raw const TICKS).wrapping_add(slept)) };
}

// ---- start-up -------------------------------------------------------------

/// Clock, time base and console, before the program starts.
pub fn init() {
    clocks_init();
    systick_init();
    serial_init();
}

/// Masks interrupts and sends what is queued (runtime errors).
fn irq_off() {
    cortex_m::interrupt::disable();
    tx_sync();
    while let Some(b) = tx_pop() {
        putc_direct(b);
    }
}

/// Console work at delay / poll points (none: the console is interrupt driven).
fn console_poll() {}

/// One core.
pub fn core_id_hw() -> u32 {
    0
}

/// Fogu line of generated line `i` (0-based).
fn line_entry(i: usize) -> u16 {
    crate::LINE_MAP[i]
}
