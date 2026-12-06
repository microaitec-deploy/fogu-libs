
// ==== extra UARTs and RS-485 (runtime/uart.rs) ====================================
// `mcu.uart(n, { tx, rx, baud, parity, stopBits, de, turnaround })`: a UART
// other than the console. Receive goes into a ring per unit (NUART units),
// filled by the UART interrupt on the RP2040 and the STM32, from the 128-byte
// hardware FIFO at poll points on the ESP chips, and by a software UART on
// the ATmega328P (bit-banged TX; RX waits for a start bit, so `read` must be
// running when a byte arrives: 9600 baud at most). RS-485: `de` is driven
// high around each transmission (until the last stop bit has left) and low
// `turnaround` µs later; bytes received while it is high are dropped.

const NUART: usize = 2;
const URX: usize = 128;

#[derive(Clone, Copy)]
struct UartState {
    unit: u8,
    tx: (u8, u8),
    rx: (u8, u8),
    baud: u32,
    de: Option<Pin>,
    turnaround: u32,
    slot: u8,
    on: bool,
}
const NO_UART: UartState = UartState { unit: 0, tx: (0, 0), rx: (0, 0), baud: 9600, de: None, turnaround: 0, slot: 0xFF, on: false };
static mut UARTS: [UartState; NUART] = [NO_UART; NUART];
static mut URXBUF: [[u8; URX]; NUART] = [[0; URX]; NUART];
static mut URXHEAD: [u16; NUART] = [0; NUART];
static mut URXTAIL: [u16; NUART] = [0; NUART];
static mut UTX_ACTIVE: [bool; NUART] = [false; NUART];

/// A UART handle (`mcu.uart`); not `Uart`, which is esp-hal's on the ESP chips.
#[derive(Clone, Copy)]
pub struct UartPort(pub u8);

/// Interrupt side: a byte received on slot `i` (dropped while that unit transmits on RS-485).
fn urx_push(i: usize, b: u8) {
    unsafe {
        if UTX_ACTIVE[i] {
            return;
        }
        let head = URXHEAD[i];
        let next = (head + 1) % URX as u16;
        if next != URXTAIL[i] {
            URXBUF[i][head as usize] = b;
            core::ptr::write_volatile(&raw mut URXHEAD[i], next);
        }
        let slot = UARTS[i].slot;
        if slot != 0xFF {
            event(slot);
        }
    }
}

fn urx_pop(i: usize) -> i32 {
    unsafe {
        let tail = URXTAIL[i];
        if tail == core::ptr::read_volatile(&raw const URXHEAD[i]) {
            return -1;
        }
        let b = URXBUF[i][tail as usize];
        core::ptr::write_volatile(&raw mut URXTAIL[i], (tail + 1) % URX as u16);
        b as i32
    }
}

impl UartPort {
    pub const NONE: UartPort = UartPort(0xFF);

