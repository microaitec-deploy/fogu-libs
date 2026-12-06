//! Fogu MCU runtime for the RP2040 (Raspberry Pi Pico): what the compiled
//! Fogu program calls on the chip.
//!
//! Plain volatile register access (no HAL), like the STM32 runtime: clocks
//! (XOSC 12 MHz → PLL_SYS 125 MHz or `--clock`, PLL_USB 48 MHz for USB and the ADC), GPIO
//! through the SIO block with edge interrupts, the 1 MHz TIMER for
//! `millis`/`micros`, ADC, PWM slices, I2C (DW_apb_i2c) and SPI (PL022). The
//! console is in the part that follows: UART0 (`rp2040_uart.rs`) or USB CDC
//! (`rp2040_usb.rs`). Core 1 stays asleep in the boot ROM. Every interrupt goes
//! to cortex-m-rt's `DefaultHandler`, which dispatches on the IRQ number.

use crate::board;
use core::ptr::{read_volatile, write_volatile};

/// Second-stage bootloader: the first 256 bytes of flash. The boot ROM copies
/// it to RAM and runs it; it sets up XIP for the flash chip (`--boot2`, the
/// Pico's W25Q080 by default) and jumps to the vector table at 0x10000100.
#[link_section = ".boot2"]
#[used]
pub static BOOT2: [u8; 256] = board::BOOT2;

#[inline(always)]
fn rd(a: u32) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}
#[inline(always)]
fn wr(a: u32, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}

/// Reads a byte of a constant string.
#[inline(always)]
fn pbyte(p: *const u8) -> u8 {
    unsafe { *p }
}

/// Interrupts off on this core and, with a second core running, the SIO
/// spinlock 31, so the runtime's shared state is safe from both cores.
pub fn critical<R>(f: impl FnOnce() -> R) -> R {
    cortex_m::interrupt::free(|_| {
        if crate::MULTICORE {
            while rd(SIO + 0x17C) == 0 {} // SPINLOCK31: a read claims it
            let r = f();
            wr(SIO + 0x17C, 0);
            r
        } else {
            f()
        }
    })
}

/// The core this code runs on (SIO CPUID).
pub fn core_id_hw() -> u32 {
    rd(SIO)
}

/// No periodic interrupt wakes the core: spin.
fn idle() {
    core::hint::spin_loop();
}

// Atomic register aliases of the APB/AHB peripherals.
const SET: u32 = 0x2000;
const CLR: u32 = 0x3000;

fn nvic_enable(irq: u32) {
    wr(0xE000_E100, 1 << irq);
}

// ---- resets and clocks ----------------------------------------------------

const RESETS: u32 = 0x4000_C000;
const RESET_ADC: u32 = 1 << 0;
const RESET_IO_BANK0: u32 = 1 << 5;
const RESET_PADS_BANK0: u32 = 1 << 8;
const RESET_PLL_SYS: u32 = 1 << 12;
const RESET_PLL_USB: u32 = 1 << 13;
const RESET_PWM: u32 = 1 << 14;
const RESET_TIMER: u32 = 1 << 21;

fn unreset(bits: u32) {
    wr(RESETS + CLR, bits);
    while rd(RESETS + 0x08) & bits != bits {} // RESET_DONE
}

const XOSC: u32 = 0x4002_4000;
const CLOCKS: u32 = 0x4000_8000;
const WATCHDOG: u32 = 0x4005_8000;
const PLL_SYS: u32 = 0x4002_8000;
const PLL_USB: u32 = 0x4002_C000;
const XOSC_HZ: u32 = 12_000_000;

/// Starts a PLL from the 12 MHz crystal: VCO = 12 MHz × fbdiv, out = VCO / pd1 / pd2.
fn pll_start(pll: u32, reset: u32, fbdiv: u32, pd1: u32, pd2: u32) {
    wr(RESETS + SET, reset);
    unreset(reset);
    wr(pll, 1); // CS: REFDIV = 1
    wr(pll + 0x08, fbdiv); // FBDIV_INT
    wr(pll + 0x04 + CLR, (1 << 0) | (1 << 5)); // PWR: power up the PLL and the VCO
    while rd(pll) & (1 << 31) == 0 {} // LOCK
    wr(pll + 0x0C, (pd1 << 16) | (pd2 << 12)); // PRIM: post dividers
    wr(pll + 0x04 + CLR, 1 << 3); // power up the post dividers
}

