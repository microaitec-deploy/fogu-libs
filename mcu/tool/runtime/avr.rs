//! Fogu MCU runtime for the ATmega328P (Arduino Uno / Nano): what the
//! compiled Fogu program calls on the chip.
//!
//! Plain volatile register access, and no C runtime: the vector table, the
//! start-up code (stack, .data copy, .bss clear) and `__mulsi3` are below in
//! assembly, so the firmware links with rust-lld alone (no avr-gcc/avr-libc).
//! GPIO through DDRx/PORTx/PINx with pin-change interrupts, the console on
//! USART0 (D0/D1 = the board's USB-serial chip, interrupt driven both ways),
//! Timer0 in fast PWM mode 7 (TOP = OCR0A) for a 1 ms tick (and microseconds
//! from its counter; its channel B is the 1 kHz PWM of D5),
//! the ADC, PWM on Timer1 (D9, D10) and Timer2 (D3, D11), TWI (I2C) and SPI.
//! Every constant string is in flash (`.progmem`) and read with `lpm`.

use crate::board;
use core::ptr::{read_volatile, write_volatile};

core::arch::global_asm!(
    r#"
    .section .vectors,"ax",@progbits
    .global __vectors
__vectors:
    jmp __fogu_reset
    jmp __fogu_bad_interrupt        ; 1 INT0
    jmp __fogu_bad_interrupt        ; 2 INT1
    jmp __vector_3                  ; PCINT0: port B pin changes
    jmp __vector_4                  ; PCINT1: port C
    jmp __vector_5                  ; PCINT2: port D
    jmp __vector_6                  ; WDT: wakes a deep sleep
    .rept 4
    jmp __fogu_bad_interrupt        ; 7 TIMER2_COMPA .. 10 TIMER1_CAPT
    .endr
    jmp __vector_11                 ; TIMER1_COMPA: the alarm of mcu.timer
    .rept 2
    jmp __fogu_bad_interrupt
    .endr
    jmp __vector_14                 ; TIMER0_COMPA: the 1 ms tick
    .rept 3
    jmp __fogu_bad_interrupt
    .endr
    jmp __vector_18                 ; USART_RX
    jmp __vector_19                 ; USART_UDRE: send the next queued byte
    .rept 6
    jmp __fogu_bad_interrupt
    .endr

    .section .init,"ax",@progbits
    .global __fogu_reset
__fogu_reset:
    clr r1
    out 0x3f, r1                    ; SREG = 0 (interrupts off)
    ldi r28, lo8(__stack)
    ldi r29, hi8(__stack)
    out 0x3e, r29                   ; SPH
    out 0x3d, r28                   ; SPL
    ldi r17, hi8(__data_end)        ; copy .data from flash
    ldi r26, lo8(__data_start)
    ldi r27, hi8(__data_start)
    ldi r30, lo8(__data_load_start)
    ldi r31, hi8(__data_load_start)
    rjmp 2f
1:  lpm r0, Z+
    st X+, r0
2:  cpi r26, lo8(__data_end)
    cpc r27, r17
    brne 1b
    ldi r18, hi8(__bss_end)         ; clear .bss
    ldi r26, lo8(__bss_start)
    ldi r27, hi8(__bss_start)
    rjmp 4f
3:  st X+, r1
4:  cpi r26, lo8(__bss_end)
    cpc r27, r18
    brne 3b
    sts __fogu_mcusr, r2            ; the reset flags Optiboot passes in r2
    call main
5:  rjmp 5b

    .global __fogu_bad_interrupt
__fogu_bad_interrupt:
    jmp 0

    ; 32-bit multiply (libgcc's name; LLVM calls it for i32 *). In: r25:r22 × r21:r18,
    ; out: r25:r22. Only r0 is clobbered (r1 is left 0), so it fits gcc's
    ; special calling convention for this helper as well as the normal one.
    .section .text.__mulsi3,"ax",@progbits
    .global __mulsi3
__mulsi3:
    push r26
    push r27
    push r30
    push r31
    mul r22, r18
    movw r26, r0
    mul r22, r20
    movw r30, r0
    mul r23, r19
    add r30, r0
    adc r31, r1
    mul r24, r18
    add r30, r0
    adc r31, r1
    mul r22, r21
    add r31, r0
    mul r23, r20
    add r31, r0
    mul r24, r19
    add r31, r0
    mul r25, r18
    add r31, r0
    mul r22, r19
    add r27, r0
    adc r30, r1
    clr r1
    adc r31, r1
    mul r23, r18
    add r27, r0
    adc r30, r1
    clr r1
    adc r31, r1
    movw r22, r26
    movw r24, r30
    pop r31
    pop r30
    pop r27
    pop r26
    ret
"#
);

#[inline(always)]
fn rd(a: u16) -> u8 {
    unsafe { read_volatile(a as *const u8) }
}
#[inline(always)]
fn wr(a: u16, v: u8) {
    unsafe { write_volatile(a as *mut u8, v) }
}
fn set_bits(a: u16, m: u8, on: bool) {
    let v = rd(a);
    wr(a, if on { v | m } else { v & !m });
}

const SREG: u16 = 0x5F;

/// Reads a byte of a constant string from flash.
#[inline(always)]
fn pbyte(p: *const u8) -> u8 {
    let b: u8;
    unsafe { core::arch::asm!("lpm {b}, Z", b = out(reg) b, in("Z") p as u16) };
    b
}

pub fn critical<R>(f: impl FnOnce() -> R) -> R {
    let sreg = rd(SREG);
    unsafe { core::arch::asm!("cli") };
    let r = f();
    wr(SREG, sreg);
    r
}

/// Sleeps (idle mode) until the next interrupt: Timer0 wakes it every millisecond.
fn idle() {
    unsafe { core::arch::asm!("sleep") };
}

// ---- GPIO -----------------------------------------------------------------

/// A pin: port (B = 1, C = 2, D = 3) and bit 0..7.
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

    /// PINx; DDRx = PINx + 1, PORTx = PINx + 2.
    fn base(self) -> u16 {
        if self.port == NO_PORT {
            fail(E_PIN_UNSET, 0);
        }
        0x20 + 3 * self.port as u16
    }

    fn set_bit(a: u16, m: u8, on: bool) {
        // interrupts never touch DDRx/PORTx, but keep read-modify-write atomic anyway
        critical(|| set_bits(a, m, on));
    }

    /// Push-pull output.
    pub fn output(self) -> Pin {
        Self::set_bit(self.base() + 1, 1 << self.n, true);
        self
    }

    /// Input; `pull`: 0 = none, 1 = pull-up (the AVR has no pull-downs).
    pub fn input(self, pull: u32) -> Pin {
        let b = self.base();
        Self::set_bit(b + 1, 1 << self.n, false);
        Self::set_bit(b + 2, 1 << self.n, pull == 1);
        self
    }

    pub fn high(self) {
        Self::set_bit(self.base() + 2, 1 << self.n, true);
    }
    pub fn low(self) {
        Self::set_bit(self.base() + 2, 1 << self.n, false);
    }
    pub fn write(self, v: bool) {
        if v { self.high() } else { self.low() }
    }
    pub fn toggle(self) {
        wr(self.base(), 1 << self.n); // writing 1 to PINx toggles PORTx
    }
    pub fn read(self) -> bool {
        rd(self.base()) & (1 << self.n) != 0
    }
}