    /// Opens unit `unit` (chip numbering) as slot `i`: pins, baud, parity (0 none, 1 even, 2 odd), stop bits.
    pub fn new(i: u8, unit: u8, tx: (u8, u8), rx: (u8, u8), baud: i32, parity: i32, stop: i32, de: Option<Pin>, turnaround: i32, line: u16) -> UartPort {
        if i as usize >= NUART {
            fail(E_NO_UNIT, line);
        }
        if !(300..=2_000_000).contains(&baud) {
            fail(E_UNSET, line);
        }
        unsafe {
            UARTS[i as usize] = UartState { unit, tx, rx, baud: baud as u32, de, turnaround: turnaround.max(0) as u32, slot: 0xFF, on: true };
        }
        if let Some(d) = de {
            d.output();
            d.low();
        }
        hw::init(i as usize, unit, tx, rx, baud as u32, parity as u8, stop as u8);
        UartPort(i)
    }
    fn s(self) -> &'static mut UartState {
        match unsafe { (*(&raw mut UARTS)).get_mut(self.0 as usize) } {
            Some(u) if u.on => u,
            _ => fail(E_UNSET, 0),
        }
    }
    /// Sends what was printed into the call (`print` adds CR LF): RS-485 drives DE meanwhile.
    pub fn send(self, newline: bool) {
        let i = self.0 as usize;
        let mut d = stage_take_uart();
        if newline {
            d.push_crlf();
        }
        let st = *self.s();
        if let Some(de) = st.de {
            unsafe { UTX_ACTIVE[i] = true };
            de.high();
            delay_us(10);
        }
        for &b in d.as_slice() {
            hw::write(i, b);
        }
        if let Some(de) = st.de {
            hw::wait_sent(i);
            delay_us(st.turnaround as i32);
            de.low();
            unsafe { UTX_ACTIVE[i] = false };
        }
    }
    /// Sends raw bytes.
    pub fn write_bytes(self, b: Bytes) {
        let i = self.0 as usize;
        let st = *self.s();
        if let Some(de) = st.de {
            unsafe { UTX_ACTIVE[i] = true };
            de.high();
            delay_us(10);
        }
        for &x in b.as_slice() {
            hw::write(i, x);
        }
        if let Some(de) = st.de {
            hw::wait_sent(i);
            delay_us(st.turnaround as i32);
            de.low();
            unsafe { UTX_ACTIVE[i] = false };
        }
    }
    pub fn read(self) -> i32 {
        let i = self.0 as usize;
        let _ = self.s();
        hw::pump(i);
        urx_pop(i)
    }
    pub fn available(self) -> bool {
        let i = self.0 as usize;
        let _ = self.s();
        hw::pump(i);
        unsafe { URXTAIL[i] != core::ptr::read_volatile(&raw const URXHEAD[i]) }
    }
    /// Everything received so far, up to a `bytes` value.
    pub fn read_bytes(self) -> Bytes {
        let mut b = Bytes::EMPTY;
        while (b.n as usize) < BN {
            let c = self.read();
            if c < 0 {
                break;
            }
            b.d[b.n as usize] = c as u8;
            b.n += 1;
        }
        b
    }
    /// A line (without CR LF), waiting up to `timeout` ms; "" on timeout.
    pub fn read_line(self, timeout: i32) -> Str {
        let mut r = Str::EMPTY;
        let start = millis();
        loop {
            let c = self.read();
            if c < 0 {
                if millis().wrapping_sub(start) >= timeout {
                    return r;
                }
                poll();
                console_poll();
                if crate::TASK_SLOTS > 0 {
                    yield_now();
                }
                continue;
            }
            let c = c as u8;
            if c == b'\n' {
                if r.n > 0 && r.d[r.n as usize - 1] == b'\r' {
                    r.n -= 1;
                }
                return r;
            }
            r.push_lossy(c);
        }
    }
    /// Waits until the last byte has left the shift register.
    pub fn flush(self) {
        let i = self.0 as usize;
        let _ = self.s();
        hw::wait_sent(i);
    }
    pub fn on_receive(self, slot: u8) {
        self.s().slot = slot;
    }
    pub fn baud(self) -> i32 {
        self.s().baud as i32
    }
}

/// At poll points: the ESP FIFOs (and nothing elsewhere).
pub fn uart_poll() {
    unsafe {
        for i in 0..NUART {
            if UARTS[i].on {
                hw::pump(i);
            }
        }
    }
}

/// `mcu.crc16(bytes)`: the Modbus RTU CRC (poly 0xA001 reflected, init 0xFFFF), low byte first on the wire.
pub fn crc16_modbus(b: Bytes) -> i32 {
    let mut crc: u16 = 0xFFFF;
    for &x in b.as_slice() {
        crc ^= x as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xA001 } else { crc >> 1 };
        }
    }
    crc as i32
}

// ---- the data of a send, printed into a buffer -----------------------------------

static mut UART_STAGE: [u8; 256] = [0; 256];
static mut UART_STAGE_N: usize = 0;
static mut UART_PREV_EMIT: Option<fn(u8, u8)> = None;

fn uart_stage_emit(_h: u8, b: u8) {
    unsafe {
        if UART_STAGE_N < 256 {
            UART_STAGE[UART_STAGE_N] = b;
            UART_STAGE_N += 1;
        }
    }
}

pub fn uart_stage_begin() -> Saved {
    unsafe {
        UART_STAGE_N = 0;
        UART_PREV_EMIT = NET_EMIT;
        NET_EMIT = Some(uart_stage_emit);
    }
    sink_net(0)
}

