//! Fogu MCU runtime for the ESP32-C3 and the ESP32: what the compiled Fogu
//! program calls on the chip.
//!
//! Start-up, clocks (CPU at its maximum: 160 MHz C3, 240 MHz ESP32),
//! watchdogs, the UART, I2C, SPI, LEDC (PWM) and ADC drivers come from
//! `esp-hal` (the ESP chips need much more set-up than an STM32 before
//! `main`). Pins are configured with esp-hal's drivers, then driven through
//! the GPIO registers directly, so a pin stays a plain number that Fogu can
//! copy around. GPIO edge interrupts go through esp-hal's GPIO handler.
//! The chip part that follows (`esp_c3.rs` / `esp_32.rs`) has the ADC
//! channels, the temperature sensor and the C3's USB-Serial-JTAG console.
//! The image is booted by the ESP-IDF second-stage bootloader, which reads the
//! app descriptor below.

use crate::board;
use core::ptr::{read_volatile, write_volatile};
use esp_hal::gpio::{AnyPin, Event, Input, InputConfig, Io, Level, Output, OutputConfig, Pull};
use esp_hal::time::Rate;
use esp_hal::uart::{Config, Uart};
use esp_hal::Blocking;

esp_bootloader_esp_idf::esp_app_desc!();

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

pub fn critical<R>(f: impl FnOnce() -> R) -> R {
    critical_section::with(|_| f())
}

/// The core this code runs on (always 0 on the single-core C3).
pub fn core_id_hw() -> u32 {
    esp_hal::system::Cpu::current() as u32
}

fn idle() {
    core::hint::spin_loop();
}

// ---- GPIO -----------------------------------------------------------------

/// The pull each pin was configured with (for re-creating its input driver).
static mut PULL: [u8; 40] = [0; 40];

fn pull_of(p: u8) -> Pull {
    match p {
        1 => Pull::Up,
        2 => Pull::Down,
        _ => Pull::None,
    }
}

// GPIO block offsets (the same on the ESP32 and the ESP32-C3 for GPIO0..31;
// the ESP32's GPIO32..39 are in the "1" registers).
const OUT: u32 = 0x04;
const OUT_W1TS: u32 = 0x08;
const OUT_W1TC: u32 = 0x0C;
const OUT1: u32 = 0x10;
const OUT1_W1TS: u32 = 0x14;
const OUT1_W1TC: u32 = 0x18;
const IN: u32 = 0x3C;
const IN1: u32 = 0x40;

/// A pin: GPIO number (`port` is always 0 on the ESP chips).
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

    fn num(self) -> u8 {
        if self.port == NO_PORT {
            fail(E_PIN_UNSET, 0);
        }
        self.n
    }

    fn any(self) -> AnyPin<'static> {
        unsafe { AnyPin::steal(self.num()) }
    }

    /// (register offset for GPIO0..31, for GPIO32..39, bit mask)
    fn bank(self, low: u32, high: u32) -> (u32, u32) {
        let n = self.num();
        if n < 32 { (board::GPIO + low, 1 << n) } else { (board::GPIO + high, 1 << (n - 32)) }
    }

    /// Push-pull output, starting low.
    pub fn output(self) -> Pin {
        if self.num() >= board::INPUT_ONLY_FROM {
            fail(E_INPUT_ONLY, 0);
        }
        // the pin keeps esp-hal's configuration: the driver itself is not needed
        core::mem::forget(Output::new(self.any(), Level::Low, OutputConfig::default()));
        self
    }

    /// Input; `pull`: 0 = none, 1 = pull-up, 2 = pull-down.
    pub fn input(self, pull: u32) -> Pin {
        let n = self.num() as usize;
        if let Some(p) = unsafe { (*(&raw mut PULL)).get_mut(n) } {
            *p = pull as u8;
        }
        core::mem::forget(Input::new(self.any(), InputConfig::default().with_pull(pull_of(pull as u8))));
        self
    }

    pub fn high(self) {
        let (a, m) = self.bank(OUT_W1TS, OUT1_W1TS);
        wr(a, m);
    }
    pub fn low(self) {
        let (a, m) = self.bank(OUT_W1TC, OUT1_W1TC);
        wr(a, m);
    }
    pub fn write(self, v: bool) {
        if v { self.high() } else { self.low() }
    }
    pub fn toggle(self) {
        let (a, m) = self.bank(OUT, OUT1);
        if rd(a) & m != 0 { self.low() } else { self.high() }
    }
    pub fn read(self) -> bool {
        let (a, m) = self.bank(IN, IN1);
        rd(a) & m != 0
    }
}

