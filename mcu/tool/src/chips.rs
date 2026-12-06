//! Chips the compiler can target, board profiles, pin names, and the STM32
//! bootloader chip-ID table.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// STM32F1 (Cortex-M3).
    F1,
    /// STM32F4 (Cortex-M4F).
    F4,
    /// Raspberry Pi RP2040 (Cortex-M0+), Raspberry Pi Pico.
    Rp2040,
    /// Microchip ATmega328P (8-bit AVR), Arduino Uno / Nano.
    Avr,
    /// Espressif ESP32-C3 (RISC-V).
    Esp32c3,
    /// Espressif ESP32 (Xtensa LX6).
    Esp32,
}

impl Family {
    pub fn is_stm32(self) -> bool {
        matches!(self, Family::F1 | Family::F4)
    }
    pub fn is_esp(self) -> bool {
        matches!(self, Family::Esp32c3 | Family::Esp32)
    }
    /// How pins are written in `mcu.pin(...)`, for messages.
    pub fn pin_example(self) -> &'static str {
        match self {
            Family::F1 | Family::F4 => "\"PA5\", \"PC13\"",
            Family::Rp2040 => "\"GP15\" (GPIO 15)",
            Family::Avr => "\"D13\", \"A0\" (Arduino numbers) or \"PB5\"",
            Family::Esp32c3 | Family::Esp32 => "\"GPIO4\"",
        }
    }
}

/// A chip the compiler can generate firmware for.
#[derive(Debug, Clone, Copy)]
pub struct Chip {
    pub name: &'static str,
    pub family: Family,
    pub flash_kb: u32,
    pub ram_kb: u32,
    /// GPIO ports present (letters; STM32 only).
    pub ports: &'static str,
}

impl Chip {
    /// The rustc target the firmware is compiled for.
    pub fn target(&self) -> &'static str {
        match self.family {
            Family::F1 => "thumbv7m-none-eabi",
            Family::F4 => "thumbv7em-none-eabihf",
            Family::Rp2040 => "thumbv6m-none-eabi",
            Family::Avr => "avr-none",
            Family::Esp32c3 => "riscv32imc-unknown-none-elf",
            Family::Esp32 => "xtensa-esp32-none-elf",
        }
    }
    /// The rustup toolchain the firmware needs, when it is not the default one.
    pub fn toolchain(&self) -> Option<&'static str> {
        match self.family {
            Family::Avr => Some("nightly"),
            Family::Esp32 => Some("esp"),
            _ => None,
        }
    }
    /// Core clock the runtime runs at.
    pub fn clock_hz(&self) -> u32 {
        match self.family {
            Family::F1 => 72_000_000,
            Family::F4 if self.name.starts_with("f411") => 100_000_000,
            Family::F4 => 84_000_000,
            Family::Rp2040 => 125_000_000,
            Family::Avr => 16_000_000,
            Family::Esp32c3 => 160_000_000,
            Family::Esp32 => 240_000_000,
        }
    }
    /// The core clock for these build options (`--clock` or the default).
    pub fn clock_for(&self, opts: &Opts) -> u32 {
        if opts.clock_mhz == 0 { self.clock_hz() } else { opts.clock_mhz * 1_000_000 }
    }
    /// Checks a `--clock` value (MHz) for this chip.
    pub fn check_clock(&self, mhz: u32) -> Result<(), String> {
        let max = self.clock_hz() / 1_000_000;
        let ok = match self.family {
            // HSI alone, or the PLL (VCO = 4 × MHz must be 100..432 MHz)
            Family::F4 => mhz == 16 || (25..=max).contains(&mhz),
            // HSI alone; HSI/2 × 2..16 (multiples of 4); the 8 MHz crystal × 2..9
            Family::F1 => mhz == 8 || ((16..=64).contains(&mhz) && mhz % 4 == 0) || ((16..=72).contains(&mhz) && mhz % 8 == 0),
            Family::Rp2040 => mhz == 12 || rp2040_pll(mhz).is_some(),
            _ => return Err(format!("--clock is not available for the {} (its clock is fixed: {} MHz)", self.display_name(), max)),
        };
        if ok {
            return Ok(());
        }
        Err(match self.family {
            Family::F4 => format!("--clock for the {}: 16 (HSI, no PLL) or 25..{} MHz", self.display_name(), max),
            Family::F1 => "--clock for the STM32F1: 8 (HSI, no PLL), 16..64 in steps of 4, or 72 (8 MHz crystal × 9)".into(),
            _ => "--clock for the RP2040: 12 (crystal, no PLL) or 13..133 MHz reachable by PLL_SYS (12 MHz × 16..133 / 1..7 / 1..7)".into(),
        })
    }
    pub fn clock_note(&self) -> &'static str {
        match self.family {
            Family::F1 => "PLL from the 8 MHz crystal; 64 MHz from HSI if it does not start",
            Family::F4 => "PLL from the board's HSE (NUCLEO: 8 MHz from the ST-Link), else HSI",
            Family::Rp2040 => "PLL from the 12 MHz crystal",
            Family::Avr => "crystal",
            Family::Esp32c3 | Family::Esp32 => "esp-hal, CPU at its maximum",
        }
    }
    /// Where the image starts (the address of a raw .bin's first byte).
    pub fn flash_base(&self) -> u32 {
        match self.family {
            Family::F1 | Family::F4 => FLASH_BASE,
            Family::Rp2040 => RP2040_FLASH_BASE,
            // AVR: program memory address; ESP: offset in the SPI flash (the
            // ESP32's bootloader is at 0x1000, so its .bin starts there)
            Family::Avr | Family::Esp32c3 => 0,
            Family::Esp32 => 0x1000,
        }
    }
    pub fn ram_base(&self) -> u32 {
        match self.family {
            Family::Avr => 0x0100,
            Family::Esp32c3 => 0x3FC8_0000,
            Family::Esp32 => 0x3FFB_0000,
            _ => RAM_BASE,
        }
    }
    pub fn display_name(&self) -> String {
        match self.family {
            Family::F1 | Family::F4 => format!("STM32{}", self.name.to_uppercase()),
            Family::Avr => "ATmega328P".into(),
            _ => self.name.to_uppercase().replace("ESP32C3", "ESP32-C3"),
        }
    }
}