struct UartStaged {
    d: [u8; 256],
    n: usize,
}
impl UartStaged {
    fn as_slice(&self) -> &[u8] {
        &self.d[..self.n]
    }
    fn push_crlf(&mut self) {
        for &c in b"\r\n" {
            if self.n < 256 {
                self.d[self.n] = c;
                self.n += 1;
            }
        }
    }
}

fn stage_take_uart() -> UartStaged {
    unsafe {
        let s = UartStaged { d: UART_STAGE, n: UART_STAGE_N };
        UART_STAGE_N = 0;
        NET_EMIT = UART_PREV_EMIT;
        s
    }
}

// ---- the chips -----------------------------------------------------------------------

/// RP2040: the PL011 units (UART0 0x40034000 when the console is on USB, UART1 0x40038000), interrupt driven.
#[cfg(all(target_arch = "arm", rp2040))]
mod hw {
    use super::*;
    fn base(unit: u8) -> u32 {
        if unit == 0 { 0x4003_4000 } else { 0x4003_8000 }
    }
    pub fn init(i: usize, unit: u8, tx: (u8, u8), rx: (u8, u8), baud: u32, parity: u8, stop: u8) {
        unreset(1 << (22 + unit as u32));
        let u = base(unit);
        let div = 8 * board::CLOCK_HZ / baud;
        wr(u + 0x24, div >> 7);
        wr(u + 0x28, ((div & 0x7F) + 1) / 2);
        let mut lcr = (0b11 << 5) | (1 << 4); // 8 bits, FIFOs
        if parity != 0 {
            lcr |= 1 << 1; // PEN
            if parity == 1 {
                lcr |= 1 << 2; // EPS: even
            }
        }
        if stop == 2 {
            lcr |= 1 << 3;
        }
        wr(u + 0x2C, lcr);
        wr(u + 0x30, (1 << 9) | (1 << 8) | 1);
        wr(u + 0x34, 0);
        wr(u + 0x38, (1 << 4) | (1 << 6)); // RX level and timeout interrupts
        Pin::at(0, tx.1).setup(PAD_BASE, 2);
        Pin::at(0, rx.1).setup(PAD_BASE | (1 << 3), 2);
        nvic_enable(20 + unit as u32);
        let _ = i;
    }
    pub fn write(i: usize, b: u8) {
        let u = base(unsafe { UARTS[i].unit });
        while rd(u + 0x18) & (1 << 5) != 0 {} // TXFF
        wr(u + 0x00, b as u32);
    }
    pub fn wait_sent(i: usize) {
        let u = base(unsafe { UARTS[i].unit });
        while rd(u + 0x18) & (1 << 3) != 0 {} // BUSY
    }
    pub fn pump(_i: usize) {}
    /// From the chip's interrupt dispatcher (IRQ 20 / 21).
    pub fn isr(irqn: i16) {
        let unit = (irqn - 20) as u8;
        unsafe {
            for i in 0..NUART {
                if UARTS[i].on && UARTS[i].unit == unit {
                    let u = base(unit);
                    while rd(u + 0x18) & (1 << 4) == 0 {
                        urx_push(i, rd(u + 0x00) as u8);
                    }
                    wr(u + 0x44, (1 << 4) | (1 << 6)); // ICR
                }
            }
        }
    }
}