// ---- GPIO edge interrupts ---------------------------------------------------

static mut GPIO_SLOT: [u8; 40] = [0xFF; 40];
static mut GPIO_HANDLER: bool = false;
const GPIO_STATUS: u32 = 0x44;
const GPIO_STATUS_W1TC: u32 = 0x4C;
const GPIO_STATUS1: u32 = 0x50;
const GPIO_STATUS1_W1TC: u32 = 0x58;

/// Calls handler `slot` (from `poll`) after an edge on `pin`: 1 rising,
/// 2 falling, 3 both. The pin becomes an input (keeping its pull).
pub fn on_edge(pin: Pin, edge: u8, slot: u8, debounce: bool) {
    let hw = edge_register(slot, edge, debounce);
    let n = pin.num() as usize;
    critical(|| unsafe {
        if let Some(s) = (*(&raw mut GPIO_SLOT)).get_mut(n) {
            *s = slot;
        }
        if !GPIO_HANDLER {
            GPIO_HANDLER = true;
            Io::new(esp_hal::peripherals::IO_MUX::steal()).set_interrupt_handler(gpio_isr);
        }
        let pull = (*(&raw const PULL)).get(n).copied().unwrap_or(0);
        let mut input = Input::new(pin.any(), InputConfig::default().with_pull(pull_of(pull)));
        input.listen(match hw {
            1 => Event::RisingEdge,
            2 => Event::FallingEdge,
            4 => Event::LowLevel,
            5 => Event::HighLevel,
            _ => Event::AnyEdge,
        });
        (*(&raw mut GPIO_EVENT))[n] = hw;
        core::mem::forget(input);
    });
}

/// What each pin listens for (for `pin.on()`).
static mut GPIO_EVENT: [u8; 40] = [0; 40];
static mut IRQ_TOKEN: Option<critical_section::RestoreState> = None;

fn slot_of_pin(pin: Pin) -> u8 {
    unsafe { (*(&raw const GPIO_SLOT)).get(pin.num() as usize).copied().unwrap_or(0xFF) }
}
pub fn pin_irq_enable(pin: Pin, on: bool) {
    let n = pin.num() as usize;
    let hw = unsafe { GPIO_EVENT[n] };
    let mut input = unsafe { Input::new(pin.any(), InputConfig::default().with_pull(pull_of((*(&raw const PULL)).get(n).copied().unwrap_or(0)))) };
    if on {
        input.listen(match hw {
            1 => Event::RisingEdge,
            2 => Event::FallingEdge,
            4 => Event::LowLevel,
            5 => Event::HighLevel,
            _ => Event::AnyEdge,
        });
    } else {
        input.unlisten();
    }
    core::mem::forget(input);
}
pub fn pin_irq_detach(pin: Pin) {
    pin_irq_enable(pin, false);
    unsafe { GPIO_SLOT[pin.num() as usize] = 0xFF };
}
/// esp-hal's GPIO handler has one priority for every pin: a per-pin priority is ignored.
pub fn pin_irq_priority(_pin: Pin, _prio: u8) {}
/// Interrupts masked / unmasked (the critical-section implementation of esp-hal).
pub fn irq_set(on: bool) {
    unsafe {
        if on {
            if let Some(t) = (*(&raw mut IRQ_TOKEN)).take() {
                critical_section::release(t);
            }
        } else if (*(&raw const IRQ_TOKEN)).is_none() {
            *(&raw mut IRQ_TOKEN) = Some(critical_section::acquire());
        }
    }
}

