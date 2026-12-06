//! Which pins reach which peripheral, per chip: ADC channels, PWM (timer
//! channels), I2C and SPI units. The compiler resolves every pin at compile
//! time, so a pin without the peripheral is an error with the list of pins
//! that do have it; the runtime only receives numbers.

use crate::chips::{Board, Chip, Family};

/// A pin as `Pin::at` takes it: (port, number).
pub type P = (u8, u8);

/// Port value of "no pin" (internal ADC channels).
pub const NO_PORT: u8 = 0xFF;

fn stm32_name((port, n): P) -> String {
    format!("P{}{}", (b'A' + port) as char, n)
}

/// How a pin is called in messages, per family.
pub fn pin_name(chip: &Chip, p: P) -> String {
    match chip.family {
        Family::F1 | Family::F4 => stm32_name(p),
        Family::Rp2040 => format!("GP{}", p.1),
        Family::Avr => match p {
            (3, n) => format!("D{}", n),
            (1, n) => format!("D{}", n + 8),
            (2, n) => format!("A{}", n),
            _ => format!("P?{}", p.1),
        },
        Family::Esp32c3 | Family::Esp32 => format!("GPIO{}", p.1),
    }
}

fn list(chip: &Chip, pins: impl IntoIterator<Item = P>) -> String {
    pins.into_iter().map(|p| pin_name(chip, p)).collect::<Vec<_>>().join(", ")
}

// ---- ADC ----------------------------------------------------------------------

/// An ADC input: the pin (port `NO_PORT` for an internal channel) and the channel number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdcMap {
    pub pin: P,
    pub ch: u8,
}

/// Internal ADC channels by name: "temp" (temperature sensor), "vref" (internal reference).
pub fn adc_internal(chip: &Chip, name: &str) -> Option<Result<AdcMap, String>> {
    let n = name.trim().to_ascii_lowercase();
    let what = match n.as_str() {
        "temp" | "temperature" => "temp",
        "vref" | "vrefint" | "bandgap" => "vref",
        _ => return None,
    };
    let ch = match (chip.family, what) {
        (Family::F4, "temp") => Some(18), // F401/F411: ADC1_IN18
        (Family::F1, "temp") => Some(16),
        (Family::F1 | Family::F4, "vref") => Some(17),
        (Family::Rp2040, "temp") => Some(4),
        (Family::Avr, "temp") => Some(8),
        (Family::Avr, "vref") => Some(14), // 1.1 V bandgap
        _ => None,
    };
    Some(match ch {
        Some(ch) => Ok(AdcMap { pin: (NO_PORT, 0), ch }),
        None => Err(format!("the {} has no internal '{}' ADC channel in this runtime", chip.display_name(), what)),
    })
}

fn adc_pins(chip: &Chip) -> Vec<(P, u8)> {
    match chip.family {
        Family::F1 | Family::F4 => {
            let mut v: Vec<(P, u8)> = (0..8).map(|i| ((0, i), i)).collect();
            v.push(((1, 0), 8));
            v.push(((1, 1), 9));
            if chip.ports.contains('C') {
                v.extend((0..6).map(|i| ((2, i), 10 + i)));
            }
            v
        }
        Family::Rp2040 => (0..4).map(|i| ((0, 26 + i), i)).collect(),
        Family::Avr => (0..6).map(|i| ((2, i), i)).collect(),
        Family::Esp32c3 => (0..5).map(|i| ((0, i), i)).collect(),
        Family::Esp32 => vec![((0, 36), 0), ((0, 37), 1), ((0, 38), 2), ((0, 39), 3), ((0, 32), 4), ((0, 33), 5), ((0, 34), 6), ((0, 35), 7)],
    }
}