// ---- pin-change interrupts (PCINT0..2 = ports B, C, D) ---------------------

/// Handler slot per pin (port index × 8 + bit; 0xFF: none), wanted edges, last levels.
static mut PC_SLOT: [u8; 24] = [0xFF; 24];
static mut PC_EDGE: [u8; 24] = [0; 24];
static mut PC_PREV: [u8; 3] = [0; 3];

/// Calls handler `slot` (from `poll`) after an edge on `pin`: 1 rising, 2 falling, 3 both.
pub fn on_edge(pin: Pin, edge: u8, slot: u8, debounce: bool) {
    let hw = edge_register(slot, edge, debounce);
    let b = pin.base();
    let k = (pin.port.wrapping_sub(1) & 3) as usize;
    let i = (k * 8 + (pin.n & 7) as usize) % 24;
    critical(|| unsafe {
        PC_SLOT[i] = slot;
        PC_EDGE[i] = hw;
        PC_PREV[k % 3] = rd(b);
        set_bits(0x6B + k as u16, 1 << pin.n, true); // PCMSKk
        set_bits(0x68, 1 << k, true); // PCICR
    });
}

fn slot_of_pin(pin: Pin) -> u8 {
    let k = (pin.port.wrapping_sub(1) & 3) as usize;
    let i = (k * 8 + (pin.n & 7) as usize) % 24;
    unsafe { PC_SLOT[i] }
}
pub fn pin_irq_enable(pin: Pin, on: bool) {
    let k = (pin.port.wrapping_sub(1) & 3) as u16;
    critical(|| {
        if on {
            unsafe { PC_PREV[(k % 3) as usize] = rd(pin.base()) };
        }
        set_bits(0x6B + k, 1 << pin.n, on); // PCMSKk
    });
}
pub fn pin_irq_detach(pin: Pin) {
    pin_irq_enable(pin, false);
    let k = (pin.port.wrapping_sub(1) & 3) as usize;
    unsafe { PC_SLOT[(k * 8 + (pin.n & 7) as usize) % 24] = 0xFF };
}
/// The ATmega328P has no interrupt priorities: ignored.
pub fn pin_irq_priority(_pin: Pin, _prio: u8) {}
pub fn irq_set(on: bool) {
    unsafe {
        if on {
            core::arch::asm!("sei");
        } else {
            core::arch::asm!("cli");
        }
    }
}