/// STM32: USART1 / 2 / 3 / 6 by their base addresses, interrupt driven.
#[cfg(all(target_arch = "arm", not(rp2040)))]
mod hw {
    use super::*;
    fn base(unit: u8) -> u32 {
        match unit {
            1 => 0x4001_1000 + if board::F4 { 0 } else { 0x2800 },
            2 => 0x4000_4400,
            3 => 0x4000_4800,
            _ => 0x4001_1400, // USART6 (F4)
        }
    }
    pub fn irq(unit: u8) -> u16 {
        match unit {
            1 => 37,
            2 => 38,
            3 => 39,
            _ => 71,
        }
    }
    pub fn init(_i: usize, unit: u8, tx: (u8, u8), rx: (u8, u8), baud: u32, parity: u8, stop: u8) {
        gpio_clock_on(tx.0);
        gpio_clock_on(rx.0);
        let pclk = match unit {
            2 | 3 => {
                apb1_on(if unit == 2 { 17 } else { 18 });
                pclk1()
            }
            1 => {
                apb2_on(if board::F4 { 4 } else { 14 });
                hclk()
            }
            _ => {
                apb2_on(5);
                hclk()
            }
        };
        let (t, r) = (Pin::at(tx.0, tx.1), Pin::at(rx.0, rx.1));
        if board::F4 {
            let af = if unit == 6 { 8 } else { 7 };
            t.f4_af(af, false, 0);
            r.f4_af(af, false, 1);
        } else {
            t.f1_config(0b1011);
            r.f1_config(0b0100);
        }
        let u = base(unit);
        wr(u + 0x08, (pclk + baud / 2) / baud); // BRR
        let mut cr1 = (1 << 13) | (1 << 3) | (1 << 2) | (1 << 5); // UE TE RE RXNEIE
        if parity != 0 {
            cr1 |= (1 << 10) | (1 << 12); // PCE, M = 9 bits (8 data + parity)
            if parity == 2 {
                cr1 |= 1 << 9; // odd
            }
        }
        wr(u + 0x10, if stop == 2 { 0b10 << 12 } else { 0 }); // CR2: stop bits
        wr(u + 0x0C, cr1);
        nvic_enable(irq(unit));
    }
    pub fn write(i: usize, b: u8) {
        let u = base(unsafe { UARTS[i].unit });
        while rd(u + 0x00) & (1 << 7) == 0 {} // TXE
        wr(u + 0x04, b as u32);
    }
    pub fn wait_sent(i: usize) {
        let u = base(unsafe { UARTS[i].unit });
        while rd(u + 0x00) & (1 << 6) == 0 {} // TC
    }
    pub fn pump(_i: usize) {}
    pub fn isr(irqn: i16) {
        unsafe {
            for i in 0..NUART {
                if UARTS[i].on && irq(UARTS[i].unit) == irqn as u16 {
                    let u = base(UARTS[i].unit);
                    if rd(u + 0x00) & ((1 << 5) | (1 << 3)) != 0 {
                        urx_push(i, (rd(u + 0x04) & 0xFF) as u8);
                    }
                }
            }
        }
    }
}