/// The ADC channel of a pin.
/// `"analog0"`, `"analog1"`, …: the chip's analog inputs in table order (a
/// board may put another pin first: the CYD's light sensor).
pub fn adc_nth(chip: &Chip, board: &crate::chips::Board, name: &str) -> Option<Result<AdcMap, String>> {
    let n: usize = name.strip_prefix("analog")?.parse().ok()?;
    if n == 0 && !board.analog.is_empty() {
        let p = match crate::chips::resolve_pin(chip, board.analog) {
            Ok(p) => p,
            Err(e) => return Some(Err(e)),
        };
        return Some(adc(chip, p));
    }
    let pins = adc_pins(chip);
    Some(match pins.get(n) {
        Some((p, ch)) => Ok(AdcMap { pin: *p, ch: *ch }),
        None => Err(format!("the {} has {} analog inputs (analog0..analog{})", chip.display_name(), pins.len(), pins.len().saturating_sub(1))),
    })
}

pub fn adc(chip: &Chip, pin: P) -> Result<AdcMap, String> {
    let pins = adc_pins(chip);
    match pins.iter().find(|(p, _)| *p == pin) {
        Some((p, ch)) => Ok(AdcMap { pin: *p, ch: *ch }),
        None => Err(format!(
            "{} is not an analog input of the {} (ADC pins: {}{})",
            pin_name(chip, pin),
            chip.display_name(),
            list(chip, pins.iter().map(|x| x.0)),
            match chip.family {
                Family::Avr => ", \"A6\", \"A7\" (Nano)",
                Family::Esp32 => "; ADC2 is not supported",
                Family::Esp32c3 => "; ADC2 (GPIO5) is not supported",
                _ => "",
            }
        )),
    }
}

/// `mcu.adc("A6")` on a Nano: analog-only pins that are no GPIO.
pub fn adc_analog_only(chip: &Chip, name: &str) -> Option<AdcMap> {
    if chip.family != Family::Avr {
        return None;
    }
    match name.trim().to_ascii_uppercase().as_str() {
        "A6" | "ADC6" => Some(AdcMap { pin: (NO_PORT, 0), ch: 6 }),
        "A7" | "ADC7" => Some(AdcMap { pin: (NO_PORT, 0), ch: 7 }),
        _ => None,
    }
}

// ---- PWM ----------------------------------------------------------------------

/// A PWM output: STM32 timer 1..4 + channel 1..4 + alternate function; RP2040
/// slice + channel (0 = A, 1 = B); AVR timer 1/2 + channel (0 = A, 1 = B);
/// ESP: unit/ch 0 (a LEDC channel is taken at run time).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PwmMap {
    pub unit: u8,
    pub ch: u8,
    pub af: u8,
}

fn stm32_pwm_table(f4: bool) -> Vec<(P, u8, u8, u8)> {
    const A: u8 = 0;
    const B: u8 = 1;
    const C: u8 = 2;
    let mut v = vec![
        // TIM1
        ((A, 8), 1, 1, 1),
        ((A, 9), 1, 2, 1),
        ((A, 10), 1, 3, 1),
        ((A, 11), 1, 4, 1),
        // TIM2
        ((A, 0), 2, 1, 1),
        ((A, 1), 2, 2, 1),
        ((A, 2), 2, 3, 1),
        ((A, 3), 2, 4, 1),
        // TIM3
        ((A, 6), 3, 1, 2),
        ((A, 7), 3, 2, 2),
        ((B, 0), 3, 3, 2),
        ((B, 1), 3, 4, 2),
        // TIM4
        ((B, 6), 4, 1, 2),
        ((B, 7), 4, 2, 2),
        ((B, 8), 4, 3, 2),
        ((B, 9), 4, 4, 2),
    ];
    if f4 {
        // the F4 can route these through its alternate-function multiplexer
        v.extend([
            ((A, 5), 2, 1, 1),
            ((A, 15), 2, 1, 1),
            ((B, 3), 2, 2, 1),
            ((B, 10), 2, 3, 1),
            ((B, 4), 3, 1, 2),
            ((B, 5), 3, 2, 2),
            ((C, 6), 3, 1, 2),
            ((C, 7), 3, 2, 2),
            ((C, 8), 3, 3, 2),
            ((C, 9), 3, 4, 2),
        ]);
    }
    v
}