fn pc_isr(k: usize) {
    let now = rd(0x23 + 3 * k as u16);
    let changed = unsafe { now ^ PC_PREV[k] };
    unsafe { PC_PREV[k] = now };
    for n in 0..8 {
        if changed & (1 << n) != 0 {
            let i = k * 8 + n;
            let (slot, hw) = unsafe { (PC_SLOT[i], PC_EDGE[i]) };
            let level = now & (1 << n) != 0;
            if slot != 0xFF && ((level && hw & 1 != 0) || (!level && hw & 2 != 0)) {
                edge_event(slot, level);
            }
        }
    }
}

#[no_mangle]
pub unsafe extern "avr-interrupt" fn __vector_3() {
    pc_isr(0);
}
#[no_mangle]
pub unsafe extern "avr-interrupt" fn __vector_4() {
    pc_isr(1);
}
#[no_mangle]
pub unsafe extern "avr-interrupt" fn __vector_5() {
    pc_isr(2);
}

// ---- serial console (USART0) ----------------------------------------------

const UCSR0A: u16 = 0xC0;
const UCSR0B: u16 = 0xC1;
const UCSR0C: u16 = 0xC2;
const UBRR0L: u16 = 0xC4;
const UBRR0H: u16 = 0xC5;
const UDR0: u16 = 0xC6;
const U2X0: u8 = 1 << 1;
const TXC0: u8 = 1 << 6;
const UDRIE0: u8 = 1 << 5;
const RXCIE0: u8 = 1 << 7;

static mut WRITTEN: bool = false;

fn serial_init() {
    // double speed, as the Arduino core does: 115200 at 16 MHz → UBRR 16 (2.1 % fast)
    let ubrr = ((board::CLOCK_HZ + 4 * board::BAUD) / (8 * board::BAUD) - 1) as u16;
    wr(UCSR0A, U2X0);
    wr(UBRR0H, (ubrr >> 8) as u8);
    wr(UBRR0L, ubrr as u8);
    wr(UCSR0C, 0b11 << 1); // 8N1
    wr(UCSR0B, RXCIE0 | (1 << 4) | (1 << 3)); // RX interrupt | RXEN0 | TXEN0
}

fn putc_direct(b: u8) {
    while rd(UCSR0A) & (1 << 5) == 0 {} // UDRE0
    wr(UCSR0A, TXC0 | U2X0); // clear "transmit complete"
    wr(UDR0, b);
    unsafe { write_volatile(&raw mut WRITTEN, true) };
}

/// Queues a byte; the "data register empty" interrupt sends it.
pub fn putc(b: u8) {
    // wait for room with interrupts on, then queue and enable atomically, so
    // the interrupt never runs with nothing to send
    while !critical(|| {
        if unsafe { read_volatile(&raw const TXSYNC) } {
            putc_direct(b);
            return true;
        }
        if tx_try_push(b) {
            set_bits(UCSR0B, UDRIE0, true);
            true
        } else {
            false
        }
    }) {}
}

/// USART_UDRE: the data register can take the next byte; the interrupt is
/// switched off as soon as the ring is empty (as the Arduino core does).
#[no_mangle]
pub unsafe extern "avr-interrupt" fn __vector_19() {
    if let Some(b) = tx_pop() {
        wr(UCSR0A, TXC0 | U2X0);
        wr(UDR0, b);
        write_volatile(&raw mut WRITTEN, true);
    }
    if tx_empty() {
        set_bits(UCSR0B, UDRIE0, false);
    }
}

/// USART_RX: a byte arrived.
#[no_mangle]
pub unsafe extern "avr-interrupt" fn __vector_18() {
    rx_push(rd(UDR0));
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
    while !tx_empty() {}
    if unsafe { read_volatile(&raw const WRITTEN) } {
        while rd(UCSR0A) & TXC0 == 0 {}
    }
}

// ---- time -----------------------------------------------------------------

static mut TICKS: u32 = 0;

// ---- the hardware alarm of mcu.timer: Timer1 in normal mode, clk/8 (0.5 µs per count) ----

static mut ALARM_ON: bool = false;

