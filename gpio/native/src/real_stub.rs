//! The real backend on systems other than Linux: there is no GPIO character
//! device, so every call fails (the mock backend is the default there).

use std::sync::Arc;

use serde_json::Value as J;

use crate::{I2cBus, Line, LineCfg, PinRef, PwmOut, R, SpiDev, io_err};

fn unsupported() -> String {
    io_err!(
        "GPIO needs Linux (the GPIO character device); on {} only the mock backend works: gpio.mock(true) or FOGU_GPIO_MOCK=1",
        std::env::consts::OS
    )
}

pub fn model() -> J {
    J::Null
}

pub fn chips() -> R {
    Err(unsupported())
}

pub fn lines(_chip: Option<&J>) -> R {
    Err(unsupported())
}

pub fn find(_name: &str) -> R {
    Err(unsupported())
}

pub fn open_line(_r: &PinRef, _chip: Option<&J>, _cfg: LineCfg, _consumer: &str) -> Result<Arc<dyn Line>, String> {
    Err(unsupported())
}

pub fn pwm_open(_pin: Option<u32>, _chip: Option<u32>, _channel: Option<u32>) -> Result<Box<dyn PwmOut>, String> {
    Err(unsupported())
}

pub fn i2c_open(_bus: u32) -> Result<Box<dyn I2cBus>, String> {
    Err(unsupported())
}

pub fn spi_open(_bus: u32, _cs: u32) -> Result<Box<dyn SpiDev>, String> {
    Err(unsupported())
}