pub fn pwm(chip: &Chip, pin: P) -> Result<PwmMap, String> {
    match chip.family {
        Family::F1 | Family::F4 => {
            let t = stm32_pwm_table(chip.family == Family::F4);
            match t.iter().find(|(p, ..)| *p == pin) {
                Some(&(_, unit, ch, af)) => Ok(PwmMap { unit, ch, af }),
                None => Err(format!(
                    "{} has no timer output on the {} (PWM pins: {})",
                    pin_name(chip, pin),
                    chip.display_name(),
                    list(chip, t.iter().filter(|(p, ..)| chip.ports.contains((b'A' + p.0) as char)).map(|x| x.0))
                )),
            }
        }
        Family::Rp2040 => Ok(PwmMap { unit: (pin.1 >> 1) & 7, ch: pin.1 & 1, af: 4 }),
        Family::Avr => match pin {
            (1, 1) => Ok(PwmMap { unit: 1, ch: 0, af: 0 }), // D9  OC1A
            (1, 2) => Ok(PwmMap { unit: 1, ch: 1, af: 0 }), // D10 OC1B
            (1, 3) => Ok(PwmMap { unit: 2, ch: 0, af: 0 }), // D11 OC2A
            (3, 3) => Ok(PwmMap { unit: 2, ch: 1, af: 0 }), // D3  OC2B
            (3, 5) => Ok(PwmMap { unit: 0, ch: 1, af: 0 }), // D5  OC0B: 1 kHz only (Timer0 is also the clock)
            (3, 6) => Err(format!(
                "{}: OC0A is Timer0's TOP, which makes the runtime's millisecond tick; PWM pins: D3, D5 (1 kHz), D9, D10, D11",
                pin_name(chip, pin)
            )),
            _ => Err(format!("{} has no PWM on the ATmega328P (PWM pins: D3, D5 (1 kHz), D9, D10, D11)", pin_name(chip, pin))),
        },
        Family::Esp32c3 | Family::Esp32 => {
            if chip.family == Family::Esp32 && pin.1 >= 34 {
                return Err(format!("{} is input only", pin_name(chip, pin)));
            }
            Ok(PwmMap { unit: 0, ch: 0, af: 0 })
        }
    }
}

// ---- I2C ----------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct I2cMap {
    pub unit: u8,
    pub sda: P,
    pub sda_af: u8,
    pub scl: P,
    pub scl_af: u8,
}

/// (unit, role 'd' = SDA / 'c' = SCL, pin, alternate function) for the STM32.
fn stm32_i2c_table(f4: bool) -> Vec<(u8, char, P, u8)> {
    if f4 {
        vec![
            (1, 'c', (1, 6), 4),
            (1, 'd', (1, 7), 4),
            (1, 'c', (1, 8), 4),
            (1, 'd', (1, 9), 4),
            (2, 'c', (1, 10), 4),
            (2, 'd', (1, 3), 9),
            (2, 'd', (1, 11), 4),
            (3, 'c', (0, 8), 4),
            (3, 'd', (2, 9), 4),
            (3, 'd', (1, 4), 9),
        ]
    } else {
        // F1: I2C1 on PB6/PB7, or PB8/PB9 with the AFIO remap (both pins move)
        vec![(1, 'c', (1, 6), 0), (1, 'd', (1, 7), 0), (1, 'c', (1, 8), 1), (1, 'd', (1, 9), 1), (2, 'c', (1, 10), 0), (2, 'd', (1, 11), 0)]
    }
}