/// The alarm at `at` (µs of `micros`): at most 30 ms at a time (16-bit counter; the
/// interrupt re-arms for the rest). Timer1 cannot do PWM (D9, D10) in the same program.
fn hw_alarm_set(at: u32) {
    unsafe {
        if !ALARM_ON {
            wr(0x80, 0); // TCCR1A: normal mode
            wr(0x81, 0b010); // TCCR1B: clk/8
            ALARM_ON = true;
        }
    }
    let mut delta = at.wrapping_sub(micros_u32());
    if delta > 30_000 {
        delta = 30_000;
    }
    let cnt = critical(|| (rd(0x84) as u16) | ((rd(0x85) as u16) << 8)); // TCNT1
    let target = cnt.wrapping_add((delta.max(4) * 2) as u16);
    wr16(0x89, target); // OCR1A
    wr(0x36, 1 << 1); // TIFR1: clear OCF1A
    wr(0x6F, 1 << 1); // TIMSK1: OCIE1A
}
fn hw_alarm_stop() {
    wr(0x6F, 0);
}

/// TIMER1_COMPA: the alarm.
#[no_mangle]
pub unsafe extern "avr-interrupt" fn __vector_11() {
    timers_isr();
}

/// The millisecond (from TIMER0_COMPA: `__vector_14` in tasks.rs or the task stub).
fn tick_ms() {
    unsafe {
        let p = &raw mut TICKS;
        write_volatile(p, read_volatile(p).wrapping_add(1));
    }
}

fn ticks() -> u32 {
    // a 32-bit read takes 4 instructions: keep the tick interrupt out
    critical(|| unsafe { read_volatile(&raw const TICKS) })
}

fn timer_init() {
    // Timer0, fast PWM with TOP = OCR0A = 249 (mode 7), clk/64: 16 MHz / 64 /
    // 250 = 1 kHz. Counts and interrupts like CTC, and leaves OC0B (D5) free
    // for a 1 kHz PWM.
    wr(0x44, 0b11); // TCCR0A: WGM01, WGM00
    wr(0x47, (board::CLOCK_HZ / 64 / 1000 - 1) as u8); // OCR0A
    wr(0x45, (1 << 3) | 0b011); // TCCR0B: WGM02, clk/64
    wr(0x6E, 1 << 1); // TIMSK0: OCIE0A
}

/// Milliseconds since start (wraps after about 24 days).
pub fn millis() -> i32 {
    ticks() as i32
}

/// Microseconds: the tick count and Timer0's counter (4 µs per count).
fn micros_u32() -> u32 {
    critical(|| {
        let mut t = unsafe { read_volatile(&raw const TICKS) };
        let c = rd(0x46); // TCNT0
        if rd(0x35) & (1 << 1) != 0 && c < 125 {
            t = t.wrapping_add(1); // the tick interrupt is pending
        }
        t.wrapping_mul(1000).wrapping_add(c as u32 * 4)
    })
}

// ---- ADC ------------------------------------------------------------------

const ADMUX: u16 = 0x7C;
const ADCSRA: u16 = 0x7A;

#[derive(Clone, Copy)]
pub struct Adc {
    ch: u8,
}

/// AVcc reference (01) for the pins and the bandgap, internal 1.1 V (11) for the temperature sensor.
fn admux_for(ch: u8) -> u8 {
    if ch == 8 { 0b1100_0000 | ch } else { 0b0100_0000 | ch }
}

fn adc_convert(ch: u8) -> i32 {
    let mux = admux_for(ch);
    let old = rd(ADMUX);
    if old != mux {
        wr(ADMUX, mux);
        if (old ^ mux) & 0b1100_0000 != 0 {
            // another reference: the Uno's 100 nF capacitor on AREF has to
            // charge or discharge (5 V ↔ 1.1 V), which takes milliseconds;
            // wait, then convert until two readings agree (no handlers meanwhile)
            let t = micros_u32();
            while micros_u32().wrapping_sub(t) < 10_000 {}
            let mut prev = adc_once();
            for _ in 0..50 {
                let v = adc_once();
                if (v - prev).abs() <= 1 {
                    return v;
                }
                prev = v;
            }
            return prev;
        }
        let t = micros_u32();
        while micros_u32().wrapping_sub(t) < 400 {} // the multiplexer and bandgap settle
        adc_once();
    }
    adc_once()
}

fn adc_once() -> i32 {
    wr(ADCSRA, 0b1100_0111); // ADEN, ADSC, clk/128 (125 kHz)
    while rd(ADCSRA) & (1 << 6) != 0 {}
    let lo = rd(0x78) as i32;
    let hi = rd(0x79) as i32;
    (hi << 8) | lo
}

/// Bits of a raw reading.
pub const ADC_BITS: u32 = 10;

impl Adc {
    pub const NONE: Adc = Adc { ch: 0xFF };