fn clocks_init() {
    // crystal oscillator: 1–15 MHz range, about 1 ms start-up, enable
    wr(XOSC, 0xAA0);
    wr(XOSC + 0x0C, (XOSC_HZ / 1000 + 128) / 256);
    wr(XOSC + SET, 0xFAB << 12);
    while rd(XOSC + 0x04) & (1 << 31) == 0 {} // STATUS.STABLE
    // clk_ref ← XOSC
    wr(CLOCKS + 0x30, (rd(CLOCKS + 0x30) & !0b11) | 2);
    while rd(CLOCKS + 0x38) & (1 << 2) == 0 {}
    // clk_sys ← clk_ref while the PLLs start (glitchless mux)
    wr(CLOCKS + 0x3C, rd(CLOCKS + 0x3C) & !1);
    while rd(CLOCKS + 0x44) & 1 == 0 {}
    // PLL_SYS (default 12 × 125 = 1500 MHz / 6 / 2 = 125 MHz; the tool computes
    // board::PLL_SYS for --clock); PLL_USB: 12 × 100 = 1200 MHz / 5 / 5 = 48 MHz
    let (fbdiv, pd1, pd2) = board::PLL_SYS;
    if fbdiv != 0 {
        pll_start(PLL_SYS, RESET_PLL_SYS, fbdiv, pd1, pd2);
    }
    pll_start(PLL_USB, RESET_PLL_USB, 100, 5, 5);
    if fbdiv != 0 {
        // clk_sys ← aux (pll_sys)
        wr(CLOCKS + 0x40, 1 << 8); // DIV = 1
        wr(CLOCKS + 0x3C, rd(CLOCKS + 0x3C) & !(0b111 << 5)); // AUXSRC = pll_sys
        wr(CLOCKS + 0x3C, rd(CLOCKS + 0x3C) | 1);
        while rd(CLOCKS + 0x44) & (1 << 1) == 0 {}
    } // else (--clock 12): clk_sys stays on clk_ref, the 12 MHz crystal
    // clk_peri ← clk_sys; clk_usb and clk_adc ← pll_usb (48 MHz)
    wr(CLOCKS + 0x48, 1 << 11);
    wr(CLOCKS + 0x58, 1 << 8);
    wr(CLOCKS + 0x54, 1 << 11);
    wr(CLOCKS + 0x64, 1 << 8);
    wr(CLOCKS + 0x60, 1 << 11);
    // the watchdog tick (1 µs from the 12 MHz clk_ref) drives the TIMER
    wr(WATCHDOG + 0x2C, (XOSC_HZ / 1_000_000) | (1 << 9));
}

// ---- GPIO -----------------------------------------------------------------

const IO_BANK0: u32 = 0x4001_4000;
const PADS_BANK0: u32 = 0x4001_C000;
const SIO: u32 = 0xD000_0000;
const FUNC_SIO: u32 = 5;
// pad: input enable, 4 mA drive, Schmitt trigger (+ PUE bit 3 / PDE bit 2)
const PAD_BASE: u32 = (1 << 6) | (1 << 4) | (1 << 1);

/// A pin: GPIO number 0..29 (`port` is always 0 on the RP2040).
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

    fn mask(self) -> u32 {
        if self.port == NO_PORT {
            fail(E_PIN_UNSET, 0);
        }
        1 << self.n
    }

    fn setup(self, pad: u32, func: u32) {
        wr(PADS_BANK0 + 4 + 4 * self.n as u32, pad);
        wr(IO_BANK0 + 4 + 8 * self.n as u32, func); // GPIOn_CTRL.FUNCSEL
    }

    /// Push-pull output, starting low.
    pub fn output(self) -> Pin {
        let m = self.mask();
        wr(SIO + 0x18, m); // GPIO_OUT_CLR
        wr(SIO + 0x24, m); // GPIO_OE_SET
        self.setup(PAD_BASE, FUNC_SIO);
        self
    }

    /// Input; `pull`: 0 = none, 1 = pull-up, 2 = pull-down.
    pub fn input(self, pull: u32) -> Pin {
        let m = self.mask();
        wr(SIO + 0x28, m); // GPIO_OE_CLR
        let p = match pull {
            1 => 1 << 3,
            2 => 1 << 2,
            _ => 0,
        };
        self.setup(PAD_BASE | p, FUNC_SIO);
        self
    }

    pub fn high(self) {
        wr(SIO + 0x14, self.mask());
    }
    pub fn low(self) {
        wr(SIO + 0x18, self.mask());
    }
    pub fn write(self, v: bool) {
        if v { self.high() } else { self.low() }
    }
    pub fn toggle(self) {
        wr(SIO + 0x1C, self.mask()); // GPIO_OUT_XOR
    }
    pub fn read(self) -> bool {
        rd(SIO + 0x04) & self.mask() != 0
    }
}