pub fn i2c(chip: &Chip, sda: P, scl: P) -> Result<I2cMap, String> {
    let bad = |what: &str| {
        Err(format!(
            "SDA {} / SCL {} is not an I2C pin pair of the {} ({})",
            pin_name(chip, sda),
            pin_name(chip, scl),
            chip.display_name(),
            what
        ))
    };
    match chip.family {
        Family::F1 | Family::F4 => {
            let t = stm32_i2c_table(chip.family == Family::F4);
            for unit in 1..=3u8 {
                let d = t.iter().find(|(u, r, p, _)| *u == unit && *r == 'd' && *p == sda);
                let c = t.iter().find(|(u, r, p, _)| *u == unit && *r == 'c' && *p == scl);
                if let (Some(d), Some(c)) = (d, c) {
                    if chip.family == Family::F1 && d.3 != c.3 {
                        return bad("on the F1, I2C1 is PB7/PB6 or PB9/PB8");
                    }
                    return Ok(I2cMap { unit, sda, sda_af: d.3, scl, scl_af: c.3 });
                }
            }
            let pairs = if chip.family == Family::F4 {
                "I2C1 SDA PB7/PB9 + SCL PB6/PB8, I2C2 SDA PB3/PB11 + SCL PB10, I2C3 SDA PC9/PB4 + SCL PA8"
            } else {
                "I2C1 SDA PB7 + SCL PB6 (or PB9 + PB8), I2C2 SDA PB11 + SCL PB10"
            };
            bad(pairs)
        }
        Family::Rp2040 => {
            let (du, cu) = ((sda.1 >> 1) & 1, (scl.1 >> 1) & 1);
            if sda.1 % 2 != 0 || scl.1 % 2 != 1 || du != cu || sda.1 > 27 || scl.1 > 27 {
                return bad("SDA is an even GPIO, SCL an odd one of the same unit: I2C0 GP0/1, GP4/5, GP8/9, GP12/13, GP16/17, GP20/21; I2C1 GP2/3, GP6/7, GP10/11, GP14/15, GP18/19, GP26/27");
            }
            Ok(I2cMap { unit: du, sda, sda_af: 3, scl, scl_af: 3 })
        }
        Family::Avr => {
            if sda != (2, 4) || scl != (2, 5) {
                return bad("the ATmega328P has one I2C (TWI): SDA A4, SCL A5");
            }
            Ok(I2cMap { unit: 0, sda, sda_af: 0, scl, scl_af: 0 })
        }
        Family::Esp32c3 | Family::Esp32 => {
            if sda == scl {
                return bad("two different pins are needed");
            }
            Ok(I2cMap { unit: 0, sda, sda_af: 0, scl, scl_af: 0 })
        }
    }
}

// ---- SPI ----------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpiMap {
    pub unit: u8,
    pub af: u8,
    pub sck: P,
    pub mosi: P,
    pub miso: P,
}

/// (unit, af, SCK pins, MOSI pins, MISO pins) for the STM32.
fn stm32_spi_table(f4: bool) -> Vec<(u8, u8, Vec<P>, Vec<P>, Vec<P>)> {
    if f4 {
        vec![
            (1, 5, vec![(0, 5), (1, 3)], vec![(0, 7), (1, 5)], vec![(0, 6), (1, 4)]),
            (2, 5, vec![(1, 13), (1, 10)], vec![(1, 15), (2, 3)], vec![(1, 14), (2, 2)]),
            (3, 6, vec![(2, 10), (1, 3)], vec![(2, 12), (1, 5)], vec![(2, 11), (1, 4)]),
        ]
    } else {
        vec![(1, 0, vec![(0, 5)], vec![(0, 7)], vec![(0, 6)]), (2, 0, vec![(1, 13)], vec![(1, 15)], vec![(1, 14)])]
    }
}

pub fn spi(chip: &Chip, sck: P, mosi: P, miso: P) -> Result<SpiMap, String> {
    let bad = |what: &str| {
        Err(format!(
            "SCK {} / MOSI {} / MISO {} are not the pins of one SPI unit of the {} ({})",
            pin_name(chip, sck),
            pin_name(chip, mosi),
            pin_name(chip, miso),
            chip.display_name(),
            what
        ))
    };
    match chip.family {
        Family::F1 | Family::F4 => {
            for (unit, af, k, o, i) in stm32_spi_table(chip.family == Family::F4) {
                if k.contains(&sck) && o.contains(&mosi) && i.contains(&miso) {
                    return Ok(SpiMap { unit, af, sck, mosi, miso });
                }
            }
            bad(if chip.family == Family::F4 {
                "SPI1 PA5/PA7/PA6 or PB3/PB5/PB4, SPI2 PB13/PB15/PB14, SPI3 PC10/PC12/PC11"
            } else {
                "SPI1 PA5/PA7/PA6, SPI2 PB13/PB15/PB14"
            })
        }
        Family::Rp2040 => {
            let unit = |p: P| (p.1 >> 3) & 1;
            let role = |p: P| p.1 & 3;
            if role(sck) != 2 || role(mosi) != 3 || role(miso) != 0 || unit(sck) != unit(mosi) || unit(sck) != unit(miso) || sck.1 > 27 {
                return bad("SPI0 SCK GP2/6/18/22, MOSI GP3/7/19/23, MISO GP0/4/16/20; SPI1 SCK GP10/14/26, MOSI GP11/15/27, MISO GP8/12");
            }
            Ok(SpiMap { unit: unit(sck), af: 1, sck, mosi, miso })
        }
        Family::Avr => {
            if sck != (1, 5) || mosi != (1, 3) || miso != (1, 4) {
                return bad("the ATmega328P's SPI is SCK D13, MOSI D11, MISO D12");
            }
            Ok(SpiMap { unit: 0, af: 0, sck, mosi, miso })
        }
        Family::Esp32c3 | Family::Esp32 => Ok(SpiMap { unit: 0, af: 0, sck, mosi, miso }),
    }
}