    pub fn new(ch: u8, port: u8, n: u8) -> Adc {
        if port != NO_PORT {
            Pin::at(port, n).input(0);
            set_bits(0x7E, 1 << n, true); // DIDR0: digital input off
        }
        Adc { ch }
    }
    /// Raw 10-bit value, 0..1023.
    pub fn read(self) -> i32 {
        if self.ch == 0xFF {
            fail(E_UNSET, 0);
        }
        adc_convert(self.ch)
    }
    /// Assumes a 5 V supply (USB); the 1.1 V channels use the internal reference.
    /// A reading with the internal 1.1 V reference instead of AVcc (`reference: "internal"`).
    pub fn read_ref(self, internal: bool) -> i32 {
        if !internal || self.ch == 8 {
            return self.read();
        }
        if self.ch == 0xFF {
            fail(E_UNSET, 0);
        }
        let mux = 0b1100_0000 | self.ch;
        let old = rd(ADMUX);
        wr(ADMUX, mux);
        if old != mux {
            let t = micros_u32();
            while micros_u32().wrapping_sub(t) < 10_000 {} // the AREF capacitor settles
            adc_once();
        }
        adc_once()
    }
    pub fn millivolts_ref(self, internal: bool) -> i32 {
        if internal && self.ch != 8 { self.read_ref(true) * 1100 / 1023 } else { self.millivolts() }
    }
    pub fn millivolts(self) -> i32 {
        let v = self.read();
        if self.ch == 8 { v * 1100 / 1023 } else { v * 5000 / 1023 }
    }
}

/// Chip temperature in °C (internal sensor, uncalibrated: ±10 °C; Atmel AN AVR122).
pub fn temperature() -> i32 {
    (adc_convert(8) - 324) * 100 / 122
}

// ---- PWM: Timer1 (D9 = OC1A, D10 = OC1B), Timer2 (D11 = OC2A, D3 = OC2B) ---

#[derive(Clone, Copy)]
pub struct Pwm {
    tim: u8,
    ch: u8,
    port: u8,
    n: u8,
}

static mut T1_TOP: u16 = 0;

fn wr16(hi: u16, v: u16) {
    critical(|| {
        wr(hi, (v >> 8) as u8); // high byte first (TEMP register)
        wr(hi - 1, v as u8);
    });
}

impl Pwm {
    pub const NONE: Pwm = Pwm { tim: 0, ch: 0, port: 0, n: 0 };

    /// Starts PWM on a pin (duty 0). Timer1 sets its frequency exactly; Timer2
    /// (8 bits) picks the nearest of 61, 244, 488, 977, 1953, 7813, 62500 Hz.
    pub fn new(port: u8, n: u8, tim: u8, ch: u8, _af: u8, freq: i32, line: u16) -> Pwm {
        if freq <= 0 || freq as u32 > board::CLOCK_HZ / 4 {
            fail(E_PWM_FREQ, line);
        }
        Pin::at(port, n).output();
        Pin::at(port, n).low();
        if tim == 0 {
            // D5 (OC0B): Timer0 also makes the millisecond tick, so 1 kHz only
            if freq != 1000 {
                fail(E_PWM_FREQ, line);
            }
            return Pwm { tim: 3, ch, port, n };
        }
        if tim == 1 {
            let ticks = board::CLOCK_HZ / freq as u32;
            let mut cs = 0u8;
            let mut presc = 1u32;
            for (c, p) in [(1u8, 1u32), (2, 8), (3, 64), (4, 256), (5, 1024)] {
                cs = c;
                presc = p;
                if ticks / p <= 65536 {
                    break;
                }
            }
            if ticks / presc > 65536 {
                fail(E_PWM_FREQ, line);
            }
            let top = (ticks / presc - 1) as u16;
            unsafe { T1_TOP = top };
            wr(0x80, (rd(0x80) & 0xF0) | (1 << 1)); // TCCR1A: WGM11 (mode 14, TOP = ICR1)
            wr16(0x87, top); // ICR1
            wr(0x81, (1 << 4) | (1 << 3) | cs); // TCCR1B: WGM13, WGM12, clock
        } else {
            let want = board::CLOCK_HZ / 256 / freq as u32;
            let mut best = (1u8, 1u32);
            for (c, p) in [(1u8, 1u32), (2, 8), (3, 32), (4, 64), (5, 128), (6, 256), (7, 1024)] {
                if p.abs_diff(want) < best.1.abs_diff(want) {
                    best = (c, p);
                }
            }
            wr(0xB0, (rd(0xB0) & 0xF0) | 0b11); // TCCR2A: fast PWM, TOP = 0xFF
            wr(0xB1, best.0); // TCCR2B: clock
        }
        Pwm { tim, ch, port, n }
    }

    pub fn duty(self, pct: i32) {
        self.duty_fine(if pct < 0 { 0 } else if pct > 100 { 10000 } else { pct * 100 });
    }