// ---- GPIO edge interrupts (IO_IRQ_BANK0 = IRQ 13) ---------------------------

static mut GPIO_SLOT: [u8; 30] = [0xFF; 30];
/// The INTE bits each pin's handler asked for (for `pin.on()`).
static mut GPIO_INTE: [u8; 30] = [0; 30];

fn slot_of_pin(pin: Pin) -> u8 {
    unsafe { (*(&raw const GPIO_SLOT)).get(pin.n as usize).copied().unwrap_or(0xFF) }
}
pub fn pin_irq_enable(pin: Pin, on: bool) {
    let n = pin.n as u32;
    let (reg, sh) = (n / 8 * 4, (n % 8) * 4);
    let inte = IO_BANK0 + 0x100 + reg;
    let bits = if on { unsafe { GPIO_INTE[n as usize] as u32 } } else { 0 };
    critical(|| {
        wr(IO_BANK0 + 0xF0 + reg, 0b1100 << sh);
        wr(inte, (rd(inte) & !(0xF << sh)) | (bits << sh));
    });
}
pub fn pin_irq_detach(pin: Pin) {
    pin_irq_enable(pin, false);
    unsafe { GPIO_SLOT[pin.n as usize] = 0xFF };
}
/// NVIC priority of the GPIO interrupt (one for every pin): 0 (highest) .. 3.
pub fn pin_irq_priority(_pin: Pin, prio: u8) {
    unsafe { core::ptr::write_volatile((0xE000_E400u32 + 13) as *mut u8, prio.min(3) << 6) };
}
pub fn irq_set(on: bool) {
    if on {
        unsafe { cortex_m::interrupt::enable() };
    } else {
        cortex_m::interrupt::disable();
    }
}

/// Calls handler `slot` (from `poll`) after an edge on `pin`: 1 rising, 2 falling, 3 both.
pub fn on_edge(pin: Pin, edge: u8, slot: u8, debounce: bool) {
    let hw = edge_register(slot, edge, debounce) as u32;
    let _ = pin.mask();
    let n = pin.n as u32;
    // input enable on the pad (its reset value, but a pin used only through
    // onEdge may never have been configured), keeping its pulls
    wr(PADS_BANK0 + SET + 4 + 4 * n, 1 << 6);
    let (reg, sh) = (n / 8 * 4, (n % 8) * 4);
    critical(|| {
        unsafe { GPIO_SLOT[n as usize] = slot };
        wr(IO_BANK0 + 0xF0 + reg, 0b1100 << sh); // clear stale edges
        let mut bits = 0;
        if hw == 4 {
            bits = 1 << 0; // LEVEL_LOW
        } else if hw == 5 {
            bits = 1 << 1; // LEVEL_HIGH
        }
        if hw & 1 != 0 && hw < 4 {
            bits |= 1 << 3; // EDGE_HIGH
        }
        if hw & 2 != 0 && hw < 4 {
            bits |= 1 << 2; // EDGE_LOW
        }
        unsafe { GPIO_INTE[n as usize] = bits as u8 };
        let inte = IO_BANK0 + 0x100 + reg;
        wr(inte, (rd(inte) & !(0xF << sh)) | (bits << sh));
    });
    nvic_enable(13);
}

