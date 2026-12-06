// ---- ESP32-C3 part (runtime/esp_c3.rs): ADC1, temperature sensor, USB console ----

use esp_hal::analog::adc::{Adc as HalAdc, AdcCalCurve, AdcConfig, Attenuation};
use esp_hal::peripherals::ADC1;

/// An ADC1 channel: GPIO0..4 (11 dB attenuation: 0..about 2.5 V).
#[derive(Clone, Copy)]
pub struct Adc {
    ch: u8,
}

/// One conversion on GPIO`ch`: (raw, millivolts from the chip's calibration curve).
fn adc_convert(ch: u8, low: bool) -> (i32, i32) {
    macro_rules! read {
        ($gpio:ident) => {{
            let mut cfg = AdcConfig::new();
            let mut raw_pin = cfg.enable_pin(unsafe { esp_hal::peripherals::$gpio::steal() }, if low { Attenuation::_0dB } else { Attenuation::_11dB });
            let mut adc = HalAdc::new(unsafe { ADC1::steal() }, cfg);
            let raw = loop {
                match adc.read_oneshot(&mut raw_pin) {
                    Ok(v) => break v as i32,
                    Err(nb::Error::WouldBlock) => continue,
                    Err(_) => break 0,
                }
            };
            // dropping the driver powers the ADC down for good on this esp-hal: keep it
            core::mem::forget((adc, raw_pin));
            let mut cfg = AdcConfig::new();
            let mut cal_pin = cfg.enable_pin_with_cal::<_, AdcCalCurve<ADC1>>(unsafe { esp_hal::peripherals::$gpio::steal() }, if low { Attenuation::_0dB } else { Attenuation::_11dB });
            let mut adc = HalAdc::new(unsafe { ADC1::steal() }, cfg);
            let mv = loop {
                match adc.read_oneshot(&mut cal_pin) {
                    Ok(v) => break v as i32,
                    Err(nb::Error::WouldBlock) => continue,
                    Err(_) => break 0,
                }
            };
            core::mem::forget((adc, cal_pin));
            (raw, mv)
        }};
    }
    match ch {
        0 => read!(GPIO0),
        1 => read!(GPIO1),
        2 => read!(GPIO2),
        3 => read!(GPIO3),
        _ => read!(GPIO4),
    }
}

/// Bits of a raw reading.
pub const ADC_BITS: u32 = 12;

impl Adc {
    pub const NONE: Adc = Adc { ch: 0xFF };

    pub fn new(ch: u8, _port: u8, _n: u8) -> Adc {
        Adc { ch }
    }
    /// Raw 12-bit value, 0..4095.
    pub fn read(self) -> i32 {
        if self.ch == 0xFF {
            fail(E_UNSET, 0);
        }
        adc_convert(self.ch, false).0
    }
    /// Millivolts, from the factory calibration (curve fitting).
    /// `range: "1V"`: 0 dB attenuation (about 0..1 V full scale) instead of 11 dB (0..3.3 V).
    pub fn read_ref(self, low: bool) -> i32 {
        if self.ch == 0xFF {
            fail(E_UNSET, 0);
        }
        adc_convert(self.ch, low).0
    }
    pub fn millivolts_ref(self, low: bool) -> i32 {
        if self.ch == 0xFF {
            fail(E_UNSET, 0);
        }
        adc_convert(self.ch, low).1
    }
    pub fn millivolts(self) -> i32 {
        if self.ch == 0xFF {
            fail(E_UNSET, 0);
        }
        adc_convert(self.ch, false).1
    }
}

/// Chip temperature in °C (the C3's temperature sensor).
pub fn temperature() -> i32 {
    use esp_hal::tsens::{Config, TemperatureSensor};
    match TemperatureSensor::new(unsafe { esp_hal::peripherals::TSENS::steal() }, Config::default()) {
        Ok(t) => {
            delay_us(300);
            t.get_temperature().to_celsius() as i32
        }
        Err(_) => 0,
    }
}

// The USB-Serial-JTAG console (boards without a USB-serial chip, e.g. the C3
// SuperMini): its 64-byte FIFOs through the registers. What the FIFO cannot
// take waits in the console queue (--tx-queue, 256 bytes by default), which
// putc, delay and poll drain while a host reads; when the queue is full
// because nobody reads, the oldest bytes are dropped instead of blocking the
// program. So the last lines printed before a terminal opened are not lost.

const USJ: u32 = 0x6004_3000;
const USJ_EP1: u32 = USJ;
const USJ_CONF: u32 = USJ + 0x04;
const WR_DONE: u32 = 1 << 0;
const IN_FREE: u32 = 1 << 1;
const OUT_AVAIL: u32 = 1 << 2;

/// Moves queued bytes into the FIFO while it has room; true when the queue is empty.
fn usb_drain() -> bool {
    let mut sent = false;
    while rd(USJ_CONF) & IN_FREE != 0 {
        match tx_pop() {
            Some(b) => {
                wr(USJ_EP1, b as u32);
                sent = true;
            }
            None => break,
        }
    }
    if sent {
        wr(USJ_CONF, WR_DONE);
    }
    tx_empty()
}

fn usb_putc(b: u8) {
    if usb_drain() && rd(USJ_CONF) & IN_FREE != 0 {
        wr(USJ_EP1, b as u32);
        if b == b'\n' {
            wr(USJ_CONF, WR_DONE);
        }
        return;
    }
    if !tx_try_push(b) {
        let _ = tx_pop(); // nobody reads: drop the oldest byte
        let _ = tx_try_push(b);
    }
}

fn usb_getc() -> i32 {
    usb_drain();
    wr(USJ_CONF, WR_DONE); // a program waiting for input sees its prompt
    if rd(USJ_CONF) & OUT_AVAIL != 0 { (rd(USJ_EP1) & 0xFF) as i32 } else { -1 }
}

fn usb_available() -> bool {
    usb_drain();
    wr(USJ_CONF, WR_DONE);
    rd(USJ_CONF) & OUT_AVAIL != 0
}

/// Waits up to 50 ms for the queue to go out (a host may not be reading).
fn usb_flush() {
    let start = micros_u32();
    while !usb_drain() && micros_u32().wrapping_sub(start) < 50_000 {}
    wr(USJ_CONF, WR_DONE);
}

fn usb_poll() {
    usb_drain();
}