// ---- board defaults -----------------------------------------------------------

/// Default I2C pins of a board: (SDA, SCL).
pub fn default_i2c(board: &Board) -> (&'static str, &'static str) {
    board.i2c
}

/// Default SPI pins of a board: (SCK, MOSI, MISO).
pub fn default_spi(board: &Board) -> (&'static str, &'static str, &'static str) {
    board.spi
}

// ---- UART (beyond the console) --------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UartMap {
    /// The chip's unit number (STM32 USARTn, RP2040 UARTn, ESP UARTn; 0 = the software UART of the ATmega328P).
    pub unit: u8,
    pub tx: P,
    pub rx: P,
}

/// The UART units a board offers to `mcu.uart` (unit, TX pins, RX pins); the
/// console's unit is left out. The ESP chips route any pin through the GPIO
/// matrix (empty lists); the ATmega328P has only its console UART, so
/// `mcu.uart` there is a software UART on any two pins (unit 0).
fn uart_units(chip: &Chip, board: &Board) -> Vec<(u8, Vec<P>, Vec<P>)> {
    let all: Vec<(u8, Vec<P>, Vec<P>)> = match chip.family {
        Family::F4 => vec![
            (1, vec![(0, 9), (1, 6)], vec![(0, 10), (1, 7)]),
            (2, vec![(0, 2)], vec![(0, 3)]),
            (6, vec![(2, 6), (0, 11)], vec![(2, 7), (0, 12)]),
        ],
        Family::F1 => vec![(1, vec![(0, 9)], vec![(0, 10)]), (2, vec![(0, 2)], vec![(0, 3)]), (3, vec![(1, 10)], vec![(1, 11)])],
        Family::Rp2040 => vec![
            (0, vec![(0, 0), (0, 12), (0, 16), (0, 28)], vec![(0, 1), (0, 13), (0, 17), (0, 29)]),
            (1, vec![(0, 4), (0, 8), (0, 20), (0, 24)], vec![(0, 5), (0, 9), (0, 21), (0, 25)]),
        ],
        Family::Avr => vec![(0, vec![], vec![])],
        Family::Esp32c3 => vec![(1, vec![], vec![])],
        Family::Esp32 => vec![(1, vec![], vec![]), (2, vec![], vec![])],
    };
    let console = match chip.family {
        Family::F1 | Family::F4 => board.usart,
        Family::Rp2040 if board.console == crate::chips::Console::Uart => 0,
        _ => 0xFF,
    };
    all.into_iter().filter(|(u, _, _)| *u != console).collect()
}

/// The default TX / RX pins of `mcu.uart` on a board (its first free unit).
pub fn default_uart(chip: &Chip, board: &Board) -> (u8, &'static str, &'static str) {
    match chip.family {
        Family::F1 | Family::F4 => {
            if board.usart == 1 {
                (2, "PA2", "PA3")
            } else {
                (1, "PA9", "PA10")
            }
        }
        Family::Rp2040 => (1, "GP8", "GP9"),
        Family::Avr => (0, "D3", "D2"),
        Family::Esp32c3 => (1, "GPIO21", "GPIO20"),
        Family::Esp32 => {
            if board.name.starts_with("esp32-2432s028") {
                (2, "GPIO22", "GPIO27")
            } else {
                (2, "GPIO17", "GPIO16")
            }
        }
    }
}