fn gpio_isr() {
    for r in 0..4u32 {
        let ints = rd(IO_BANK0 + 0x120 + 4 * r);
        if ints == 0 {
            continue;
        }
        wr(IO_BANK0 + 0xF0 + 4 * r, ints); // acknowledge the edges
        for k in 0..8u32 {
            let f = (ints >> (k * 4)) & 0xF;
            if f & 0b0011 != 0 {
                // a level interrupt would fire again at once: masked until pin.on()
                let inte = IO_BANK0 + 0x100 + 4 * r;
                wr(inte, rd(inte) & !(0xF << (k * 4)));
            }
            if f != 0 {
                let n = (r * 8 + k) as usize;
                let slot = if n < 30 { unsafe { GPIO_SLOT[n] } } else { 0xFF };
                if slot != 0xFF {
                    edge_event(slot, Pin::at(0, n as u8).read());
                }
            }
        }
    }
}

/// The TIMER's ALARM0 is the hardware alarm of `mcu.timer` (1 µs, 32 bits).
fn hw_alarm_set(at: u32) {
    wr(TIMER + 0x40 + SET, 1); // INTE.ALARM_0
    wr(TIMER + 0x10, at); // ALARM0 (writing arms it)
    nvic_enable(0);
}
fn hw_alarm_stop() {
    wr(TIMER + 0x20, 1); // ARMED: disarm ALARM0
}
fn timer_isr() {
    wr(TIMER + 0x34, 1); // INTR: acknowledge
    timers_isr();
}

#[cortex_m_rt::exception]
unsafe fn DefaultHandler(irqn: i16) {
    match irqn {
        0 => timer_isr(),
        1 => wake_isr(),
        13 => gpio_isr(),
        n => {
            console_isr(n);
            uart_isr_hook(n);
        }
    }
}

// ---- time -----------------------------------------------------------------

const TIMER: u32 = 0x4005_4000;

/// Microseconds since start (the low word of the 64-bit TIMER).
fn micros_u32() -> u32 {
    rd(TIMER + 0x28) // TIMERAWL
}

/// Microseconds since start, 64 bits (read without the latch).
fn micros64() -> u64 {
    loop {
        let hi = rd(TIMER + 0x24); // TIMERAWH
        let lo = rd(TIMER + 0x28); // TIMERAWL
        if rd(TIMER + 0x24) == hi {
            return ((hi as u64) << 32) | lo as u64;
        }
    }
}

/// Milliseconds since start (wraps after about 24 days).
pub fn millis() -> i32 {
    (micros64() / 1000) as u32 as i32
}

// ---- ADC ------------------------------------------------------------------

const ADC: u32 = 0x4004_C000;
static mut ADC_ON: bool = false;

fn adc_init() {
    if unsafe { ADC_ON } {
        return;
    }
    unreset(RESET_ADC);
    wr(ADC, 1 | (1 << 1)); // CS: EN, temperature sensor on
    while rd(ADC) & (1 << 8) == 0 {} // READY
    unsafe { ADC_ON = true };
}

fn adc_convert(ch: u8) -> i32 {
    wr(ADC, 1 | (1 << 1) | ((ch as u32) << 12) | (1 << 2)); // AINSEL, START_ONCE
    while rd(ADC) & (1 << 8) == 0 {}
    (rd(ADC + 0x04) & 0xFFF) as i32
}

#[derive(Clone, Copy)]
pub struct Adc {
    ch: u8,
}

/// Bits of a raw reading.
pub const ADC_BITS: u32 = 12;

impl Adc {
    pub const NONE: Adc = Adc { ch: 0xFF };