pub const FLASH_BASE: u32 = 0x0800_0000;
pub const RAM_BASE: u32 = 0x2000_0000;
pub const RP2040_FLASH_BASE: u32 = 0x1000_0000;

pub const CHIPS: &[Chip] = &[
    Chip { name: "f401re", family: Family::F4, flash_kb: 512, ram_kb: 96, ports: "ABCDH" },
    Chip { name: "f401rc", family: Family::F4, flash_kb: 256, ram_kb: 64, ports: "ABCDH" },
    Chip { name: "f401cc", family: Family::F4, flash_kb: 256, ram_kb: 64, ports: "ABCH" },
    Chip { name: "f401ce", family: Family::F4, flash_kb: 512, ram_kb: 96, ports: "ABCH" },
    Chip { name: "f411re", family: Family::F4, flash_kb: 512, ram_kb: 128, ports: "ABCDH" },
    Chip { name: "f411ce", family: Family::F4, flash_kb: 512, ram_kb: 128, ports: "ABCH" },
    Chip { name: "f446re", family: Family::F4, flash_kb: 512, ram_kb: 128, ports: "ABCDH" },
    Chip { name: "f103c8", family: Family::F1, flash_kb: 64, ram_kb: 20, ports: "ABCD" },
    Chip { name: "f103cb", family: Family::F1, flash_kb: 128, ram_kb: 20, ports: "ABCD" },
    Chip { name: "f103rb", family: Family::F1, flash_kb: 128, ram_kb: 20, ports: "ABCD" },
    // Pico: 2 MB of external QSPI flash, 264 KB of SRAM (256 KB striped + 2 × 4 KB)
    Chip { name: "rp2040", family: Family::Rp2040, flash_kb: 2048, ram_kb: 256, ports: "" },
    Chip { name: "atmega328p", family: Family::Avr, flash_kb: 32, ram_kb: 2, ports: "BCD" },
    // ESP: flash = the usual 4 MB module; RAM = what the app may use
    Chip { name: "esp32c3", family: Family::Esp32c3, flash_kb: 4096, ram_kb: 400, ports: "" },
    Chip { name: "esp32", family: Family::Esp32, flash_kb: 4096, ram_kb: 320, ports: "" },
];

pub fn chip(name: &str) -> Option<&'static Chip> {
    let n = name.to_ascii_lowercase().replace('-', "");
    let n = n.trim_start_matches("stm32");
    CHIPS.iter().find(|c| c.name == n)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashMethod {
    /// Copy the .bin to the ST-Link mass-storage drive (NUCLEO boards).
    MassStorage,
    /// STM32 system bootloader over a USART (AN3155): BOOT0 = 1 + reset.
    SerialBootloader,
    /// Copy a .uf2 to the RPI-RP2 drive (RP2040 boot ROM, BOOTSEL held at power-up).
    Uf2Drive,
    /// Arduino bootloader (Optiboot / ATmegaBOOT, STK500v1 protocol) at this baud
    /// rate; it occupies the last `boot_bytes` of flash.
    Stk500 { baud: u32, boot_bytes: u32 },
    /// Espressif ROM bootloader over the USB-serial bridge (auto-reset by DTR/RTS).
    EspRom,
}

impl FlashMethod {
    pub fn describe(self) -> String {
        match self {
            FlashMethod::MassStorage => "ST-Link drive".into(),
            FlashMethod::SerialBootloader => "STM32 serial bootloader".into(),
            FlashMethod::Uf2Drive => "UF2 drive RPI-RP2".into(),
            FlashMethod::Stk500 { baud, .. } => format!("Arduino bootloader (STK500v1, {} baud)", baud),
            FlashMethod::EspRom => "ESP ROM bootloader (serial)".into(),
        }
    }
}

/// Where `print` goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Console {
    /// A UART: the board's USB-serial bridge, the ST-Link, or a wired adapter.
    Uart,
    /// The chip's own USB: CDC-ACM on the RP2040, USB-Serial-JTAG on the ESP32-C3.
    Usb,
}

impl Console {
    pub fn parse(s: &str) -> Option<Console> {
        match s.to_ascii_lowercase().as_str() {
            "uart" | "serial" => Some(Console::Uart),
            "usb" => Some(Console::Usb),
            _ => None,
        }
    }
}

/// A board profile: chip, user LED/button and the serial console.
#[derive(Debug, Clone, Copy)]
pub struct Board {
    pub name: &'static str,
    pub chip: &'static str,
    pub led: &'static str,
    pub led_active_low: bool,
    /// User button pin, or "" when the board has none.
    pub button: &'static str,
    /// STM32 console USART: 1 or 2 (alternate function 7 on the F4). 0 on other chips.
    pub usart: u8,
    /// Console TX and RX pins (the UART behind `print`).
    pub tx: &'static str,
    pub rx: &'static str,
    pub flash: FlashMethod,
    pub note: &'static str,
    /// Default console (`--console` overrides it where the chip has both).
    pub console: Console,
    /// Default I2C pins of `mcu.i2c()`: (SDA, SCL).
    pub i2c: (&'static str, &'static str),
    /// Default SPI pins of `mcu.spi()`: (SCK, MOSI, MISO).
    pub spi: (&'static str, &'static str, &'static str),
    /// STM32: external clock in Hz (0: none) and whether it is a clock signal
    /// (bypass, the NUCLEO's 8 MHz from the ST-Link) rather than a crystal.
    pub hse: (u32, bool),
    /// Build options (`--clock`, `--boot2`, `--bytes`, `--tx-queue`, `--rx-queue`).
    pub opts: Opts,
    /// Chip select of the board's microSD slot on the default SPI pins ("" = none).
    pub sd_cs: &'static str,
    /// The pin `mcu.analog("analog0")` means on this board ("" = the chip's first ADC pin),
    /// and whether it needs the 1 V range (a sensor with a small signal).
    pub analog: &'static str,
    pub analog_low: bool,
    /// The board's own display (`mcu.display()`), if it has one.
    pub display: Option<DisplayPins>,
    /// Its resistive touch controller (`mcu.touch()`), if it has one.
    pub touch: Option<TouchPins>,
}

/// A SPI TFT on the board: controller, pins, size (portrait) and color set-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayPins {
    /// "ili9341" or "st7789".
    pub driver: &'static str,
    pub sck: &'static str,
    pub mosi: &'static str,
    pub miso: &'static str,
    pub cs: &'static str,
    pub dc: &'static str,
    /// Backlight, on when high ("" = none).
    pub backlight: &'static str,
    pub width: u16,
    pub height: u16,
    pub invert: bool,
    pub bgr: bool,
}

