// ---- serial console: UART0 (PL011) on GP0/GP1 (runtime/rp2040_uart.rs) ------
// Interrupt driven both ways (UART0_IRQ = 20): putc queues into the ring of
// common.rs, the interrupt keeps the 32-byte hardware FIFO filled.

const UART: u32 = 0x4003_4000;
const DR: u32 = 0x00;
const FR: u32 = 0x18;
const IMSC: u32 = 0x38;
const MIS: u32 = 0x40;
const TXIM: u32 = 1 << 5;
const RXIM: u32 = (1 << 4) | (1 << 6); // RX level and RX timeout
const RESET_UART0: u32 = 1 << 22;

fn console_init() {
    unreset(RESET_UART0);
    // divisor in 1/64ths, rounded as the Pico SDK does
    let div = 8 * board::CLOCK_HZ / board::BAUD;
    wr(UART + 0x24, div >> 7); // IBRD
    wr(UART + 0x28, ((div & 0x7F) + 1) / 2); // FBRD
    wr(UART + 0x2C, (0b11 << 5) | (1 << 4)); // LCR_H: 8 bits, FIFOs on (latches the divisor)
    wr(UART + 0x30, (1 << 9) | (1 << 8) | 1); // CR: RXE | TXE | UARTEN
    wr(UART + 0x34, 0); // IFLS: interrupt at 1/8 full (RX) / 1/8 left (TX)
    wr(UART + IMSC, RXIM);
    let (_, tx) = board::TX;
    let (_, rx) = board::RX;
    Pin::at(0, tx).setup(PAD_BASE, 2); // FUNCSEL = UART
    Pin::at(0, rx).setup(PAD_BASE | (1 << 3), 2); // RX pull-up
    nvic_enable(20);
}

fn putc_direct(b: u8) {
    while rd(UART + FR) & (1 << 5) != 0 {} // TXFF
    wr(UART + DR, b as u32);
}

/// Moves queued bytes into the hardware FIFO; the TX interrupt stays on while bytes wait.
fn uart_fill() {
    while rd(UART + FR) & (1 << 5) == 0 {
        match tx_pop() {
            Some(b) => wr(UART + DR, b as u32),
            None => {
                wr(UART + IMSC, rd(UART + IMSC) & !TXIM);
                return;
            }
        }
    }
    wr(UART + IMSC, rd(UART + IMSC) | TXIM);
}

pub fn putc(b: u8) {
    if tx_push(b) {
        critical(uart_fill);
    } else {
        putc_direct(b);
    }
}

fn console_isr(irqn: i16) {
    if irqn != 20 {
        return;
    }
    let mis = rd(UART + MIS);
    if mis & RXIM != 0 {
        while rd(UART + FR) & (1 << 4) == 0 {
            rx_push(rd(UART + DR) as u8);
        }
    }
    if mis & TXIM != 0 {
        uart_fill();
    }
}

/// Next received byte, or -1 if none is waiting.
pub fn getc() -> i32 {
    rx_pop()
}

pub fn available() -> bool {
    rx_ready()
}

pub fn flush() {
    while !tx_empty() {
        core::hint::spin_loop();
    }
    while rd(UART + FR) & (1 << 3) != 0 {} // BUSY
}

/// Masks interrupts and sends what is queued (runtime errors).
fn irq_off() {
    cortex_m::interrupt::disable();
    tx_sync();
    while let Some(b) = tx_pop() {
        putc_direct(b);
    }
}