#[esp_hal::handler]
fn gpio_isr() {
    let low = rd(board::GPIO + GPIO_STATUS);
    let high = if board::INPUT_ONLY_FROM < 40 { rd(board::GPIO + GPIO_STATUS1) } else { 0 };
    wr(board::GPIO + GPIO_STATUS_W1TC, low);
    if high != 0 {
        wr(board::GPIO + GPIO_STATUS1_W1TC, high);
    }
    for n in 0..40usize {
        let set = if n < 32 { low & (1 << n) != 0 } else { high & (1 << (n - 32)) != 0 };
        if set {
            let slot = unsafe { (*(&raw const GPIO_SLOT)).get(n).copied().unwrap_or(0xFF) };
            if unsafe { GPIO_EVENT[n] } >= 4 {
                pin_irq_enable(Pin::at(0, n as u8), false); // a level would fire again at once
            }
            if slot != 0xFF {
                edge_event(slot, Pin::at(0, n as u8).read());
            }
        }
    }
}

// ---- serial console: UART0 (or the C3's USB-Serial-JTAG, in the chip part) ----

static mut UART: Option<Uart<'static, Blocking>> = None;

fn uart() -> Option<&'static mut Uart<'static, Blocking>> {
    unsafe { (*(&raw mut UART)).as_mut() }
}

fn serial_init() {
    if board::USB_CONSOLE {
        return;
    }
    let cfg = Config::default().with_baudrate(board::BAUD);
    let uart0 = unsafe { esp_hal::peripherals::UART0::steal() };
    if let Ok(u) = Uart::new(uart0, cfg) {
        let u = u.with_tx(unsafe { AnyPin::steal(board::TX.1) }).with_rx(unsafe { AnyPin::steal(board::RX.1) });
        unsafe { *(&raw mut UART) = Some(u) };
    }
}

/// Sends a byte (the UART's 128-byte FIFO buffers it; waits only when it is full).
pub fn putc(b: u8) {
    if board::USB_CONSOLE {
        return usb_putc(b);
    }
    // with a second core printing too, one byte at a time under the lock
    if crate::MULTICORE {
        return critical(|| putc_uart(b));
    }
    putc_uart(b)
}

fn putc_uart(b: u8) {
    if let Some(u) = uart() {
        loop {
            match u.write(&[b]) {
                Ok(0) => continue,
                _ => break,
            }
        }
    }
}

/// Next received byte, or -1 if none is waiting.
pub fn getc() -> i32 {
    if board::USB_CONSOLE {
        return usb_getc();
    }
    if let Some(u) = uart() {
        if u.read_ready() {
            let mut b = [0u8; 1];
            if let Ok(1) = u.read(&mut b) {
                return b[0] as i32;
            }
        }
    }
    -1
}

pub fn available() -> bool {
    if board::USB_CONSOLE {
        return usb_available();
    }
    uart().is_some_and(|u| u.read_ready())
}

pub fn flush() {
    if board::USB_CONSOLE {
        return usb_flush();
    }
    if let Some(u) = uart() {
        let _ = u.flush();
    }
}

/// At every delay / poll: the C3's USB console queue, and `mcu.serial.onReceive`
/// (the ESP console is polled, so received bytes are noticed here).
fn console_poll() {
    if board::USB_CONSOLE {
        usb_poll();
    }
    crate::extra_poll();
    let slot = rx_slot();
    if slot != 0xFF && available() {
        event(slot);
    }
}

// ---- esp-rtos: the scheduler the network and the tasks run on (started once) ----

// `rtos_start()` (a heap and esp-rtos on TIMG0, once) is appended by the
// firmware generator only when the program uses the network or tasks: the
// esp-rtos and esp-alloc crates are not in the other builds.

// ---- the hardware alarm of mcu.timer: TIMG1's timer 0 (TIMG0 is the scheduler's) ----

static mut ALARM: Option<esp_hal::timer::OneShotTimer<'static, Blocking>> = None;