/// An XPT2046 resistive touch controller (bit-banged SPI) and its default calibration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TouchPins {
    pub clk: &'static str,
    pub mosi: &'static str,
    pub miso: &'static str,
    pub cs: &'static str,
    pub irq: &'static str,
    /// Raw readings at the left/right and top/bottom edges in landscape (rotation 1).
    pub cal: (u16, u16, u16, u16),
}

/// Build options that change the generated firmware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Opts {
    /// Core clock in MHz; 0 = the chip's default (PLL).
    pub clock_mhz: u32,
    /// RP2040 second-stage bootloader (flash chip): "w25q080", "generic_03h", …
    pub boot2: &'static str,
    /// Capacity of a `bytes` value and of a `str`; 0 = default.
    pub bytes: u32,
    pub text: u32,
    /// Console transmit / receive queues in bytes (powers of two); 0 = default.
    pub tx_queue: u32,
    pub rx_queue: u32,
}

impl Opts {
    pub const DEFAULT: Opts = Opts { clock_mhz: 0, boot2: "w25q080", bytes: 0, text: 0, tx_queue: 0, rx_queue: 0 };
}

/// The boot2 images of the `rp2040-boot2` crate (the Pico SDK's boot_stage2 variants).
pub const BOOT2: &[(&str, &str, &str)] = &[
    ("w25q080", "BOOT_LOADER_W25Q080", "Winbond W25Q080/W25Q16JV… (Raspberry Pi Pico, most boards), QSPI"),
    ("generic_03h", "BOOT_LOADER_GENERIC_03H", "any SPI flash, plain 03h reads (slow, works with almost every chip)"),
    ("is25lp080", "BOOT_LOADER_IS25LP080", "ISSI IS25LP080, QSPI"),
    ("w25x10cl", "BOOT_LOADER_W25X10CL", "Winbond W25X10CL, dual SPI"),
    ("at25sf128a", "BOOT_LOADER_AT25SF128A", "Adesto/Renesas AT25SF128A, QSPI"),
    ("gd25q64cs", "BOOT_LOADER_GD25Q64CS", "GigaDevice GD25Q64CS, QSPI"),
];

/// The platforms boards are grouped in (`fogu mcu boards --platform <name>`):
/// what the board is to the person holding it, which decides how it is flashed.
pub const PLATFORMS: &[(&str, &str)] = &[
    ("mbed", "Arm Mbed Enabled boards (NUCLEO…): the debug probe (ST-Link / DAPLink) shows up as a USB drive with MBED.HTM — copying the .bin to it programs the chip — and as a serial port for the console"),
    ("arduino", "Arduino boards with the serial bootloader (Uno, Nano): STK500v1 over the USB port"),
    ("pico", "Raspberry Pi Pico: the RP2040's boot ROM drive (UF2)"),
    ("esp", "Espressif boards: the ROM bootloader over the USB-serial port"),
    ("stm32", "bare STM32 boards (Blue Pill, Black Pill): the chip's serial bootloader, with a USB-serial adapter"),
];

impl Board {
    /// The platform this board belongs to (see [`PLATFORMS`]).
    pub fn platform(&self) -> &'static str {
        match self.flash {
            FlashMethod::MassStorage => "mbed",
            FlashMethod::Stk500 { .. } => "arduino",
            FlashMethod::Uf2Drive => "pico",
            FlashMethod::EspRom => "esp",
            FlashMethod::SerialBootloader => "stm32",
        }
    }

    /// Whether the chip can put the console on its own USB.
    pub fn usb_console_possible(&self) -> bool {
        matches!(chip(self.chip).map(|c| c.family), Some(Family::Rp2040 | Family::Esp32c3))
    }
}