/// A line naming the units and pins a board offers, for errors and `--help`.
pub fn uart_table(chip: &Chip, board: &Board) -> String {
    let d = default_uart(chip, board);
    match chip.family {
        Family::Avr => "a software UART on any two pins (D0/D1 are the console), 300..9600 baud".to_string(),
        Family::Esp32c3 => format!("UART1 on any pins (default TX {} / RX {})", d.1, d.2),
        Family::Esp32 => format!("UART1 and UART2 on any pins (default UART{} TX {} / RX {})", d.0, d.1, d.2),
        _ => {
            let names = |ps: &[P]| ps.iter().map(|p| pin_name(chip, *p)).collect::<Vec<_>>().join("/");
            let prefix = if chip.family == Family::Rp2040 { "UART" } else { "USART" };
            uart_units(chip, board)
                .iter()
                .map(|(u, tx, rx)| format!("{}{} TX {} + RX {}", prefix, u, names(tx), names(rx)))
                .collect::<Vec<_>>()
                .join(", ")
        }
    }
}

/// `mcu.uart(unit, { tx, rx })`: checks the unit and pins against the board.
pub fn uart(chip: &Chip, board: &Board, unit: Option<u8>, tx: Option<P>, rx: Option<P>) -> Result<UartMap, String> {
    let r = |n: &str| crate::chips::resolve_pin(chip, n);
    let d = default_uart(chip, board);
    let (dtx, drx) = (r(d.1)?, r(d.2)?);
    let units = uart_units(chip, board);
    let unit = match unit {
        None => d.0,
        Some(u) if chip.family == Family::Avr => {
            let _ = u;
            0
        }
        Some(u) => {
            if !units.iter().any(|(x, _, _)| *x == u) {
                return Err(format!("the {} has no UART {} for mcu.uart: {}", board.name, u, uart_table(chip, board)));
            }
            u
        }
    };
    let (tx, rx) = match (tx, rx) {
        (None, None) if unit == d.0 => (dtx, drx),
        (Some(t), Some(x)) => (t, x),
        _ => return Err(format!("mcu.uart({}, {{ tx, rx }}): give both pins ({})", unit, uart_table(chip, board))),
    };
    if tx == rx {
        return Err("mcu.uart: TX and RX are two different pins".into());
    }
    if let Some((_, txs, rxs)) = units.iter().find(|(u, _, _)| *u == unit) {
        if !txs.is_empty() && (!txs.contains(&tx) || !rxs.contains(&rx)) {
            return Err(format!(
                "TX {} / RX {} is not a pin pair of UART {} on the {}: {}",
                pin_name(chip, tx),
                pin_name(chip, rx),
                unit,
                board.name,
                uart_table(chip, board)
            ));
        }
    }
    if chip.family == Family::Esp32 && (34..=39).contains(&tx.1) {
        return Err(format!("{} is input-only on the ESP32: it cannot be TX", pin_name(chip, tx)));
    }
    Ok(UartMap { unit, tx, rx })
}