/// ESP32 / ESP32-C3: esp-hal's UART1 (and UART2 on the ESP32), polled from its 128-byte FIFO.
#[cfg(any(target_arch = "riscv32", target_arch = "xtensa"))]
mod hw {
    use super::*;
    use esp_hal::uart::{Config, Parity, StopBits, Uart as HalUart};
    static mut HU: [Option<HalUart<'static, Blocking>>; NUART] = [None, None];
    pub fn init(i: usize, unit: u8, tx: (u8, u8), rx: (u8, u8), baud: u32, parity: u8, stop: u8) {
        let cfg = Config::default()
            .with_baudrate(baud)
            .with_parity(match parity {
                1 => Parity::Even,
                2 => Parity::Odd,
                _ => Parity::None,
            })
            .with_stop_bits(if stop == 2 { StopBits::_2 } else { StopBits::_1 });
        let u = unsafe {
            match unit {
                2 => {
                    #[cfg(target_arch = "xtensa")]
                    {
                        HalUart::new(esp_hal::peripherals::UART2::steal(), cfg)
                    }
                    #[cfg(not(target_arch = "xtensa"))]
                    {
                        HalUart::new(esp_hal::peripherals::UART1::steal(), cfg)
                    }
                }
                _ => HalUart::new(esp_hal::peripherals::UART1::steal(), cfg),
            }
        };
        if let Ok(u) = u {
            let u = u.with_tx(unsafe { AnyPin::steal(tx.1) }).with_rx(unsafe { AnyPin::steal(rx.1) });
            unsafe { (*(&raw mut HU))[i] = Some(u) };
        }
    }
    fn hu(i: usize) -> Option<&'static mut HalUart<'static, Blocking>> {
        unsafe { (*(&raw mut HU))[i].as_mut() }
    }
    pub fn write(i: usize, b: u8) {
        if let Some(u) = hu(i) {
            loop {
                match u.write(&[b]) {
                    Ok(0) => continue,
                    _ => break,
                }
            }
        }
    }
    pub fn wait_sent(i: usize) {
        if let Some(u) = hu(i) {
            let _ = u.flush();
        }
    }
    /// Moves what the FIFO holds into the ring.
    pub fn pump(i: usize) {
        if let Some(u) = hu(i) {
            while u.read_ready() {
                let mut b = [0u8; 1];
                match u.read(&mut b) {
                    Ok(1) => urx_push(i, b[0]),
                    _ => break,
                }
            }
        }
    }
    pub fn isr(_irqn: i16) {}
}

/// ATmega328P: a software UART on any two pins. TX is bit-banged with
/// interrupts off for the frame (about 1 ms at 9600 baud, so `millis` may
/// lose a tick per byte); RX waits up to 2 ms for a start bit when `read`
/// is called and samples the frame in the middle of each bit. Bit times are
/// counted in CPU cycles (4 per loop turn), not with `micros`.
#[cfg(target_arch = "avr")]
mod hw {
    use super::*;
    /// Loop turns per bit (4 cycles each at 16 MHz): 4_000_000 / baud.
    static mut BIT_TURNS: [u16; NUART] = [417; NUART];
    pub fn init(i: usize, _unit: u8, tx: (u8, u8), rx: (u8, u8), baud: u32, _parity: u8, _stop: u8) {
        unsafe { BIT_TURNS[i] = (4_000_000 / baud.clamp(300, 9600)) as u16 };
        let t = Pin::at(tx.0, tx.1);
        t.input(1); // PORT bit first (the pull-up), then DDR: the line goes straight to its idle high
        t.output();
        Pin::at(rx.0, rx.1).input(1);
    }
    /// Waits `n` turns of a 4-cycle loop (sbiw 2 + brne 2).
    #[inline(always)]
    fn spin(n: u16) {
        unsafe {
            core::arch::asm!(
                "1:",
                "sbiw {0}, 1",
                "brne 1b",
                inout(reg_iw) n => _,
                options(nomem, nostack)
            );
        }
    }
    pub fn write(i: usize, b: u8) {
        let (st, bit) = unsafe { (UARTS[i], BIT_TURNS[i]) };
        // PORTx and the pin's mask, resolved once: the bit loop must not drift
        let (port, mask) = (Pin::at(st.tx.0, st.tx.1).base() + 2, 1u8 << st.tx.1);
        let mut b = b;
        critical(|| {
            wr(port, rd(port) & !mask); // start
            spin(bit);
            for _ in 0..8 {
                let v = rd(port);
                wr(port, if b & 1 != 0 { v | mask } else { v & !mask }); // LSB first
                b >>= 1;
                spin(bit);
            }
            wr(port, rd(port) | mask); // stop
            spin(bit);
        });
    }
    pub fn wait_sent(_i: usize) {}
    /// Waits up to 2 ms for a start bit (a falling edge: the line must be seen
    /// high first, so bit 7 of the byte before is never taken for a start bit),
    /// then samples a frame in the middle of each bit.
    pub fn pump(i: usize) {
        let (st, bit) = unsafe { (UARTS[i], BIT_TURNS[i]) };
        let (pin, mask) = (Pin::at(st.rx.0, st.rx.1).base(), 1u8 << st.rx.1);
        let t0 = micros_u32();
        let mut idle = rd(pin) & mask != 0;
        loop {
            let now = rd(pin) & mask != 0;
            if idle && !now {
                break;
            }
            idle = now;
            if micros_u32().wrapping_sub(t0) > 2000 {
                return;
            }
        }
        // The start bit is seen late by up to an interrupt's length (the console
        // interrupt is 0.1..0.3 bit at 9600 baud), never early: sampling 1.25 bits
        // after seeing it lands in the middle of each bit. It ends in bit 7 (the stop
        // bit is not sampled): over a bit time remains to get back here before a
        // back-to-back next byte.
        let byte = critical(|| {
            spin(bit + bit / 4);
            let mut v = 0u8;
            for k in 0..8 {
                if k > 0 {
                    spin(bit);
                }
                v >>= 1; // LSB first: bit k lands in bit 7 and moves down
                if rd(pin) & mask != 0 {
                    v |= 0x80;
                }
            }
            v
        });
        urx_push(i, byte);
    }
    pub fn isr(_irqn: i16) {}
}

/// From the chip's interrupt dispatcher.
pub fn uart_isr_hook(irqn: i16) {
    hw::isr(irqn);
}