pub const BOARDS: &[Board] = &[
    Board {
        name: "nucleo-f401re",
        chip: "f401re",
        led: "PA5",
        led_active_low: false,
        button: "PC13",
        usart: 2,
        tx: "PA2",
        rx: "PA3",
        flash: FlashMethod::MassStorage,
        note: "ST-Link/V2-1: mass-storage drive NOD_F401RE + virtual COM port (USART2)",
        console: Console::Uart,
        i2c: ("PB9", "PB8"),
        spi: ("PA5", "PA7", "PA6"),
        hse: (8_000_000, true),
        opts: Opts::DEFAULT,
        sd_cs: "",
        analog: "",
        analog_low: false,
        display: None,
        touch: None,
    },
    Board {
        name: "nucleo-f411re",
        chip: "f411re",
        led: "PA5",
        led_active_low: false,
        button: "PC13",
        usart: 2,
        tx: "PA2",
        rx: "PA3",
        flash: FlashMethod::MassStorage,
        note: "ST-Link/V2-1: mass-storage drive NODE_F411RE + virtual COM port (USART2)",
        console: Console::Uart,
        i2c: ("PB9", "PB8"),
        spi: ("PA5", "PA7", "PA6"),
        hse: (8_000_000, true),
        opts: Opts::DEFAULT,
        sd_cs: "",
        analog: "",
        analog_low: false,
        display: None,
        touch: None,
    },
    Board {
        name: "nucleo-f446re",
        chip: "f446re",
        led: "PA5",
        led_active_low: false,
        button: "PC13",
        usart: 2,
        tx: "PA2",
        rx: "PA3",
        flash: FlashMethod::MassStorage,
        note: "Mbed Enabled, ST-Link/V2-1: mass-storage drive NODE_F446RE + virtual COM port (USART2); runs at 84 MHz. Built only: not run on hardware yet",
        console: Console::Uart,
        i2c: ("PB9", "PB8"),
        spi: ("PA5", "PA7", "PA6"),
        hse: (8_000_000, true),
        opts: Opts::DEFAULT,
        sd_cs: "",
        analog: "",
        analog_low: false,
        display: None,
        touch: None,
    },
    Board {
        name: "nucleo-f103rb",
        chip: "f103rb",
        led: "PA5",
        led_active_low: false,
        button: "PC13",
        usart: 2,
        tx: "PA2",
        rx: "PA3",
        flash: FlashMethod::MassStorage,
        note: "Mbed Enabled, ST-Link/V2-1: mass-storage drive NODE_F103RB + virtual COM port (USART2). Built only: not run on hardware yet",
        console: Console::Uart,
        i2c: ("PB9", "PB8"),
        spi: ("PA5", "PA7", "PA6"),
        hse: (8_000_000, true),
        opts: Opts::DEFAULT,
        sd_cs: "",
        analog: "",
        analog_low: false,
        display: None,
        touch: None,
    },
    Board {
        name: "bluepill",
        chip: "f103c8",
        led: "PC13",
        led_active_low: true,
        button: "PA0",
        usart: 1,
        tx: "PA9",
        rx: "PA10",
        flash: FlashMethod::SerialBootloader,
        note: "USB-serial adapter on USART1 PA9/PA10; BOOT0=1 + reset to flash",
        console: Console::Uart,
        i2c: ("PB7", "PB6"),
        spi: ("PA5", "PA7", "PA6"),
        hse: (8_000_000, false),
        opts: Opts::DEFAULT,
        sd_cs: "",
        analog: "",
        analog_low: false,
        display: None,
        touch: None,
    },
    Board {
        name: "blackpill-f401",
        chip: "f401cc",
        led: "PC13",
        led_active_low: true,
        button: "PA0",
        usart: 1,
        tx: "PA9",
        rx: "PA10",
        flash: FlashMethod::SerialBootloader,
        note: "USB-serial adapter on USART1 PA9/PA10; hold BOOT0 + reset to flash",
        console: Console::Uart,
        i2c: ("PB7", "PB6"),
        spi: ("PA5", "PA7", "PA6"),
        hse: (25_000_000, false),
        opts: Opts::DEFAULT,
        sd_cs: "",
        analog: "",
        analog_low: false,
        display: None,
        touch: None,
    },
    Board {
        name: "blackpill-f411",
        chip: "f411ce",
        led: "PC13",
        led_active_low: true,
        button: "PA0",
        usart: 1,
        tx: "PA9",
        rx: "PA10",
        flash: FlashMethod::SerialBootloader,
        note: "USB-serial adapter on USART1 PA9/PA10; hold BOOT0 + reset to flash",
        console: Console::Uart,
        i2c: ("PB7", "PB6"),
        spi: ("PA5", "PA7", "PA6"),
        hse: (25_000_000, false),
        opts: Opts::DEFAULT,
        sd_cs: "",
        analog: "",
        analog_low: false,
        display: None,
        touch: None,
    },
    Board {
        name: "pico",
        chip: "rp2040",
        led: "GP25",
        led_active_low: false,
        // no user button on the board (BOOTSEL is not a GPIO): wire one from GP15 to GND
        button: "GP15",
        usart: 0,
        tx: "GP0",
        rx: "GP1",
        flash: FlashMethod::Uf2Drive,
        note: "hold BOOTSEL while plugging in → drive RPI-RP2 (or let the tool reset it through the USB console); console = the Pico's USB (CDC serial port), --console uart for UART0 GP0/GP1; no button on the board: mcu.button() is GP15 (wire a push button to GND). Not the Pico W (its LED is on the Wi-Fi chip)",
        console: Console::Usb,
        i2c: ("GP4", "GP5"),
        spi: ("GP18", "GP19", "GP16"),
        hse: (0, false),
        opts: Opts::DEFAULT,
        sd_cs: "",
        analog: "",
        analog_low: false,
        display: None,
        touch: None,
    },
    Board {
        name: "uno",
        chip: "atmega328p",
        led: "D13",
        led_active_low: false,
        // no user button on the board: wire one from D2 to GND
        button: "D2",
        usart: 0,
        tx: "D1",
        rx: "D0",
        flash: FlashMethod::Stk500 { baud: 115_200, boot_bytes: 512 },
        note: "Arduino Uno R3: Optiboot at 115200 over the USB port (reset by DTR); console = the same port; mcu.button() is D2 (wire a push button to GND)",
        console: Console::Uart,
        i2c: ("A4", "A5"),
        spi: ("D13", "D11", "D12"),
        hse: (0, false),
        opts: Opts::DEFAULT,
        sd_cs: "",
        analog: "",
        analog_low: false,
        display: None,
        touch: None,
    },
    Board {
        name: "nano",
        chip: "atmega328p",
        led: "D13",
        led_active_low: false,
        // no user button on the board: wire one from D2 to GND
        button: "D2",
        usart: 0,
        tx: "D1",
        rx: "D0",
        flash: FlashMethod::Stk500 { baud: 115_200, boot_bytes: 512 },
        note: "Arduino Nano with the new bootloader (Optiboot, 115200); console = the USB port; mcu.button() is D2 (wire a push button to GND)",
        console: Console::Uart,
        i2c: ("A4", "A5"),
        spi: ("D13", "D11", "D12"),
        hse: (0, false),
        opts: Opts::DEFAULT,
        sd_cs: "",
        analog: "",
        analog_low: false,
        display: None,
        touch: None,
    },
    Board {
        name: "nano-old",
        chip: "atmega328p",
        led: "D13",
        led_active_low: false,
        // no user button on the board: wire one from D2 to GND
        button: "D2",
        usart: 0,
        tx: "D1",
        rx: "D0",
        flash: FlashMethod::Stk500 { baud: 57_600, boot_bytes: 2048 },
        note: "Arduino Nano with the old bootloader (ATmegaBOOT, 57600; most clones); console = the USB port; mcu.button() is D2 (wire a push button to GND)",
        console: Console::Uart,
        i2c: ("A4", "A5"),
        spi: ("D13", "D11", "D12"),
        hse: (0, false),
        opts: Opts::DEFAULT,
        sd_cs: "",
        analog: "",
        analog_low: false,
        display: None,
        touch: None,
    },
    Board {
        name: "esp32c3-devkitm",
        chip: "esp32c3",
        led: "GPIO8",
        led_active_low: false,
        button: "GPIO9",
        usart: 0,
        tx: "GPIO21",
        rx: "GPIO20",
        flash: FlashMethod::EspRom,
        note: "ESP32-C3-DevKitM-1: GPIO8 drives a WS2812 RGB LED (a plain toggle does not light it: wire an LED to another pin); button = BOOT (GPIO9, active low); console UART0 = USB bridge",
        console: Console::Uart,
        i2c: ("GPIO0", "GPIO1"),
        spi: ("GPIO4", "GPIO6", "GPIO5"),
        hse: (0, false),
        opts: Opts::DEFAULT,
        sd_cs: "",
        analog: "",
        analog_low: false,
        display: None,
        touch: None,
    },
    Board {
        name: "esp32c3-supermini",
        chip: "esp32c3",
        led: "GPIO8",
        led_active_low: true,
        button: "GPIO9",
        usart: 0,
        tx: "GPIO21",
        rx: "GPIO20",
        flash: FlashMethod::EspRom,
        note: "ESP32-C3 SuperMini (and other C3 boards without a USB-serial chip): blue LED on GPIO8 (active low); button = BOOT (GPIO9); console = the C3's USB-Serial-JTAG (GPIO18/19), --console uart for UART0 GPIO21/GPIO20",
        console: Console::Usb,
        i2c: ("GPIO0", "GPIO1"),
        spi: ("GPIO4", "GPIO6", "GPIO5"),
        hse: (0, false),
        opts: Opts::DEFAULT,
        sd_cs: "",
        analog: "",
        analog_low: false,
        display: None,
        touch: None,
    },
    Board {
        name: "esp32-devkitc",
        chip: "esp32",
        led: "GPIO2",
        led_active_low: false,
        button: "GPIO0",
        usart: 0,
        tx: "GPIO1",
        rx: "GPIO3",
        flash: FlashMethod::EspRom,
        note: "ESP32-DevKitC / generic ESP32 dev boards: LED on GPIO2 on most clones (the DevKitC has none); button = BOOT (GPIO0, active low); console UART0 = USB bridge",
        console: Console::Uart,
        i2c: ("GPIO21", "GPIO22"),
        spi: ("GPIO18", "GPIO23", "GPIO19"),
        hse: (0, false),
        opts: Opts::DEFAULT,
        sd_cs: "",
        analog: "",
        analog_low: false,
        display: None,
        touch: None,
    },
    Board {
        name: "esp32-2432s028",
        chip: "esp32",
        led: "GPIO4",
        led_active_low: true,
        button: "GPIO0",
        usart: 0,
        tx: "GPIO1",
        rx: "GPIO3",
        flash: FlashMethod::EspRom,
        note: "ESP32-2432S028 \"Cheap Yellow Display\" (micro-USB, CH340): 2.8\" 320x240 ILI9341 on HSPI pins (SCK 14, MOSI 13, MISO 12, CS 15, DC 2, backlight 21), XPT2046 touch (CLK 25, MOSI 32, MISO 39, CS 33, IRQ 36), RGB LED R 4 / G 16 / B 17 (active low; mcu.led() is red), LDR on GPIO34, speaker amp on GPIO26, microSD on VSPI (18/19/23, CS 5), BOOT = GPIO0; free pins: GPIO22, GPIO27 (CN1), GPIO35 (input only, P3)",
        console: Console::Uart,
        i2c: ("GPIO22", "GPIO27"),
        spi: ("GPIO18", "GPIO23", "GPIO19"),
        hse: (0, false),
        opts: Opts::DEFAULT,
        sd_cs: "GPIO5",
        analog: "GPIO34",
        analog_low: true,
        display: Some(DisplayPins {
            driver: "ili9341",
            sck: "GPIO14",
            mosi: "GPIO13",
            miso: "GPIO12",
            cs: "GPIO15",
            dc: "GPIO2",
            backlight: "GPIO21",
            width: 240,
            height: 320,
            invert: false,
            bgr: true,
        }),
        touch: Some(TouchPins { clk: "GPIO25", mosi: "GPIO32", miso: "GPIO39", cs: "GPIO33", irq: "GPIO36", cal: (300, 3800, 250, 3750) }),
    },
    Board {
        name: "esp32-2432s028-2usb",
        chip: "esp32",
        led: "GPIO4",
        led_active_low: true,
        button: "GPIO0",
        usart: 0,
        tx: "GPIO1",
        rx: "GPIO3",
        flash: FlashMethod::EspRom,
        note: "the \"CYD2USB\" version of the ESP32-2432S028 (USB-C and micro-USB): same pins, but an ST7789 display controller (BGR, not inverted)",
        console: Console::Uart,
        i2c: ("GPIO22", "GPIO27"),
        spi: ("GPIO18", "GPIO23", "GPIO19"),
        hse: (0, false),
        opts: Opts::DEFAULT,
        sd_cs: "GPIO5",
        analog: "GPIO34",
        analog_low: true,
        display: Some(DisplayPins {
            driver: "st7789",
            sck: "GPIO14",
            mosi: "GPIO13",
            miso: "GPIO12",
            cs: "GPIO15",
            dc: "GPIO2",
            backlight: "GPIO21",
            width: 240,
            height: 320,
            invert: false,
            bgr: true,
        }),
        touch: Some(TouchPins { clk: "GPIO25", mosi: "GPIO32", miso: "GPIO39", cs: "GPIO33", irq: "GPIO36", cal: (300, 3800, 250, 3750) }),
    },
];