/// Every board's default I2C/SPI pins must resolve (checked by a test).
#[cfg(test)]
pub fn check_board_defaults(chip: &Chip, board: &Board) -> Result<(), String> {
    let r = |n: &str| crate::chips::resolve_pin(chip, n);
    let (sda, scl) = board.i2c;
    i2c(chip, r(sda)?, r(scl)?)?;
    let (sck, mosi, miso) = board.spi;
    spi(chip, r(sck)?, r(mosi)?, r(miso)?)?;
    uart(chip, board, None, None, None)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chips;

    #[test]
    fn maps() {
        let f4 = chips::chip("f401re").unwrap();
        assert_eq!(pwm(f4, (0, 5)), Ok(PwmMap { unit: 2, ch: 1, af: 1 }));
        assert!(pwm(f4, (0, 4)).unwrap_err().contains("PA0"));
        assert_eq!(adc(f4, (0, 0)).unwrap().ch, 0);
        assert_eq!(adc(f4, (2, 5)).unwrap().ch, 15);
        assert_eq!(adc_internal(f4, "temp").unwrap().unwrap().ch, 18);
        assert_eq!(i2c(f4, (1, 9), (1, 8)).unwrap().unit, 1);
        assert_eq!(i2c(f4, (2, 9), (0, 8)).unwrap().unit, 3);
        assert!(i2c(f4, (1, 8), (1, 9)).is_err());
        assert_eq!(spi(f4, (0, 5), (0, 7), (0, 6)).unwrap().unit, 1);
        assert_eq!(spi(f4, (2, 10), (2, 12), (2, 11)).unwrap().af, 6);
        let f1 = chips::chip("f103c8").unwrap();
        assert!(pwm(f1, (0, 5)).is_err());
        assert!(i2c(f1, (1, 7), (1, 8)).is_err());
        assert_eq!(i2c(f1, (1, 9), (1, 8)).unwrap().sda_af, 1);
        let rp = chips::chip("rp2040").unwrap();
        assert_eq!(pwm(rp, (0, 25)), Ok(PwmMap { unit: 4, ch: 1, af: 4 }));
        assert_eq!(i2c(rp, (0, 4), (0, 5)).unwrap().unit, 0);
        assert_eq!(i2c(rp, (0, 6), (0, 7)).unwrap().unit, 1);
        assert!(i2c(rp, (0, 4), (0, 7)).is_err());
        assert_eq!(spi(rp, (0, 18), (0, 19), (0, 16)).unwrap().unit, 0);
        assert_eq!(spi(rp, (0, 10), (0, 11), (0, 12)).unwrap().unit, 1);
        assert_eq!(adc(rp, (0, 28)).unwrap().ch, 2);
        let avr = chips::chip("atmega328p").unwrap();
        assert_eq!(pwm(avr, (1, 1)).unwrap().unit, 1);
        assert_eq!(pwm(avr, (3, 5)).unwrap(), PwmMap { unit: 0, ch: 1, af: 0 }); // D5: Timer0 channel B
        assert!(pwm(avr, (3, 6)).unwrap_err().contains("Timer0"));
        assert_eq!(adc_analog_only(avr, "A7").unwrap().ch, 7);
        let e = chips::chip("esp32").unwrap();
        assert_eq!(adc(e, (0, 34)).unwrap().ch, 6);
        // UART units: the console's is left out, the pin pairs are checked
        let nucleo = chips::board("nucleo-f401re").unwrap();
        assert_eq!(uart(f4, nucleo, None, None, None).unwrap(), UartMap { unit: 1, tx: (0, 9), rx: (0, 10) });
        assert!(uart(f4, nucleo, Some(2), None, None).is_err()); // the console
        assert_eq!(uart(f4, nucleo, Some(6), Some((2, 6)), Some((2, 7))).unwrap().unit, 6);
        assert!(uart(f4, nucleo, Some(1), Some((0, 2)), Some((0, 3))).is_err());
        let pico = chips::board("pico").unwrap();
        assert_eq!(uart(rp, pico, None, None, None).unwrap(), UartMap { unit: 1, tx: (0, 8), rx: (0, 9) });
        assert_eq!(uart(rp, pico, Some(0), Some((0, 16)), Some((0, 17))).unwrap().unit, 0);
        assert!(uart(rp, pico, Some(1), Some((0, 0)), Some((0, 1))).is_err());
        let cyd = chips::board("esp32-2432s028").unwrap();
        assert_eq!(uart(e, cyd, None, None, None).unwrap(), UartMap { unit: 2, tx: (0, 22), rx: (0, 27) });
        assert!(uart(e, cyd, Some(1), Some((0, 35)), Some((0, 22))).is_err()); // input-only TX
        let uno = chips::board("uno").unwrap();
        assert_eq!(uart(avr, uno, Some(1), None, None).unwrap(), UartMap { unit: 0, tx: (3, 3), rx: (3, 2) });
        assert!(adc_internal(e, "temp").unwrap().is_err());
        for b in chips::BOARDS {
            let c = chips::chip(b.chip).unwrap();
            check_board_defaults(c, b).unwrap_or_else(|e| panic!("{}: {}", b.name, e));
        }
    }
}