    /// Duty in hundredths of a percent, 0..10000. 0 disconnects the timer
    /// (fast PWM would still give a one-count pulse) and holds the pin low.
    pub fn duty_fine(self, v: i32) {
        if self.tim == 0 {
            fail(E_UNSET, 0);
        }
        let v = if v < 0 { 0 } else if v > 10000 { 10000 } else { v as u32 };
        // tim 3 = Timer0 channel B (D5)
        let tccra = match self.tim {
            1 => 0x80,
            3 => 0x44,
            _ => 0xB0,
        };
        let com = if self.ch == 0 { 0x80 } else { 0x20 };
        if v == 0 {
            critical(|| set_bits(tccra, com, false));
            Pin::at(self.port, self.n).low();
            return;
        }
        if self.tim == 3 {
            // OCR0B, out of the 250 counts of a period
            let level = (250 * v / 10000).saturating_sub(1).min(249) as u8;
            wr(0x48, level);
        } else if self.tim == 1 {
            let top = unsafe { T1_TOP } as u32;
            let level = ((top + 1) * v / 10000).saturating_sub(1).min(top) as u16;
            wr16(if self.ch == 0 { 0x89 } else { 0x8B }, level);
        } else {
            let level = (256 * v / 10000).saturating_sub(1).min(255) as u8;
            wr(if self.ch == 0 { 0xB3 } else { 0xB4 }, level);
        }
        critical(|| set_bits(tccra, com, true));
    }
}

// ---- I2C (TWI master, polled) ---------------------------------------------

const TWBR: u16 = 0xB8;
const TWSR: u16 = 0xB9;
const TWDR: u16 = 0xBB;
const TWCR: u16 = 0xBC;
const TWINT: u8 = 1 << 7;
const TWEA: u8 = 1 << 6;
const TWSTA: u8 = 1 << 5;
const TWSTO: u8 = 1 << 4;
const TWEN: u8 = 1 << 2;

#[derive(Clone, Copy)]
pub struct I2c {
    on: bool,
}

impl I2c {
    pub const NONE: I2c = I2c { on: false };

    pub fn new(_unit: u8, _sda: (u8, u8), _sda_af: u8, _scl: (u8, u8), _scl_af: u8, freq: i32, line: u16) -> I2c {
        if !(10_000..=400_000).contains(&freq) {
            fail(E_I2C_FREQ, line);
        }
        Pin::at(2, 4).input(1); // A4 SDA, A5 SCL: internal pull-ups
        Pin::at(2, 5).input(1);
        wr(TWSR, 0); // prescaler 1
        let br = (board::CLOCK_HZ / freq as u32).saturating_sub(16) / 2;
        wr(TWBR, br.min(255) as u8);
        wr(TWCR, TWEN);
        I2c { on: true }
    }

    /// Runs one TWI step; the status (or 0 after 10 ms).
    fn step(self, cr: u8) -> u8 {
        if !self.on {
            fail(E_UNSET, 0);
        }
        wr(TWCR, cr | TWINT | TWEN);
        let start = micros_u32();
        while rd(TWCR) & TWINT == 0 {
            if micros_u32().wrapping_sub(start) > 10_000 {
                return 0;
            }
        }
        rd(TWSR) & 0xF8
    }

    fn stop(self) {
        wr(TWCR, TWINT | TWEN | TWSTO);
        let start = micros_u32();
        while rd(TWCR) & TWSTO != 0 && micros_u32().wrapping_sub(start) < 10_000 {}
    }

    fn transfer(self, addr: u8, data: Bytes, n: usize) -> Option<Bytes> {
        let r = (|| {
            if data.len() > 0 || n == 0 {
                if !matches!(self.step(TWSTA), 0x08 | 0x10) {
                    return None;
                }
                wr(TWDR, addr << 1);
                if self.step(0) != 0x18 {
                    return None;
                }
                for &x in data.as_slice() {
                    wr(TWDR, x);
                    if self.step(0) != 0x28 {
                        return None;
                    }
                }
            }
            let mut out = Bytes::EMPTY;
            if n > 0 {
                if !matches!(self.step(TWSTA), 0x08 | 0x10) {
                    return None;
                }
                wr(TWDR, (addr << 1) | 1);
                if self.step(0) != 0x40 {
                    return None;
                }
                out = Bytes::zeros(n as i32, 0);
                for (i, x) in out.as_mut_slice().iter_mut().enumerate() {
                    let last = i + 1 == n;
                    let st = self.step(if last { 0 } else { TWEA });
                    if st != if last { 0x58 } else { 0x50 } {
                        return None;
                    }
                    *x = rd(TWDR);
                }
            }
            Some(out)
        })();
        self.stop();
        r
    }

    /// Writes `data`; true when every byte was acknowledged (no data: whether
    /// a device answers at that address).
    pub fn write(self, addr: i32, data: Bytes, line: u16) -> bool {
        self.transfer(byte(addr, line), data, 0).is_some()
    }