pub const DEFAULT_BOARD: &str = "nucleo-f401re";

pub fn board(name: &str) -> Option<&'static Board> {
    let n = name.to_ascii_lowercase();
    let n = match n.as_str() {
        "rpi-pico" | "raspberry-pi-pico" | "pico-rp2040" => "pico",
        "arduino-uno" => "uno",
        "arduino-nano" => "nano",
        "esp32c3" | "esp32-c3" | "esp32-c3-devkitm-1" | "esp32c3-devkitm-1" => "esp32c3-devkitm",
        "c3-supermini" | "esp32-c3-supermini" | "supermini" => "esp32c3-supermini",
        // "mbed": the default Mbed Enabled board
        "nucleo" | "nucleo-f401" | "mbed" => "nucleo-f401re",
        "nucleo-f411" => "nucleo-f411re",
        "nucleo-f446" => "nucleo-f446re",
        "nucleo-f103" => "nucleo-f103rb",
        "esp32" | "esp32-devkitc-v4" => "esp32-devkitc",
        "cyd" | "esp32-2432s028r" | "cheap-yellow-display" => "esp32-2432s028",
        "cyd2usb" | "cyd-2usb" => "esp32-2432s028-2usb",
        other => other,
    };
    BOARDS.iter().find(|b| b.name == n)
}

