// ---- ESP32 part (runtime/esp_32.rs): ADC1 -------------------------------------

use esp_hal::analog::adc::{Adc as HalAdc, AdcConfig, Attenuation};
use esp_hal::peripherals::ADC1;

/// An ADC1 channel: GPIO36, 37, 38, 39, 32, 33, 34, 35 (11 dB attenuation).
#[derive(Clone, Copy)]
pub struct Adc {
    ch: u8,
}

fn adc_convert(ch: u8, low: bool) -> i32 {
    macro_rules! read {
        ($gpio:ident) => {{
            let mut cfg = AdcConfig::new();
            let mut pin = cfg.enable_pin(unsafe { esp_hal::peripherals::$gpio::steal() }, if low { Attenuation::_0dB } else { Attenuation::_11dB });
            let mut adc = HalAdc::new(unsafe { ADC1::steal() }, cfg);
            let v = loop {
                match adc.read_oneshot(&mut pin) {
                    Ok(v) => break v as i32,
                    Err(nb::Error::WouldBlock) => continue,
                    Err(_) => break 0,
                }
            };
            // dropping the driver powers the ADC down for good on this esp-hal: keep it
            core::mem::forget((adc, pin));
            v
        }};
    }
    match ch {
        0 => read!(GPIO36),
        1 => read!(GPIO37),
        2 => read!(GPIO38),
        3 => read!(GPIO39),
        4 => read!(GPIO32),
        5 => read!(GPIO33),
        6 => read!(GPIO34),
        _ => read!(GPIO35),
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
        adc_convert(self.ch, false)
    }
    /// Uncalibrated: about 3.3 V full scale at 11 dB (the ESP32's ADC is not linear near the ends).
    /// `range: "1V"`: 0 dB attenuation (about 0..1 V full scale) instead of 11 dB (0..3.3 V).
    pub fn read_ref(self, low: bool) -> i32 {
        if self.ch == 0xFF {
            fail(E_UNSET, 0);
        }
        adc_convert(self.ch, low)
    }
    pub fn millivolts_ref(self, low: bool) -> i32 {
        if self.ch == 0xFF {
            fail(E_UNSET, 0);
        }
        adc_convert(self.ch, low) * if low { 1100 } else { 3300 } / 4095
    }
    pub fn millivolts(self) -> i32 {
        self.read() * 3300 / 4095
    }
}

/// The ESP32 has no usable temperature sensor (the compiler refuses mcu.temperature()).
pub fn temperature() -> i32 {
    0
}

// no USB console on the ESP32 (USB_CONSOLE is always false)
fn usb_putc(_b: u8) {}
fn usb_getc() -> i32 {
    -1
}
fn usb_available() -> bool {
    false
}
fn usb_flush() {}
fn usb_poll() {}