    /// Writes `data` (if any), then reads `n` bytes after a repeated START.
    pub fn write_read(self, addr: i32, data: Bytes, n: i32, line: u16) -> Bytes {
        let a = byte(addr, line);
        let _ = Bytes::zeros(n, line);
        self.transfer(a, data, n as usize).unwrap_or(Bytes::EMPTY)
    }
}

// ---- SPI (master, polled): SCK D13, MOSI D11, MISO D12 ----------------------

#[derive(Clone, Copy)]
pub struct SpiHw {
    on: bool,
}

impl SpiHw {
    pub const NONE: SpiHw = SpiHw { on: false };

    pub fn new(_unit: u8, _af: u8, _sck: (u8, u8), _mosi: (u8, u8), _miso: (u8, u8), _line: u16) -> SpiHw {
        Pin::at(1, 5).output(); // SCK
        Pin::at(1, 3).output(); // MOSI
        Pin::at(1, 4).input(1); // MISO
        // SS (D10) must not be a low input, or the SPI drops out of master mode
        if rd(0x24) & (1 << 2) == 0 {
            Pin::at(1, 2).input(1);
        }
        SpiHw { on: true }
    }
    pub fn unit(&self) -> usize {
        0
    }
    /// DORD sends LSB first.
    pub const LSB_IN_HARDWARE: bool = true;
    /// Clock divider 2..128 (SPR1:0 and SPI2X), mode, bit order; returns the clock.
    pub fn configure(&self, freq: u32, mode: u8, lsb: bool) -> u32 {
        let f = freq.max(1);
        let mut k = 1; // divider = 2^k
        while k < 7 && board::CLOCK_HZ >> k > f {
            k += 1;
        }
        let (spr, x2) = match k {
            1 => (0, true),
            2 => (0, false),
            3 => (1, true),
            4 => (1, false),
            5 => (2, true),
            6 => (2, false),
            _ => (3, false),
        };
        wr(0x4C, (1 << 6) | ((lsb as u8) << 5) | (1 << 4) | ((mode & 3) << 2) | spr); // SPCR: SPE, DORD, MSTR, mode
        wr(0x4D, x2 as u8); // SPSR: SPI2X
        board::CLOCK_HZ >> k
    }
    /// Clocks `buf` out and the answer back in, in place.
    pub fn xfer(&self, buf: &mut [u8]) {
        if !self.on {
            fail(E_UNSET, 0);
        }
        for x in buf {
            wr(0x4E, *x); // SPDR
            while rd(0x4D) & (1 << 7) == 0 {} // SPIF
            *x = rd(0x4E);
        }
    }
}

// ---- reset, watchdog, sleep --------------------------------------------------------

const MCUSR: u16 = 0x54;
const WDTCSR: u16 = 0x60;
const SMCR: u16 = 0x53;

/// MCUSR as Optiboot passes it in r2 (it clears the register itself).
#[no_mangle]
#[link_section = ".noinit"]
static mut __fogu_mcusr: u8 = 0;
/// 0xA5 across a reset the program asked for (RAM keeps it; a watchdog reset is what the AVR has).
#[link_section = ".noinit"]
static mut SOFT_RESET: u8 = 0;
/// The watchdog's prescaler bits while `mcu.watchdog` is on (0xFF: off).
static mut WDT_BITS: u8 = 0xFF;
static mut WDT_FIRED: bool = false;

/// At start-up: the flags (from r2, else the register), then the watchdog off —
/// after a watchdog reset WDE stays set and would reset the chip again in 16 ms.
fn reset_flags_init() {
    unsafe {
        if read_volatile(&raw const __fogu_mcusr) == 0 {
            write_volatile(&raw mut __fogu_mcusr, rd(MCUSR));
        }
    }
    wr(MCUSR, 0);
    wdt_write(0);
}

pub fn reset_reason_bytes() -> &'static [u8] {
    let f = unsafe { read_volatile(&raw const __fogu_mcusr) };
    let soft = unsafe { read_volatile(&raw const SOFT_RESET) } == 0xA5;
    unsafe { write_volatile(&raw mut SOFT_RESET, 0) };
    if f & (1 << 3) != 0 {
        if soft { b"software" } else { b"watchdog" }
    } else if f & (1 << 1) != 0 {
        b"reset-pin"
    } else if f & (1 << 2) != 0 {
        b"brown-out"
    } else if f & 1 != 0 {
        b"power-on"
    } else {
        b"unknown"
    }
}

/// WDTCSR with the timed sequence (interrupts off).
fn wdt_write(v: u8) {
    critical(|| {
        unsafe { core::arch::asm!("wdr") };
        wr(MCUSR, rd(MCUSR) & !(1 << 3));
        wr(WDTCSR, (1 << 4) | (1 << 3)); // WDCE | WDE
        wr(WDTCSR, v);
    });
}