/// "PA5" → (port index, pin). Port index: A = 0 … I = 8. (STM32 names.)
pub fn parse_pin(s: &str) -> Option<(u8, u8)> {
    let s = s.trim().to_ascii_uppercase();
    let b = s.as_bytes();
    if b.len() < 3 || b[0] != b'P' || !(b'A'..=b'I').contains(&b[1]) {
        return None;
    }
    let n: u8 = s[2..].parse().ok()?;
    if n > 15 {
        return None;
    }
    Some((b[1] - b'A', n))
}

/// A number after one of the prefixes ("GPIO8", "GP25" → 8, 25).
fn numbered(s: &str, prefixes: &[&str]) -> Option<u8> {
    let s = s.trim().to_ascii_uppercase();
    for p in prefixes {
        if let Some(rest) = s.strip_prefix(p) {
            if !rest.is_empty() && rest.len() <= 2 && rest.bytes().all(|c| c.is_ascii_digit()) {
                return rest.parse().ok();
            }
        }
    }
    None
}

/// A pin name of `chip` → (port, number) as the runtime's `Pin::at` takes it:
/// STM32 (port A = 0…, 0..15); RP2040 and ESP (0, GPIO number); AVR (port
/// B = 1, C = 2, D = 3; bit 0..7). Errors explain the naming.
pub fn resolve_pin(chip: &Chip, name: &str) -> Result<(u8, u8), String> {
    let bad = || format!("'{}' is not a pin name of the {} (e.g. {})", name, chip.display_name(), chip.family.pin_example());
    match chip.family {
        Family::F1 | Family::F4 => {
            let (port, n) = parse_pin(name).ok_or_else(bad)?;
            let letter = (b'A' + port) as char;
            if !chip.ports.contains(letter) {
                return Err(format!("the {} has no port {}", chip.name, letter));
            }
            Ok((port, n))
        }
        Family::Rp2040 => {
            let n = numbered(name, &["GPIO", "GP"]).ok_or_else(bad)?;
            if n > 29 {
                return Err(format!("the RP2040 has GP0..GP29 (got {})", name));
            }
            Ok((0, n))
        }
        Family::Avr => {
            let up = name.trim().to_ascii_uppercase();
            let (port, n) = if let Some(d) = numbered(&up, &["D"]) {
                match d {
                    0..=7 => (3, d),
                    8..=13 => (1, d - 8),
                    _ => return Err(format!("Arduino digital pins are D0..D13 (got {})", name)),
                }
            } else if let Some(a) = numbered(&up, &["A"]) {
                if a > 5 {
                    return Err(format!("A0..A5 can be digital pins (A6/A7 of the Nano are analog only; got {})", name));
                }
                (2, a)
            } else {
                let (port, n) = parse_pin(&up).ok_or_else(bad)?;
                if !(1..=3).contains(&port) || n > 7 {
                    return Err(format!("the ATmega328P has PB0..PB7, PC0..PC6, PD0..PD7 (got {})", name));
                }
                (port, n)
            };
            if (port == 1 && n >= 6) || (port == 2 && n == 6) {
                return Err(format!("{} is the crystal or the reset pin on an Arduino", name));
            }
            Ok((port, n))
        }
        Family::Esp32c3 => {
            let n = numbered(name, &["GPIO", "IO"]).ok_or_else(bad)?;
            if n > 21 {
                return Err(format!("the ESP32-C3 has GPIO0..GPIO21 (got {})", name));
            }
            if (12..=17).contains(&n) {
                return Err(format!("{} is wired to the SPI flash on ESP32-C3 modules", name));
            }
            Ok((0, n))
        }
        Family::Esp32 => {
            let n = numbered(name, &["GPIO", "IO"]).ok_or_else(bad)?;
            if (6..=11).contains(&n) {
                return Err(format!("{} is wired to the SPI flash on ESP32 modules", name));
            }
            if n > 39 || matches!(n, 20 | 24 | 28..=31) {
                return Err(format!("the ESP32 has no {}", name));
            }
            Ok((0, n))
        }
    }
}

// ---- system bootloader (AN2606 product IDs) --------------------------------

/// Flash layout known to the serial flasher, to erase only what is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// Equal pages of this many bytes (F1, F0, F3…).
    Pages(u32),
    /// F2/F4 sectors: 4×16 KB, 64 KB, then 128 KB.
    F4Sectors,
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub struct ChipId {
    pub pid: u16,
    pub name: &'static str,
    /// Address of the 16-bit flash size register (in KB), if known.
    pub flash_size_reg: Option<u32>,
    pub layout: Layout,
}