fn hw_alarm_set(at: u32) {
    let delta = at.wrapping_sub(micros_u32()).max(5);
    unsafe {
        let a = (*(&raw mut ALARM)).get_or_insert_with(|| {
            let g = esp_hal::timer::timg::TimerGroup::new(esp_hal::peripherals::TIMG1::steal());
            let mut t = esp_hal::timer::OneShotTimer::new(g.timer0);
            t.set_interrupt_handler(alarm_isr);
            t.listen();
            t
        });
        let _ = a.schedule(esp_hal::time::Duration::from_micros(delta as u64));
    }
}
fn hw_alarm_stop() {
    if let Some(a) = unsafe { (*(&raw mut ALARM)).as_mut() } {
        a.stop();
    }
}

#[esp_hal::handler]
fn alarm_isr() {
    if let Some(a) = unsafe { (*(&raw mut ALARM)).as_mut() } {
        a.clear_interrupt();
    }
    timers_isr();
}

// ---- time -----------------------------------------------------------------

fn us64() -> u64 {
    esp_hal::time::Instant::now().duration_since_epoch().as_micros()
}

fn micros_u32() -> u32 {
    us64() as u32
}

/// Milliseconds since start (wraps after about 24 days).
pub fn millis() -> i32 {
    (us64() / 1000) as u32 as i32
}

// ---- PWM (LEDC, low-speed channels; any output pin through the GPIO matrix) --

use esp_hal::ledc::channel::{self, ChannelHW, ChannelIFace};
use esp_hal::ledc::timer::{self, TimerIFace};
use esp_hal::ledc::{LSGlobalClkSource, Ledc, LowSpeed};