/// Resets the chip through the watchdog (16 ms), marked as a software reset.
pub fn reset_now() -> ! {
    flush();
    unsafe { write_volatile(&raw mut SOFT_RESET, 0xA5) };
    wdt_write(1 << 3); // WDE, 16 ms
    loop {}
}

/// Prescaler bits (WDP3..0 → bits 5, 2..0) for the shortest period ≥ `ms`, and that period.
fn wdt_period(ms: u32) -> (u8, u32) {
    const P: [u32; 10] = [16, 32, 64, 125, 250, 500, 1000, 2000, 4000, 8000];
    let mut k = 0;
    while k < 9 && P[k] < ms {
        k += 1;
    }
    let bits = ((k as u8 & 8) << 2) | (k as u8 & 7);
    (bits, P[k])
}

/// The watchdog in reset mode: 16 ms .. 8 s; returns the period chosen.
pub fn wdt_start(ms: u32) -> u32 {
    let (bits, period) = wdt_period(ms);
    unsafe { write_volatile(&raw mut WDT_BITS, bits) };
    wdt_write((1 << 3) | bits); // WDE
    period
}
pub fn wdt_feed() {
    unsafe { core::arch::asm!("wdr") };
}

/// WDT: the end of a sleep step.
#[no_mangle]
pub unsafe extern "avr-interrupt" fn __vector_6() {
    write_volatile(&raw mut WDT_FIRED, true);
}

/// Power-down for `ms` (the watchdog timer wakes the chip every 16 ms .. 8 s,
/// as many times as needed; `wake`: a pin change ends it early). `millis`
/// moves on by the time slept (the watchdog oscillator is ±10 %). About 6 µA
/// for the chip itself (the Uno board's regulator and USB chip draw more).
pub fn deep_sleep(ms: u32, wake: Pin) {
    flush();
    let mut left = ms.max(1);
    let wdt_bits = unsafe { read_volatile(&raw const WDT_BITS) };
    let mut pc = (0u8, 0u8);
    if wake.port != NO_PORT {
        let k = (wake.port - 1) as u16;
        pc = (rd(0x68), rd(0x6B + k));
        wr(0x6B + k, pc.1 | (1 << wake.n)); // PCMSKk
        wr(0x68, pc.0 | (1 << k)); // PCICR
        unsafe { PC_PREV[k as usize] = rd(0x23 + 3 * k) };
    }
    wr(0x7A, rd(0x7A) & !(1 << 7)); // ADCSRA: ADC off while asleep
    let mut slept = 0u32;
    let level0 = if wake.port != NO_PORT { wake.read() } else { false };
    'steps: while left > 0 {
        let (bits, period) = wdt_period(left.min(8000));
        unsafe { write_volatile(&raw mut WDT_FIRED, false) };
        wdt_write((1 << 6) | bits); // WDIE: interrupt, no reset
        loop {
            wr(SMCR, 0b0101); // power-down, sleep enable
            unsafe { core::arch::asm!("sei", "sleep") };
            wr(SMCR, 1); // back to idle mode for `idle`
            if unsafe { read_volatile(&raw const WDT_FIRED) } {
                slept += period;
                left = left.saturating_sub(period);
                break;
            }
            if wake.port != NO_PORT && wake.read() != level0 {
                break 'steps; // the pin changed
            }
            // another interrupt (the console): sleep on
        }
    }
    wr(0x7A, rd(0x7A) | (1 << 7));
    if wdt_bits != 0xFF {
        wdt_write((1 << 3) | wdt_bits); // the program's watchdog again
    } else {
        wdt_write(0); // off
    }
    if wake.port != NO_PORT {
        let k = (wake.port - 1) as u16;
        wr(0x6B + k, pc.1);
        wr(0x68, pc.0);
    }
    critical(|| unsafe { write_volatile(&raw mut TICKS, read_volatile(&raw const TICKS).wrapping_add(slept)) });
}

// ---- start-up -------------------------------------------------------------

/// Timer and console, then interrupts on, before the program starts.
pub fn init() {
    reset_flags_init();
    timer_init();
    serial_init();
    wr(0x53, 1); // SMCR: sleep enable, idle mode (for `idle`)
    unsafe { core::arch::asm!("sei") };
}

/// Masks interrupts and sends what is queued (runtime errors).
fn irq_off() {
    unsafe { core::arch::asm!("cli") };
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

/// Fogu line of generated line `i` (0-based). `LINE_MAP` lives in flash
/// (`.progmem.data`), read with `lpm`, to keep the 2 KB of RAM free.
fn line_entry(i: usize) -> u16 {
    let p = unsafe { (&raw const crate::LINE_MAP as *const u8).add(2 * i) };
    u16::from_le_bytes([pbyte(p), pbyte(unsafe { p.add(1) })])
}