const F1_FSIZE: Option<u32> = Some(0x1FFF_F7E0);
const F4_FSIZE: Option<u32> = Some(0x1FFF_7A22);
const F0_FSIZE: Option<u32> = Some(0x1FFF_F7CC);

pub const CHIP_IDS: &[ChipId] = &[
    ChipId { pid: 0x412, name: "STM32F10x low-density (F101/F102/F103 x4/x6)", flash_size_reg: F1_FSIZE, layout: Layout::Pages(1024) },
    ChipId { pid: 0x410, name: "STM32F10x medium-density (F103x8/xB, Blue Pill)", flash_size_reg: F1_FSIZE, layout: Layout::Pages(1024) },
    ChipId { pid: 0x414, name: "STM32F10x high-density (F103xC/xD/xE)", flash_size_reg: F1_FSIZE, layout: Layout::Pages(2048) },
    ChipId { pid: 0x430, name: "STM32F10x XL-density (F103xF/xG)", flash_size_reg: F1_FSIZE, layout: Layout::Pages(2048) },
    ChipId { pid: 0x418, name: "STM32F105/F107 connectivity line", flash_size_reg: F1_FSIZE, layout: Layout::Pages(2048) },
    ChipId { pid: 0x420, name: "STM32F100 value line low/medium-density", flash_size_reg: F1_FSIZE, layout: Layout::Pages(1024) },
    ChipId { pid: 0x428, name: "STM32F100 value line high-density", flash_size_reg: F1_FSIZE, layout: Layout::Pages(2048) },
    ChipId { pid: 0x411, name: "STM32F2xx", flash_size_reg: None, layout: Layout::F4Sectors },
    ChipId { pid: 0x413, name: "STM32F405/F407/F415/F417", flash_size_reg: F4_FSIZE, layout: Layout::F4Sectors },
    ChipId { pid: 0x419, name: "STM32F42x/F43x", flash_size_reg: F4_FSIZE, layout: Layout::Unknown },
    ChipId { pid: 0x423, name: "STM32F401xB/xC", flash_size_reg: F4_FSIZE, layout: Layout::F4Sectors },
    ChipId { pid: 0x433, name: "STM32F401xD/xE (NUCLEO-F401RE)", flash_size_reg: F4_FSIZE, layout: Layout::F4Sectors },
    ChipId { pid: 0x431, name: "STM32F411xC/xE", flash_size_reg: F4_FSIZE, layout: Layout::F4Sectors },
    ChipId { pid: 0x458, name: "STM32F410", flash_size_reg: F4_FSIZE, layout: Layout::F4Sectors },
    ChipId { pid: 0x441, name: "STM32F412", flash_size_reg: F4_FSIZE, layout: Layout::F4Sectors },
    ChipId { pid: 0x421, name: "STM32F446", flash_size_reg: F4_FSIZE, layout: Layout::F4Sectors },
    ChipId { pid: 0x434, name: "STM32F469/F479", flash_size_reg: F4_FSIZE, layout: Layout::Unknown },
    ChipId { pid: 0x463, name: "STM32F413/F423", flash_size_reg: F4_FSIZE, layout: Layout::F4Sectors },
    ChipId { pid: 0x444, name: "STM32F03x", flash_size_reg: F0_FSIZE, layout: Layout::Pages(1024) },
    ChipId { pid: 0x445, name: "STM32F04x / F070x6", flash_size_reg: F0_FSIZE, layout: Layout::Pages(1024) },
    ChipId { pid: 0x440, name: "STM32F05x / F030x8", flash_size_reg: F0_FSIZE, layout: Layout::Pages(1024) },
    ChipId { pid: 0x448, name: "STM32F07x", flash_size_reg: F0_FSIZE, layout: Layout::Pages(2048) },
    ChipId { pid: 0x442, name: "STM32F09x / F030xC", flash_size_reg: F0_FSIZE, layout: Layout::Pages(2048) },
    ChipId { pid: 0x422, name: "STM32F302xB/C / F303xB/C / F358", flash_size_reg: F0_FSIZE, layout: Layout::Pages(2048) },
    ChipId { pid: 0x438, name: "STM32F303x6/8 / F334 / F328", flash_size_reg: F0_FSIZE, layout: Layout::Pages(2048) },
    ChipId { pid: 0x439, name: "STM32F301 / F302x6/8 / F318", flash_size_reg: F0_FSIZE, layout: Layout::Pages(2048) },
    ChipId { pid: 0x446, name: "STM32F302xD/E / F303xD/E / F398", flash_size_reg: F0_FSIZE, layout: Layout::Pages(2048) },
    ChipId { pid: 0x432, name: "STM32F37x", flash_size_reg: F0_FSIZE, layout: Layout::Pages(2048) },
    ChipId { pid: 0x449, name: "STM32F74x/F75x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x452, name: "STM32F72x/F73x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x451, name: "STM32F76x/F77x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x450, name: "STM32H74x/H75x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x416, name: "STM32L1 Cat.1", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x429, name: "STM32L1 Cat.2", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x427, name: "STM32L1 Cat.3", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x436, name: "STM32L1 Cat.4", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x437, name: "STM32L1 Cat.5/6", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x457, name: "STM32L01x/L02x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x425, name: "STM32L031/L041", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x417, name: "STM32L05x/L06x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x447, name: "STM32L07x/L08x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x464, name: "STM32L41x/L42x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x435, name: "STM32L43x/L44x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x462, name: "STM32L45x/L46x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x415, name: "STM32L47x/L48x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x461, name: "STM32L496/L4A6", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x466, name: "STM32G03x/G04x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x460, name: "STM32G07x/G08x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x456, name: "STM32G05x/G06x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x467, name: "STM32G0B1/G0C1", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x468, name: "STM32G43x/G44x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x469, name: "STM32G47x/G48x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x479, name: "STM32G49x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x495, name: "STM32WB5x", flash_size_reg: None, layout: Layout::Unknown },
    ChipId { pid: 0x497, name: "STM32WLE5", flash_size_reg: None, layout: Layout::Unknown },
];

pub fn chip_id(pid: u16) -> Option<&'static ChipId> {
    CHIP_IDS.iter().find(|c| c.pid == pid)
}