static mut LEDC: Option<Ledc<'static>> = None;
static mut LEDC_TIMERS: [Option<timer::Timer<'static, LowSpeed>>; 4] = [None, None, None, None];
static mut TIMER_FREQ: [u32; 4] = [0; 4];
static mut TIMER_BITS: [u8; 4] = [0; 4];
static mut LEDC_CHANNELS: [Option<channel::Channel<'static, LowSpeed>>; 8] = [None, None, None, None, None, None, None, None];
static mut NEXT_CHANNEL: u8 = 0;

fn timer_number(i: usize) -> timer::Number {
    match i {
        0 => timer::Number::Timer0,
        1 => timer::Number::Timer1,
        2 => timer::Number::Timer2,
        _ => timer::Number::Timer3,
    }
}

fn channel_number(i: u8) -> channel::Number {
    use channel::Number::*;
    match i {
        0 => Channel0,
        1 => Channel1,
        2 => Channel2,
        3 => Channel3,
        4 => Channel4,
        #[cfg(not(target_arch = "riscv32"))]
        6 => Channel6,
        #[cfg(not(target_arch = "riscv32"))]
        7 => Channel7,
        _ => Channel5,
    }
}

fn duty_bits(bits: u8) -> timer::config::Duty {
    use timer::config::Duty::*;
    match bits {
        ..=4 => Duty4Bit,
        5 => Duty5Bit,
        6 => Duty6Bit,
        7 => Duty7Bit,
        8 => Duty8Bit,
        9 => Duty9Bit,
        10 => Duty10Bit,
        11 => Duty11Bit,
        12 => Duty12Bit,
        13 => Duty13Bit,
        _ => Duty14Bit,
    }
}

#[derive(Clone, Copy)]
pub struct Pwm {
    ch: u8,
    timer: u8,
}

impl Pwm {
    pub const NONE: Pwm = Pwm { ch: 0xFF, timer: 0 };

    /// Starts PWM on a pin (duty 0). Up to 4 different frequencies and 6 (C3)
    /// or 8 (ESP32) pins.
    pub fn new(_port: u8, n: u8, _unit: u8, _ch: u8, _af: u8, freq: i32, line: u16) -> Pwm {
        if freq <= 0 || freq > 1_000_000 {
            fail(E_PWM_FREQ, line);
        }
        unsafe {
            let ledc = &mut *(&raw mut LEDC);
            if ledc.is_none() {
                let mut l = Ledc::new(esp_hal::peripherals::LEDC::steal());
                l.set_global_slow_clock(LSGlobalClkSource::APBClk);
                *ledc = Some(l);
            }
            let ledc: &'static Ledc<'static> = ledc.as_ref().unwrap();
            let f = freq as u32;
            // a timer at this frequency, or a free one
            let freqs = &mut *(&raw mut TIMER_FREQ);
            let t = match freqs.iter().position(|&x| x == f) {
                Some(t) => t,
                None => {
                    let Some(t) = freqs.iter().position(|&x| x == 0) else { fail(E_NO_UNIT, line) };
                    // the most duty bits the 80 MHz APB clock allows at this frequency
                    let mut bits = 14u8;
                    while bits > 4 && (80_000_000u32 >> bits) < f {
                        bits -= 1;
                    }
                    let mut tm = ledc.timer::<LowSpeed>(timer_number(t));
                    if tm
                        .configure(timer::config::Config {
                            duty: duty_bits(bits),
                            clock_source: timer::LSClockSource::APBClk,
                            frequency: Rate::from_hz(f),
                        })
                        .is_err()
                    {
                        fail(E_PWM_FREQ, line);
                    }
                    (*(&raw mut LEDC_TIMERS))[t] = Some(tm);
                    freqs[t] = f;
                    (*(&raw mut TIMER_BITS))[t] = bits.max(4);
                    t
                }
            };
            let max_ch = if board::INPUT_ONLY_FROM < 40 { 8 } else { 6 };
            let c = NEXT_CHANNEL;
            if c >= max_ch {
                fail(E_NO_UNIT, line);
            }
            NEXT_CHANNEL = c + 1;
            let tref: &'static timer::Timer<'static, LowSpeed> = (*(&raw const LEDC_TIMERS))[t].as_ref().unwrap();
            let mut ch = ledc.channel(channel_number(c), AnyPin::steal(n));
            if ch
                .configure(channel::config::Config { timer: tref, duty_pct: 0, drive_mode: esp_hal::gpio::DriveMode::PushPull })
                .is_err()
            {
                fail(E_PWM_FREQ, line);
            }
            (*(&raw mut LEDC_CHANNELS))[c as usize] = Some(ch);
            Pwm { ch: c, timer: t as u8 }
        }
    }

    pub fn duty(self, pct: i32) {
        self.duty_fine(if pct < 0 { 0 } else if pct > 100 { 10000 } else { pct * 100 });
    }

    /// Duty in hundredths of a percent, 0..10000.
    pub fn duty_fine(self, v: i32) {
        let v = if v < 0 { 0 } else if v > 10000 { 10000 } else { v as u32 };
        unsafe {
            let Some(ch) = (*(&raw const LEDC_CHANNELS)).get(self.ch as usize).and_then(|c| c.as_ref()) else {
                fail(E_UNSET, 0)
            };
            let bits = (*(&raw const TIMER_BITS))[self.timer as usize & 3];
            ch.set_duty_hw(((1u32 << bits) * v / 10000).min((1 << bits) - 1));
        }
    }
}

// ---- I2C (I2C0 master, blocking) --------------------------------------------

use esp_hal::i2c::master as i2cm;

static mut I2C0: Option<i2cm::I2c<'static, Blocking>> = None;

#[derive(Clone, Copy)]
pub struct I2c {
    on: bool,
}

impl I2c {
    pub const NONE: I2c = I2c { on: false };

    pub fn new(_unit: u8, sda: (u8, u8), _sda_af: u8, scl: (u8, u8), _scl_af: u8, freq: i32, line: u16) -> I2c {
        if !(10_000..=400_000).contains(&freq) {
            fail(E_I2C_FREQ, line);
        }
        let cfg = i2cm::Config::default().with_frequency(Rate::from_hz(freq as u32));
        match i2cm::I2c::new(unsafe { esp_hal::peripherals::I2C0::steal() }, cfg) {
            Ok(i) => {
                let i = i.with_sda(unsafe { AnyPin::steal(sda.1) }).with_scl(unsafe { AnyPin::steal(scl.1) });
                unsafe { *(&raw mut I2C0) = Some(i) };
            }
            Err(_) => fail(E_I2C_FREQ, line),
        }
        I2c { on: true }
    }

    fn dev(self) -> &'static mut i2cm::I2c<'static, Blocking> {
        match unsafe { (*(&raw mut I2C0)).as_mut() } {
            Some(d) if self.on => d,
            _ => fail(E_UNSET, 0),
        }
    }

    /// Writes `data`; true when the device acknowledged (no data: whether it answers).
    pub fn write(self, addr: i32, data: Bytes, line: u16) -> bool {
        let a = byte(addr, line);
        self.dev().write(a, data.as_slice()).is_ok()
    }

    /// Writes `data` (if any), then reads `n` bytes after a repeated START.
    pub fn write_read(self, addr: i32, data: Bytes, n: i32, line: u16) -> Bytes {
        let a = byte(addr, line);
        let mut out = Bytes::zeros(n, line);
        let d = self.dev();
        let ok = match (data.len() > 0, n > 0) {
            (true, true) => d.write_read(a, data.as_slice(), out.as_mut_slice()).is_ok(),
            (true, false) => d.write(a, data.as_slice()).is_ok(),
            (false, true) => d.read(a, out.as_mut_slice()).is_ok(),
            (false, false) => d.write(a, &[]).is_ok(),
        };
        if ok { out } else { Bytes::EMPTY }
    }
}

// ---- SPI (SPI2 master, blocking) --------------------------------------------

use esp_hal::spi::master as spim;

static mut SPI2: Option<spim::Spi<'static, Blocking>> = None;

#[derive(Clone, Copy)]
pub struct SpiHw {
    on: bool,
}

impl SpiHw {
    pub const NONE: SpiHw = SpiHw { on: false };

    pub fn new(_unit: u8, _af: u8, sck: (u8, u8), mosi: (u8, u8), miso: (u8, u8), line: u16) -> SpiHw {
        match spim::Spi::new(unsafe { esp_hal::peripherals::SPI2::steal() }, spim::Config::default()) {
            Ok(s) => {
                let s = s
                    .with_sck(unsafe { AnyPin::steal(sck.1) })
                    .with_mosi(unsafe { AnyPin::steal(mosi.1) })
                    .with_miso(unsafe { AnyPin::steal(miso.1) });
                unsafe { *(&raw mut SPI2) = Some(s) };
            }
            Err(_) => fail(E_UNSET, line),
        }
        SpiHw { on: true }
    }
    pub fn unit(&self) -> usize {
        0
    }
    pub const LSB_IN_HARDWARE: bool = true;
    /// esp-hal's divider from the 80 MHz SPI clock; returns the clock it should give
    /// (esp-hal does not report it: an integer division of 80 MHz, rounded like its driver).
    pub fn configure(&self, freq: u32, mode: u8, lsb: bool) -> u32 {
        let m = match mode & 3 {
            0 => esp_hal::spi::Mode::_0,
            1 => esp_hal::spi::Mode::_1,
            2 => esp_hal::spi::Mode::_2,
            _ => esp_hal::spi::Mode::_3,
        };
        let order = if lsb { esp_hal::spi::BitOrder::LsbFirst } else { esp_hal::spi::BitOrder::MsbFirst };
        let f = freq.clamp(1, 80_000_000);
        let cfg = spim::Config::default().with_frequency(Rate::from_hz(f)).with_mode(m).with_read_bit_order(order).with_write_bit_order(order);
        if let Some(s) = unsafe { (*(&raw mut SPI2)).as_mut() } {
            let _ = s.apply_config(&cfg);
        }
        let div = (80_000_000 + f / 2) / f;
        80_000_000 / div.max(1)
    }
    /// Clocks `buf` out and the answer back in, in place.
    pub fn xfer(&self, buf: &mut [u8]) {
        let Some(s) = (unsafe { (*(&raw mut SPI2)).as_mut() }).filter(|_| self.on) else { fail(E_UNSET, 0) };
        let _ = s.transfer(buf);
    }
}

// ---- reset, watchdog, sleep --------------------------------------------------------

use esp_hal::rtc_cntl::{Rtc, RwdtStage};
use esp_hal::rtc_cntl::SocResetReason;

static mut RTC_DRV: Option<Rtc<'static>> = None;

fn rtc_drv() -> &'static mut Rtc<'static> {
    unsafe {
        if (*(&raw const RTC_DRV)).is_none() {
            *(&raw mut RTC_DRV) = Some(Rtc::new(esp_hal::peripherals::RTC_TIMER::steal()));
        }
        (*(&raw mut RTC_DRV)).as_mut().unwrap()
    }
}

pub fn reset_reason_bytes() -> &'static [u8] {
    match esp_hal::system::reset_reason() {
        Some(SocResetReason::ChipPowerOn) => b"power-on",
        Some(SocResetReason::CoreSw) | Some(SocResetReason::Cpu0Sw) => b"software",
        Some(SocResetReason::CoreDeepSleep) => b"deep-sleep",
        Some(SocResetReason::CoreRtcWdt) | Some(SocResetReason::CoreMwdt0) | Some(SocResetReason::CoreMwdt1) | Some(SocResetReason::Cpu0RtcWdt) | Some(SocResetReason::SysRtcWdt) => b"watchdog",
        Some(SocResetReason::SysBrownOut) => b"brown-out",
        #[cfg(target_arch = "riscv32")]
        Some(SocResetReason::CoreUsbUart) | Some(SocResetReason::CoreUsbJtag) => b"usb",
        _ => b"unknown",
    }
}

pub fn reset_now() -> ! {
    flush();
    esp_hal::system::software_reset()
}

/// The RTC watchdog (stage 0 resets the system).
pub fn wdt_start(ms: u32) -> u32 {
    let r = rtc_drv();
    r.rwdt.set_timeout(RwdtStage::Stage0, esp_hal::time::Duration::from_millis(ms as u64));
    r.rwdt.enable();
    ms
}
pub fn wdt_feed() {
    rtc_drv().rwdt.feed();
}

/// Deep sleep for `ms` (the RTC timer wakes the chip; `wake`: a level on an
/// RTC-capable pin — GPIO0..5 on the C3 — the opposite of the one it has now).
/// The chip restarts: the program runs from the beginning with
/// `mcu.resetReason()` = "deep-sleep". A few µA (plus the board's own parts).
pub fn deep_sleep(ms: u32, wake: Pin) -> ! {
    flush();
    use esp_hal::rtc_cntl::sleep::{LowPower, RtcSleepConfig};
    let _ = rtc_drv();
    let mut lp = LowPower::new(unsafe { esp_hal::peripherals::LPWR::steal() });
    lp.set_wakeup_deadline(esp_hal::time::Instant::now() + esp_hal::time::Duration::from_millis(ms.max(1) as u64));
    if wake.port != NO_PORT {
        let level_now = wake.read();
        let pull = if level_now { Pull::Up } else { Pull::Down };
        let mut i = Input::new(unsafe { AnyPin::steal(wake.n) }, InputConfig::default().with_pull(pull));
        i.listen(if level_now { Event::LowLevel } else { Event::HighLevel });
        if i.apply_wakeup_config(&esp_hal::gpio::WakeupConfig::default().with_low_power_path(true)).is_err() {
            fail(E_NO_UNIT, 0);
        }
        core::mem::forget(i);
    }
    lp.sleep_deep(RtcSleepConfig::default())
}

// ---- start-up -------------------------------------------------------------

/// esp-hal start-up (clocks at their maximum, watchdogs off) and the console.
pub fn init() {
    let _ = esp_hal::init(esp_hal::Config::default().with_cpu_clock(esp_hal::clock::CpuClock::max()));
    serial_init();
}

/// Runtime errors: handlers never run inside interrupts, nothing to mask.
fn irq_off() {}

/// Fogu line of generated line `i` (0-based).
fn line_entry(i: usize) -> u16 {
    crate::LINE_MAP[i]
}