    pub fn new(ch: u8, port: u8, n: u8) -> Adc {
        if port != NO_PORT {
            wr(PADS_BANK0 + 4 + 4 * n as u32, 1 << 7); // output disable, no input, no pulls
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
    /// Assumes the Pico's 3.3 V reference.
    pub fn read_ref(self, _internal: bool) -> i32 {
        self.read()
    }
    pub fn millivolts_ref(self, _internal: bool) -> i32 {
        self.millivolts()
    }
    pub fn millivolts(self) -> i32 {
        self.read() * 3300 / 4095
    }
}

/// Chip temperature in °C (the RP2040 datasheet formula: 0.706 V at 27 °C, −1.721 mV/°C).
pub fn temperature() -> i32 {
    adc_init();
    let mv = adc_convert(4) * 3300 / 4095;
    27 - (mv - 706) * 1000 / 1721
}

// ---- PWM ------------------------------------------------------------------

const PWM: u32 = 0x4005_0000;
static mut PWM_ON: bool = false;
static mut SLICE_TOP: [u32; 8] = [0; 8];

#[derive(Clone, Copy)]
pub struct Pwm {
    slice: u8,
    ch: u8,
}

impl Pwm {
    pub const NONE: Pwm = Pwm { slice: 0xFF, ch: 0 };

    /// Starts PWM on a pin (duty 0). The A and B pins of a slice share its frequency.
    pub fn new(_port: u8, n: u8, slice: u8, ch: u8, _af: u8, freq: i32, line: u16) -> Pwm {
        if freq <= 0 || freq as u32 > board::CLOCK_HZ / 2 {
            fail(E_PWM_FREQ, line);
        }
        unsafe {
            if !PWM_ON {
                unreset(RESET_PWM);
                PWM_ON = true;
            }
        }
        // clock divider in 1/16 steps (1.0 .. 255.9375) so that TOP fits 16 bits
        let ticks16 = board::CLOCK_HZ as u64 * 16 / freq as u64;
        let mut div16 = ticks16.div_ceil(65536).max(16);
        if div16 > 4095 {
            fail(E_PWM_FREQ, line);
        }
        let top = (ticks16 / div16) as u32 - 1;
        div16 = div16.min(4095);
        let s = PWM + 0x14 * slice as u32;
        wr(s + 0x04, div16 as u32);
        wr(s + 0x10, top);
        unsafe { SLICE_TOP[slice as usize] = top };
        let cc = rd(s + 0x0C) & if ch == 0 { 0xFFFF_0000 } else { 0xFFFF };
        wr(s + 0x0C, cc);
        wr(s, 1); // CSR: EN
        Pin::at(0, n).setup(PAD_BASE, 4); // FUNCSEL = PWM
        Pwm { slice, ch }
    }

    pub fn duty(self, pct: i32) {
        self.duty_fine(if pct < 0 { 0 } else if pct > 100 { 10000 } else { pct * 100 });
    }

    /// Duty in hundredths of a percent, 0..10000.
    pub fn duty_fine(self, v: i32) {
        if self.slice == 0xFF {
            fail(E_UNSET, 0);
        }
        let v = if v < 0 { 0 } else if v > 10000 { 10000 } else { v as u32 };
        let top = unsafe { SLICE_TOP[self.slice as usize] } + 1;
        let level = top * v / 10000;
        let s = PWM + 0x14 * self.slice as u32;
        let cc = rd(s + 0x0C);
        wr(s + 0x0C, if self.ch == 0 { (cc & 0xFFFF_0000) | level } else { (cc & 0xFFFF) | (level << 16) });
    }
}

// ---- I2C (DW_apb_i2c master, polled) ----------------------------------------

#[derive(Clone, Copy)]
pub struct I2c {
    base: u32,
}

const IC_CON: u32 = 0x00;
const IC_TAR: u32 = 0x04;
const IC_DATA_CMD: u32 = 0x10;
const IC_RAW_INTR_STAT: u32 = 0x34;
const IC_CLR_TX_ABRT: u32 = 0x54;
const IC_CLR_STOP_DET: u32 = 0x60;
const IC_ENABLE: u32 = 0x6C;
const IC_TXFLR: u32 = 0x74;
const IC_RXFLR: u32 = 0x78;
const IC_TX_ABRT_SOURCE: u32 = 0x80;

impl I2c {
    pub const NONE: I2c = I2c { base: 0 };

    pub fn new(unit: u8, sda: (u8, u8), _sda_af: u8, scl: (u8, u8), _scl_af: u8, freq: i32, line: u16) -> I2c {
        if !(10_000..=400_000).contains(&freq) {
            fail(E_I2C_FREQ, line);
        }
        let reset = 1 << (3 + unit as u32);
        wr(RESETS + SET, reset);
        unreset(reset);
        let b = 0x4004_4000 + 0x4000 * unit as u32;
        wr(b + IC_ENABLE, 0);
        // fast mode, master, slave off, restarts, TX_EMPTY when the FIFO is empty
        wr(b + IC_CON, (2 << 1) | 1 | (1 << 6) | (1 << 5) | (1 << 8));
        wr(b + 0x3C, 0); // TX_TL
        wr(b + 0x38, 0); // RX_TL
        let clk = board::CLOCK_HZ;
        let period = (clk + freq as u32 / 2) / freq as u32;
        let lcnt = period * 3 / 5;
        let hcnt = period - lcnt;
        wr(b + 0x1C, hcnt); // FS_SCL_HCNT
        wr(b + 0x20, lcnt); // FS_SCL_LCNT
        wr(b + 0xA0, if lcnt < 16 { 1 } else { lcnt / 16 }); // FS_SPKLEN
        let hold = clk * 3 / 10_000_000 + 1; // 300 ns
        wr(b + 0x7C, (rd(b + 0x7C) & !0xFFFF) | hold); // SDA_HOLD
        wr(b + IC_ENABLE, 1);
        // pull-ups on, function I2C (3)
        Pin::at(0, sda.1).setup(PAD_BASE | (1 << 3), 3);
        Pin::at(0, scl.1).setup(PAD_BASE | (1 << 3), 3);
        I2c { base: b }
    }

    fn b(self) -> u32 {
        if self.base == 0 {
            fail(E_UNSET, 0);
        }
        self.base
    }

    fn set_target(self, addr: u8) {
        let b = self.b();
        wr(b + IC_ENABLE, 0);
        wr(b + IC_TAR, addr as u32);
        wr(b + IC_ENABLE, 1);
    }

    /// After an abort or the last byte: waits for the STOP condition.
    fn finish(self, aborted: bool) -> bool {
        let b = self.b();
        let start = micros_u32();
        while rd(b + IC_RAW_INTR_STAT) & (1 << 9) == 0 && micros_u32().wrapping_sub(start) < 10_000 {}
        let _ = rd(b + IC_CLR_STOP_DET);
        if aborted {
            let _ = rd(b + IC_CLR_TX_ABRT);
        }
        !aborted
    }

    fn aborted(self) -> bool {
        rd(self.b() + IC_TX_ABRT_SOURCE) != 0
    }

    /// Sends `data`; `stop`: end with STOP (else the next transfer restarts).
    fn send(self, data: &[u8], stop: bool) -> bool {
        let b = self.b();
        for (i, &x) in data.iter().enumerate() {
            let last = i + 1 == data.len();
            wr(b + IC_DATA_CMD, ((last && stop) as u32) << 9 | x as u32);
            let start = micros_u32();
            // TX_EMPTY
            while rd(b + IC_RAW_INTR_STAT) & (1 << 4) == 0 {
                if micros_u32().wrapping_sub(start) > 10_000 {
                    return self.finish(true);
                }
            }
            if self.aborted() {
                return self.finish(true);
            }
        }
        if stop {
            return self.finish(false);
        }
        true
    }

    fn receive(self, out: &mut [u8], restart: bool) -> bool {
        let b = self.b();
        let n = out.len();
        for i in 0..n {
            let first = i == 0;
            let last = i + 1 == n;
            while rd(b + IC_TXFLR) >= 16 {}
            wr(b + IC_DATA_CMD, ((first && restart) as u32) << 10 | (last as u32) << 9 | (1 << 8));
            let start = micros_u32();
            loop {
                if self.aborted() || micros_u32().wrapping_sub(start) > 10_000 {
                    return self.finish(true);
                }
                if rd(b + IC_RXFLR) != 0 {
                    break;
                }
            }
            out[i] = rd(b + IC_DATA_CMD) as u8;
        }
        self.finish(false)
    }

    /// Writes `data`; true when the device acknowledged everything. With no
    /// data, reads one byte instead (this controller cannot send an address alone).
    pub fn write(self, addr: i32, data: Bytes, line: u16) -> bool {
        self.set_target(byte(addr, line));
        if data.len() == 0 {
            let mut one = [0u8; 1];
            return self.receive(&mut one, false);
        }
        self.send(data.as_slice(), true)
    }

    /// Writes `data` (if any), then reads `n` bytes after a repeated START.
    pub fn write_read(self, addr: i32, data: Bytes, n: i32, line: u16) -> Bytes {
        self.set_target(byte(addr, line));
        let mut out = Bytes::zeros(n, line);
        if data.len() > 0 && !self.send(data.as_slice(), n == 0) {
            return Bytes::EMPTY;
        }
        if n > 0 && !self.receive(out.as_mut_slice(), data.len() > 0) {
            return Bytes::EMPTY;
        }
        out
    }
}

// ---- SPI (PL022 master, polled) ---------------------------------------------

#[derive(Clone, Copy)]
pub struct SpiHw {
    base: u32,
    unit: u8,
}

impl SpiHw {
    pub const NONE: SpiHw = SpiHw { base: 0, unit: 0 };

    pub fn new(unit: u8, _af: u8, sck: (u8, u8), mosi: (u8, u8), miso: (u8, u8), _line: u16) -> SpiHw {
        let reset = 1 << (16 + unit as u32);
        wr(RESETS + SET, reset);
        unreset(reset);
        for p in [sck.1, mosi.1, miso.1] {
            Pin::at(0, p).setup(PAD_BASE, 1); // FUNCSEL = SPI
        }
        SpiHw { base: 0x4003_C000 + 0x4000 * unit as u32, unit }
    }
    pub fn unit(&self) -> usize {
        self.unit as usize
    }
    /// The PL022 only sends MSB first: the runtime reverses the bits for `bitOrder: "lsb"`.
    pub const LSB_IN_HARDWARE: bool = false;
    /// Clock divider and mode; returns the clock the divider gives.
    pub fn configure(&self, freq: u32, mode: u8, _lsb: bool) -> u32 {
        let b = self.base;
        let clk = board::CLOCK_HZ as u64;
        let f = freq.max(1) as u64;
        // the Pico SDK's divider search: even prescale 2..254, then 1..256
        let mut prescale = 2u64;
        while prescale < 254 && clk >= (prescale + 2) * 256 * f {
            prescale += 2;
        }
        let mut postdiv = 256u64;
        while postdiv > 1 && clk / (prescale * (postdiv - 1)) <= f {
            postdiv -= 1;
        }
        wr(b + 0x04, 0); // SSE off while changing
        wr(b + 0x10, prescale as u32); // CPSR
        let (cpol, cpha) = ((mode as u32 >> 1) & 1, mode as u32 & 1);
        wr(b, 7 | (cpol << 6) | (cpha << 7) | (((postdiv - 1) as u32) << 8)); // CR0: 8 bits, Motorola
        wr(b + 0x04, 1 << 1); // CR1: SSE, master
        (clk / (prescale * postdiv)) as u32
    }
    /// Clocks `buf` out and the answer back in, in place.
    pub fn xfer(&self, buf: &mut [u8]) {
        if self.base == 0 {
            fail(E_UNSET, 0);
        }
        let b = self.base;
        for x in buf {
            while rd(b + 0x0C) & (1 << 1) == 0 {} // TNF
            wr(b + 0x08, *x as u32);
            while rd(b + 0x0C) & (1 << 2) == 0 {} // RNE
            *x = rd(b + 0x08) as u8;
        }
        while rd(b + 0x0C) & (1 << 4) != 0 {} // BSY
    }
}

// ---- reset, watchdog, sleep --------------------------------------------------------

const PSM: u32 = 0x4001_0000;
const VREG_AND_CHIP_RESET: u32 = 0x4006_4000;

/// Why the chip last started: the watchdog's reason, then CHIP_RESET.
pub fn reset_reason_bytes() -> &'static [u8] {
    let wd = rd(WATCHDOG + 0x08); // REASON
    let cr = rd(VREG_AND_CHIP_RESET + 0x08); // CHIP_RESET
    if wd & 1 != 0 {
        b"watchdog"
    } else if wd & 2 != 0 || cr & (1 << 20) != 0 {
        b"software" // FORCE, or a PSM restart (SYSRESETREQ)
    } else if cr & (1 << 16) != 0 {
        b"reset-pin"
    } else if cr & (1 << 8) != 0 {
        b"power-on"
    } else {
        b"unknown"
    }
}

/// A system reset (AIRCR.SYSRESETREQ).
pub fn reset_now() -> ! {
    flush();
    cortex_m::peripheral::SCB::sys_reset()
}

/// The watchdog: `ms` up to 8388 (the counter is 24 bits of 0.5 µs); returns the timeout set.
pub fn wdt_start(ms: u32) -> u32 {
    let ms = ms.clamp(1, 8_388);
    wr(PSM + 0x08, 0x1FFFC); // WDSEL: everything but the oscillators
    let load = ms * 2000; // the counter decrements twice per µs tick
    unsafe { write_volatile(&raw mut WDT_LOAD, load) };
    wr(WATCHDOG + 0x04, load); // LOAD
    wr(WATCHDOG + SET, (1 << 30) | (0b111 << 24)); // CTRL: ENABLE, pause while debugging
    ms
}
pub fn wdt_feed() {
    wr(WATCHDOG + 0x04, unsafe { read_volatile(&raw const WDT_LOAD) });
}
static mut WDT_LOAD: u32 = 0;

static mut WOKE: bool = false;
fn wake_isr() {
    wr(TIMER + 0x34, 1 << 1); // INTR: ALARM_1
    unsafe { WOKE = true };
}

/// Sleep for `ms`: the system PLL off and the core on the 12 MHz crystal while
/// it waits (WFI) for the TIMER's ALARM1 — or an edge on `wake`. The USB PLL
/// stays on when the console is the USB port. About 1/10 of the running
/// current; not the RP2040's dormant mode (that needs an external wake-up).
/// `millis` keeps counting (the TIMER runs from the crystal).
pub fn deep_sleep(ms: u32, wake: Pin) {
    flush();
    let until = micros_u32().wrapping_add(ms.saturating_mul(1000).max(1));
    let mut wake_n = 30;
    if wake.port != NO_PORT {
        wake_n = wake.n as usize;
        if unsafe { GPIO_SLOT[wake_n] } == 0xFF {
            on_edge(wake, 3, 0xFF, false); // both edges, no handler: the interrupt just wakes
        }
    }
    // clk_sys ← clk_ref (the crystal), clk_peri with it; PLL_SYS off
    wr(CLOCKS + 0x3C, rd(CLOCKS + 0x3C) & !1);
    while rd(CLOCKS + 0x44) & 1 == 0 {}
    wr(PLL_SYS + 0x04 + SET, (1 << 0) | (1 << 3) | (1 << 5)); // PWR: PD, POSTDIVPD, VCOPD
    unsafe { WOKE = false };
    wr(TIMER + 0x40 + SET, 1 << 1); // INTE.ALARM_1
    wr(TIMER + 0x14, until); // ALARM1
    nvic_enable(1);
    let mut early = false;
    loop {
        cortex_m::asm::wfi();
        if unsafe { read_volatile(&raw const WOKE) } {
            break;
        }
        if wake_n < 30 && rd(IO_BANK0 + 0x120 + 4 * (wake_n as u32 / 8)) == 0 && unsafe { GPIO_SLOT[wake_n] } == 0xFF && (micros_u32().wrapping_sub(until) as i32) < 0 {
            // an interrupt ran and it was not the alarm: the pin
            early = true;
            break;
        }
    }
    if early {
        wr(TIMER + 0x20, 1 << 1); // ARMED: disarm ALARM1
    }
    // PLL_SYS back on, clk_sys ← pll_sys
    let (fbdiv, pd1, pd2) = board::PLL_SYS;
    if fbdiv != 0 {
        pll_start(PLL_SYS, RESET_PLL_SYS, fbdiv, pd1, pd2);
        wr(CLOCKS + 0x3C, rd(CLOCKS + 0x3C) | 1);
        while rd(CLOCKS + 0x44) & (1 << 1) == 0 {}
    }
    if wake_n < 30 && unsafe { GPIO_SLOT[wake_n] } == 0xFF {
        let r = wake_n as u32 / 8;
        wr(IO_BANK0 + 0x100 + 4 * r + CLR, 0xF << ((wake_n % 8) * 4)); // PROC0_INTE off
    }
}

// ---- start-up -------------------------------------------------------------

/// Clocks, peripherals out of reset and the console, before the program starts.
pub fn init() {
    clocks_init();
    unreset(RESET_IO_BANK0 | RESET_PADS_BANK0 | RESET_TIMER);
    console_init();
}

/// Console work at delay / poll points (none: the console is interrupt driven).
fn console_poll() {}

/// Fogu line of generated line `i` (0-based).
fn line_entry(i: usize) -> u16 {
    crate::LINE_MAP[i]
}