/// F2/F4 sector index and size for an offset from the flash base.
pub fn f4_sector(offset: u32) -> (u16, u32) {
    match offset {
        0..0x1_0000 => ((offset / 0x4000) as u16, 0x4000),
        0x1_0000..0x2_0000 => (4, 0x1_0000),
        _ => (5 + ((offset - 0x2_0000) / 0x2_0000) as u16, 0x2_0000),
    }
}

/// Pages/sectors that cover `[start, end)` (addresses in flash).
pub fn erase_units(layout: Layout, start: u32, end: u32) -> Option<Vec<u16>> {
    if start < FLASH_BASE || end <= start {
        return Some(vec![]);
    }
    let (a, b) = (start - FLASH_BASE, end - FLASH_BASE);
    let mut out = Vec::new();
    match layout {
        Layout::Pages(size) => {
            for p in a / size..b.div_ceil(size) {
                out.push(p as u16);
            }
        }
        Layout::F4Sectors => {
            let mut off = a;
            while off < b {
                let (s, size) = f4_sector(off);
                if out.last() != Some(&s) {
                    out.push(s);
                }
                // next sector start
                let start_of = match s {
                    0..=3 => s as u32 * 0x4000,
                    4 => 0x1_0000,
                    _ => 0x2_0000 + (s as u32 - 5) * 0x2_0000,
                };
                off = start_of + size;
            }
        }
        Layout::Unknown => return None,
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins() {
        assert_eq!(parse_pin("PA5"), Some((0, 5)));
        assert_eq!(parse_pin("pc13"), Some((2, 13)));
        assert_eq!(parse_pin("PH1"), Some((7, 1)));
        assert_eq!(parse_pin("PA16"), None);
        assert_eq!(parse_pin("A5"), None);
    }

    #[test]
    fn sectors() {
        let f = FLASH_BASE;
        assert_eq!(erase_units(Layout::F4Sectors, f, f + 100), Some(vec![0]));
        assert_eq!(erase_units(Layout::F4Sectors, f, f + 0x4001), Some(vec![0, 1]));
        assert_eq!(erase_units(Layout::F4Sectors, f, f + 0x2_0001), Some(vec![0, 1, 2, 3, 4, 5]));
        assert_eq!(erase_units(Layout::F4Sectors, f + 0x4_0000, f + 0x4_0010), Some(vec![6]));
        assert_eq!(erase_units(Layout::Pages(1024), f, f + 2049), Some(vec![0, 1, 2]));
        assert_eq!(erase_units(Layout::Unknown, f, f + 1), None);
    }

    #[test]
    fn known_ids() {
        assert!(chip_id(0x433).unwrap().name.contains("F401"));
        assert!(chip_id(0x410).unwrap().name.contains("medium"));
        assert!(chip("STM32F401RE").is_some());
        for b in BOARDS {
            let c = chip(b.chip).unwrap();
            for p in [b.led, b.tx, b.rx] {
                assert!(resolve_pin(c, p).is_ok(), "{} {}", b.name, p);
            }
            assert!(b.button.is_empty() || resolve_pin(c, b.button).is_ok(), "{}", b.name);
        }
    }

    #[test]
    fn pin_names_per_family() {
        let rp = chip("rp2040").unwrap();
        assert_eq!(resolve_pin(rp, "GP25"), Ok((0, 25)));
        assert_eq!(resolve_pin(rp, "gpio3"), Ok((0, 3)));
        assert!(resolve_pin(rp, "GP30").is_err());
        assert!(resolve_pin(rp, "PA5").unwrap_err().contains("GP15"));
        let avr = chip("atmega328p").unwrap();
        assert_eq!(resolve_pin(avr, "D13"), Ok((1, 5)));
        assert_eq!(resolve_pin(avr, "PB5"), Ok((1, 5)));
        assert_eq!(resolve_pin(avr, "D2"), Ok((3, 2)));
        assert_eq!(resolve_pin(avr, "A0"), Ok((2, 0)));
        assert!(resolve_pin(avr, "D14").is_err());
        assert!(resolve_pin(avr, "A6").is_err());
        assert!(resolve_pin(avr, "PB6").is_err());
        let c3 = chip("esp32-c3").unwrap();
        assert_eq!(resolve_pin(c3, "GPIO8"), Ok((0, 8)));
        assert!(resolve_pin(c3, "GPIO13").unwrap_err().contains("flash"));
        let e = chip("esp32").unwrap();
        assert_eq!(resolve_pin(e, "IO2"), Ok((0, 2)));
        assert!(resolve_pin(e, "GPIO24").is_err());
        let f4 = chip("f401re").unwrap();
        assert_eq!(resolve_pin(f4, "PA5"), Ok((0, 5)));
        assert!(resolve_pin(f4, "PE1").unwrap_err().contains("no port E"));
        assert_eq!(board("arduino-uno").unwrap().name, "uno");
    }
}

/// RP2040 PLL_SYS settings for `mhz`: (FBDIV, POSTDIV1, POSTDIV2) with the
/// 12 MHz crystal, VCO 750..1600 MHz (the highest VCO, as the Pico SDK's
/// vcocalc.py prefers); None when no setting gives exactly `mhz` or above 133 MHz.
pub fn rp2040_pll(mhz: u32) -> Option<(u32, u32, u32)> {
    if !(13..=133).contains(&mhz) {
        return None;
    }
    for fbdiv in (16..=320u32).rev() {
        let vco = 12 * fbdiv;
        if !(750..=1600).contains(&vco) {
            continue;
        }
        for pd1 in 1..=7u32 {
            for pd2 in 1..=pd1 {
                if vco == mhz * pd1 * pd2 {
                    return Some((fbdiv, pd1, pd2));
                }
            }
        }
    }
    None
}
