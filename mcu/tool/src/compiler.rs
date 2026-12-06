//! Fogu → `no_std` Rust, for a small subset of Fogu that fits a microcontroller.
//!
//! The source is parsed by the real Fogu parser (`fogu-core`); this module
//! walks the AST, checks types (int, bool, duration, pin, bytes and the
//! peripheral handles) and writes the `main.rs` of a firmware crate that calls
//! the runtime in `runtime/*.rs`. Anything outside the subset is an error with
//! its line.
//!
//! Integer arithmetic is lowered to `rt::add(a, b, LINE)` and friends: the
//! check and the Fogu line are in the generated code, so a runtime error needs
//! no panic machinery (no message strings or source locations in RAM, which
//! matters on the 2 KB ATmega328P).
//!
//! A program may import **modules** written in the same subset
//! (`import bme280 from "mcu/drivers/bme280"`, `import x from "./x.fg"`): each
//! one is a `Unit` with its own names; its functions and globals get the unit's
//! prefix in the generated Rust, its top-level code runs before the program's,
//! and its lines are numbered after the program's (`Unit::base`) so that errors
//! — at compile time and at run time — name the module's file and line.
//!
//! Event handlers (`pin.onEdge`, `pin.onPress`, `mcu.every`) never run inside
//! an interrupt: the interrupt only sets a bit, and `rt::poll()` (called by
//! `mcu.delay`, at the top of every loop iteration and by `mcu.poll()`) calls
//! the Fogu function in the main program. So handlers can use globals freely.

use crate::chips::{self, Board, Chip, Console, Family};
use crate::periph;
use fogu_core::runtime::ast::{BinaryOp, Block, ExportKind, Expr, ImportKind, LogicalOp, Stmt, TypeExpr, UnaryOp};
use fogu_core::runtime::{Lexer, Parser};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ty {
    Int,
    Bool,
    Dur,
    Pin,
    Adc,
    Pwm,
    I2c,
    Spi,
    /// Up to `--bytes` bytes (64 by default, 32 on the AVR; `[1, 2, 3]`, I2C/SPI data).
    Bytes,
    /// `mcu.display()` and `mcu.touch()` (boards with a TFT, ESP chips).
    Display,
    Touch,
    /// A widget of `mcu.ui` (button, slider, …).
    Widget,
    /// `mcu.timer(...)`.
    Timer,
    /// Channels (by element type), atomics and mutexes of `mcu.channel` / `mcu.atomic` / `mcu.mutex`.
    ChanInt,
    ChanStr,
    ChanBytes,
    Atomic,
    Mutex,
    /// A task of `mcu.task` / `fg f()`.
    Task,
    /// `mcu.sd()` (a microSD card) and a file opened on it.
    Sd,
    File,
    /// Network handles (ESP chips): a TCP stream, a UDP socket, an HTTP request
    /// (server side) and response (client side), a WebSocket server and
    /// connection, an MQTT client, ESP-NOW.
    Tcp,
    Udp,
    Req,
    Resp,
    WsServer,
    Ws,
    Mqtt,
    EspNow,
    /// A UART beyond the console (`mcu.uart`).
    Uart,
    /// `mcu.watchdog(timeout)`.
    Watchdog,
    /// `mcu.usb.keyboard()` / `mcu.usb.mouse()`.
    Keyboard,
    Mouse,
    /// `mcu.rfid.mfrc522(...)` / `mcu.rfid.pn532(...)`.
    Rfid,
    /// `mcu.lora(...)`.
    Lora,
    /// `mcu.zigbee.xbee(...)`.
    Zigbee,
    /// `mcu.table([...])`: constant bytes kept in flash (fonts, lookup tables).
    Table,
    Unit,
    /// A string of up to `--text` bytes (64 by default, 32 on the AVR).
    Str,
}

impl Ty {
    fn rust(self) -> &'static str {
        match self {
            Ty::Int | Ty::Dur => "i32",
            Ty::Bool => "bool",
            Ty::Pin => "rt::Pin",
            Ty::Adc => "rt::Analog",
            Ty::Pwm => "rt::Pwm",
            Ty::I2c => "rt::I2c",
            Ty::Spi => "rt::Spi",
            Ty::Bytes => "rt::Bytes",
            Ty::Display => "rt::Display",
            Ty::Touch => "rt::Touch",
            Ty::Widget => "rt::Widget",
            Ty::Timer => "rt::Timer",
            Ty::ChanInt | Ty::ChanStr | Ty::ChanBytes => "rt::Chan",
            Ty::Atomic => "rt::Atomic",
            Ty::Mutex => "rt::Mutex",
            Ty::Task => "rt::TaskHandle",
            Ty::Sd => "rt::Sd",
            Ty::File => "rt::File",
            Ty::Tcp => "rt::Tcp",
            Ty::Udp => "rt::Udp",
            Ty::Req => "rt::Req",
            Ty::Resp => "rt::Resp",
            Ty::WsServer => "rt::WsServer",
            Ty::Ws => "rt::Ws",
            Ty::Mqtt => "rt::Mqtt",
            Ty::EspNow => "rt::EspNow",
            Ty::Uart => "rt::UartPort",
            Ty::Watchdog => "rt::Watchdog",
            Ty::Keyboard => "rt::Keyboard",
            Ty::Mouse => "rt::Mouse",
            Ty::Rfid => "rt::Rfid",
            Ty::Lora => "rt::Lora",
            Ty::Zigbee => "rt::Zigbee",
            Ty::Table => "rt::Table",
            Ty::Unit => "()",
            Ty::Str => "rt::Str",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Ty::Int => "int",
            Ty::Bool => "bool",
            Ty::Dur => "duration",
            Ty::Pin => "pin",
            Ty::Adc => "adc",
            Ty::Pwm => "pwm",
            Ty::I2c => "i2c",
            Ty::Spi => "spi",
            Ty::Bytes => "bytes",
            Ty::Display => "display",
            Ty::Touch => "touch",
            Ty::Widget => "widget",
            Ty::Timer => "timer",
            Ty::ChanInt => "channel of int",
            Ty::ChanStr => "channel of str",
            Ty::ChanBytes => "channel of bytes",
            Ty::Atomic => "atomic",
            Ty::Mutex => "mutex",
            Ty::Task => "task",
            Ty::Sd => "sd",
            Ty::File => "file",
            Ty::Tcp => "tcp",
            Ty::Udp => "udp",
            Ty::Req => "request",
            Ty::Resp => "response",
            Ty::WsServer => "wsServer",
            Ty::Ws => "websocket",
            Ty::Mqtt => "mqtt",
            Ty::EspNow => "espnow",
            Ty::Uart => "uart",
            Ty::Watchdog => "watchdog",
            Ty::Keyboard => "keyboard",
            Ty::Mouse => "mouse",
            Ty::Rfid => "rfid",
            Ty::Lora => "lora",
            Ty::Zigbee => "zigbee",
            Ty::Table => "table",
            Ty::Unit => "nothing (nil)",
            Ty::Str => "str",
        }
    }
    fn default_value(self) -> &'static str {
        match self {
            Ty::Int | Ty::Dur => "0",
            Ty::Bool => "false",
            Ty::Pin => "rt::Pin::NONE",
            Ty::Adc => "rt::Analog::NONE",
            Ty::Pwm => "rt::Pwm::NONE",
            Ty::I2c => "rt::I2c::NONE",
            Ty::Spi => "rt::Spi::NONE",
            Ty::Bytes => "rt::Bytes::EMPTY",
            Ty::Str => "rt::Str::EMPTY",
            Ty::Display => "rt::Display::NONE",
            Ty::Touch => "rt::Touch::NONE",
            Ty::Widget => "rt::Widget::NONE",
            Ty::Timer => "rt::Timer::NONE",
            Ty::ChanInt | Ty::ChanStr | Ty::ChanBytes => "rt::Chan::NONE",
            Ty::Atomic => "rt::Atomic::NONE",
            Ty::Mutex => "rt::Mutex::NONE",
            Ty::Task => "rt::TaskHandle::NONE",
            Ty::Sd => "rt::Sd::NONE",
            Ty::File => "rt::File::NONE",
            Ty::Tcp => "rt::Tcp::NONE",
            Ty::Udp => "rt::Udp::NONE",
            Ty::Req => "rt::Req::NONE",
            Ty::Resp => "rt::Resp::NONE",
            Ty::WsServer => "rt::WsServer::NONE",
            Ty::Ws => "rt::Ws::NONE",
            Ty::Mqtt => "rt::Mqtt::NONE",
            Ty::EspNow => "rt::EspNow::NONE",
            Ty::Uart => "rt::UartPort::NONE",
            Ty::Watchdog => "rt::Watchdog::NONE",
            Ty::Keyboard => "rt::Keyboard::NONE",
            Ty::Mouse => "rt::Mouse::NONE",
            Ty::Rfid => "rt::Rfid::NONE",
            Ty::Lora => "rt::Lora::NONE",
            Ty::Zigbee => "rt::Zigbee::NONE",
            Ty::Table => "rt::Table::NONE",
            _ => "()",
        }
    }
}

/// Names of the `mcu` module members.
const MCU_MEMBERS: &[&str] = &[
    "pin", "led", "button", "delay", "delayMs", "delayUs", "millis", "micros", "serial", "adc", "pwm", "i2c", "spi", "bytes",
    "temperature", "every", "poll", "display", "touch", "rgb", "analog", "timer", "elapsed", "delayMicros", "spawn", "coreId", "cores", "coreRunning", "channel", "atomic", "mutex", "task", "yield", "tasks", "taskInfo", "tasksSupported", "wifi", "net", "http", "websocket", "mqtt", "espnow", "ui", "sd", "fs", "storage", "uart", "crc16", "reset", "resetReason", "watchdog", "deepSleep", "usb", "rfid", "lora", "ble", "zigbee", "critical", "interrupts", "inInterrupt", "isrQueue", "handled", "missed", "delayUntil", "cpuMain", "table",
];

/// `mcu.<namespace>.<call>(…)` namespaces of the network API.
const NET_NS: &[&str] = &["wifi", "net", "http", "websocket", "mqtt", "espnow"];

/// Capacity of a `bytes` value (keep in sync with `rt::Bytes`).
/// Number of event handlers (bits of the pending mask).
const MAX_HANDLERS: usize = 32;

#[derive(Clone)]
struct Var {
    rust: String,
    ty: Ty,
    mutable: bool,
    /// For a `const` pin: which pin it is (needed by mcu.pwm / mcu.adc at compile time).
    pin: Option<periph::P>,
    /// The range every value of the variable is known to be in: a global with
    /// a sized annotation (each write is checked), a sized constant.
    range: Option<(i32, i32)>,
    /// The Rust type of the static a sized global is stored in (`u8`, `i16`…);
    /// `None`: an `i32` (or the type's own Rust type).
    store: Option<&'static str>,
}

impl Var {
    fn plain(rust: String, ty: Ty, mutable: bool, pin: Option<periph::P>) -> Var {
        Var { rust, ty, mutable, pin, range: None, store: None }
    }

    /// The variable as a value: a sized global widens to the i32 all the
    /// arithmetic uses.
    fn read(&self) -> String {
        match self.store {
            Some(_) => format!("({} as i32)", self.rust),
            None => self.rust.clone(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Pending,
    Compiling,
    Done,
}

struct Func {
    /// The name shown in messages (`read`, or `bme280.read` for a module's function).
    name: String,
    /// The Rust name after `f_` (a module's functions carry the module's prefix).
    rust: String,
    /// The source file it belongs to (index into `units`; 0 is the program).
    unit: usize,
    params: Vec<(String, Ty)>,
    /// `None` while unknown (no annotation and no `return value` seen yet).
    ret: Option<Ty>,
    ret_declared: bool,
    /// Ranges of sized annotations (`fn f(x: uint8): int16`): arguments are
    /// checked at the call, the result where it is returned.
    ret_range: Option<(i32, i32)>,
    param_ranges: Vec<Option<(i32, i32)>>,
    body: Block,
    line: u32,
    state: State,
    code: Vec<(String, u32)>,
    /// The first call that waits or uses a shared bus (line, what): not
    /// allowed in an immediate handler.
    blocks: Option<(u32, String)>,
    /// The first use of a peripheral or service that belongs to the main core.
    shared: Option<(u32, String)>,
    /// Functions this one calls.
    calls: Vec<usize>,
    /// Mutable globals it reads or writes.
    globals: Vec<String>,
}

/// Per-function compilation state.
struct Cx {
    scopes: Vec<HashMap<String, Var>>,
    out: Vec<(String, u32)>,
    indent: usize,
    line: u32,
    loops: u32,
    /// Index into `funcs`, or `None` for the top level (`main`).
    func: Option<usize>,
    /// Added to the line markers of the unit being compiled (see `Unit::base`).
    base: u32,
}

impl Cx {
    fn emit(&mut self, s: impl AsRef<str>) {
        let pad = "    ".repeat(self.indent);
        self.out.push((format!("{}{}", pad, s.as_ref()), self.line));
    }
    fn top_level(&self) -> bool {
        self.func.is_none() && self.scopes.is_empty()
    }
}

/// A source file: the program (unit 0) or an imported module.
struct Unit {
    /// The name errors show: `app.fg`, `mcu/drivers/bme280.fg`, `mydriver.fg`.
    file: String,
    /// What identifies the file (a module imported twice is compiled once).
    key: String,
    /// Its lines are numbered `base + 1 ..= base + lines` in the generated code
    /// and in `Cx::line` (0 for the program), so one u16 names file and line.
    base: u32,
    lines: u32,
    /// Prefix of its functions and globals in Rust: empty for the program,
    /// `1bme280_` for a module. It starts with a digit, which no Fogu name
    /// can, so no name of the program or of another module can equal it.
    prefix: String,
    /// The module's short name (`bme280`), for messages.
    short: String,
    /// Its names while another unit is being compiled.
    ns: Ns,
}

/// The names of one unit.
#[derive(Default)]
struct Ns {
    module: Vec<String>,
    members: HashMap<String, String>,
    globals: HashMap<String, Var>,
    fn_index: HashMap<String, usize>,
    imports: HashMap<String, usize>,
    exports: HashSet<String>,
}

/// A module's source, as a loader found it.
pub struct ModuleSource {
    /// What identifies the file: a path on disk, or `mcu/drivers/name.fg`.
    pub key: String,
    /// The name errors show.
    pub name: String,
    pub text: String,
}

/// Finds the module an `import … from "path"` names; `from` is the key of the
/// importing file (for relative paths).
pub type Loader<'a> = &'a dyn Fn(&str, &str) -> Result<ModuleSource, String>;

struct Compiler<'a> {
    chip: &'a Chip,
    board: &'a Board,
    loader: Loader<'a>,
    /// The program (0) and the modules it imports, in the order they were loaded.
    units: Vec<Unit>,
    /// The unit whose code is being compiled: its names are in `module`,
    /// `members`, `globals`, `fn_index`, `imports` and `exports` below.
    cur: usize,
    /// Modules being loaded (an import cycle is an error).
    loading: Vec<usize>,
    /// Modules imported by the current unit: alias → unit.
    imports: HashMap<String, usize>,
    /// Names the current unit exports.
    exports: HashSet<String>,
    /// The top-level code of the modules, in import order: it runs first in `main`.
    prelude: Vec<(String, u32)>,
    /// The function of each handler slot.
    handler_fns: Vec<usize>,
    /// `mcu.table([...])` values: Rust statics appended to main.rs.
    tables: Vec<String>,
    /// Aliases of the `mcu` module (`import mcu from "mcu"`).
    module: Vec<String>,
    /// `import { delay as wait } from "mcu"` → wait → delay.
    members: HashMap<String, String>,
    globals: HashMap<String, Var>,
    global_order: Vec<(String, Ty, Option<&'static str>)>,
    funcs: Vec<Func>,
    fn_index: HashMap<String, usize>,
    /// Rust function called for each handler slot.
    handlers: Vec<String>,
    /// Pins watched by `onChange` / `onClick` / `onDblClick` (the runtime's table size).
    gestures: usize,
    /// Per handler slot: runs inside the interrupt (`{ immediate: true }`), with the line.
    immediate: Vec<Option<u32>>,
    anon: usize,
    features: Features,
    /// Display set-up as Rust items for main.rs (when the program uses one).
    display_items: Vec<String>,
    /// The program creates widgets (mcu.ui).
    ui_used: bool,
    /// Hardware PWM timer units used, and whether `mcu.timer` is used (they may conflict).
    pwm_units: Vec<u8>,
    timers_used: bool,
    /// Functions given to `mcu.spawn` (they run on the second core), with the line.
    spawned: Vec<(usize, u32)>,
    /// Mutable globals the top-level code touches, and the functions it calls.
    main_globals: Vec<String>,
    main_calls: Vec<usize>,
    core1_stack: u32,
    /// Tasks created (`mcu.task` / `fg`): their stack sizes, for the pool.
    task_stacks: Vec<u32>,
    /// UARTs opened with `mcu.uart` (the runtime has slots for two).
    uarts: usize,
    /// `mcu.usb.keyboard()` / `mcu.usb.mouse()` used: the console's USB device gets those interfaces.
    usb_keyboard: bool,
    usb_mouse: bool,
    /// Functions run by `mcu.critical(f)`: no waits inside (checked like immediate handlers).
    critical_fns: Vec<u32>,
    /// STM32: the EXTI line each pin number takes (one per number) → the pin that has it.
    exti_lines: HashMap<u8, periph::P>,
}

/// Parts of the runtime (and crates) a program needs beyond the basics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Features {
    /// `mcu.display()` / `mcu.touch()`: runtime/esp_display.rs, mipidsi, embedded-graphics.
    pub display: bool,
    /// Wi-Fi, sockets, HTTP, WebSocket, MQTT, ESP-NOW: runtime/esp_net.rs, esp-radio, smoltcp.
    pub net: bool,
    /// `mcu.sd()`: runtime/sd.rs, embedded-sdmmc, embedded-hal.
    pub sd: bool,
    /// `mcu.fs` / `mcu.storage`: runtime/fs_core.rs + fs.rs (esp-storage on the ESP chips).
    pub fs: bool,
    /// `mcu.spawn` / channels / atomics / mutexes: runtime/cores.rs.
    pub cores: bool,
    /// `mcu.task` / `fg f()`: runtime/tasks.rs (esp-rtos on the ESP chips).
    pub tasks: bool,
    /// `mcu.uart(...)`: runtime/uart.rs (a UART beyond the console, RS-485).
    pub uart: bool,
    /// `mcu.usb.keyboard()` / `mcu.usb.mouse()`: runtime/usb_hid.rs (usbd-hid).
    pub usb: bool,
    /// `mcu.rfid.*`: runtime/rfid.rs (MFRC522 over SPI, PN532 over I2C).
    pub rfid: bool,
    /// `mcu.lora(...)`: runtime/lora.rs (SX1276/SX1278 over SPI).
    pub lora: bool,
    /// `mcu.ble.*`: runtime/esp_ble.rs (esp-radio's BLE controller, raw HCI).
    pub ble: bool,
    /// `mcu.zigbee.xbee(...)`: runtime/zigbee.rs (XBee API frames on a second UART).
    pub zigbee: bool,
}

/// Result of compiling a program.
pub struct Output {
    /// The complete `src/main.rs`.
    pub main_rs: String,
    pub features: Features,
}

/// Parses `source` with the Fogu parser and compiles it.
/// Modules are looked up in the library (`mcu/drivers/…`) only; a program on
/// disk is compiled with [`compile_at`], which also finds `./relative.fg`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn compile(source: &str, file: &str, chip: &Chip, board: &Board) -> Result<Output, String> {
    compile_at(source, file, None, chip, board)
}

/// Compiles the program `file` that lives in `dir` (modules imported with a
/// relative path are read from there).
pub fn compile_at(source: &str, file: &str, dir: Option<&Path>, chip: &Chip, board: &Board) -> Result<Output, String> {
    let main_key = match dir {
        Some(d) if !d.as_os_str().is_empty() => d.join(file).to_string_lossy().replace('\\', "/"),
        Some(_) => format!("./{}", file),
        None => file.to_string(),
    };
    // the program's folder, as the start of its modules' keys (errors show the rest)
    let main_dir = dir.map(|_| match main_key.rfind('/') {
        Some(i) => main_key[..i + 1].to_string(),
        None => String::new(),
    });
    let loader = move |path: &str, from: &str| disk_loader(path, from, main_dir.as_deref());
    compile_with(source, file, &main_key, chip, board, &loader)
}

/// The drivers that ship with the library, built into the tool: used when the
/// library folder is not next to the tool (see [`lib_root`]).
pub const EMBEDDED: &[(&str, &str)] = &[
    // one line per file of drivers/ (the test `library_drivers_are_found_and_built_in` checks the list)
    ("mcu/drivers/ads1115.fg", include_str!("../../drivers/ads1115.fg")),
    ("mcu/drivers/adxl345.fg", include_str!("../../drivers/adxl345.fg")),
    ("mcu/drivers/aht20.fg", include_str!("../../drivers/aht20.fg")),
    ("mcu/drivers/at24c.fg", include_str!("../../drivers/at24c.fg")),
    ("mcu/drivers/bh1750.fg", include_str!("../../drivers/bh1750.fg")),
    ("mcu/drivers/bits.fg", include_str!("../../drivers/bits.fg")),
    ("mcu/drivers/bme280.fg", include_str!("../../drivers/bme280.fg")),
    ("mcu/drivers/bmp180.fg", include_str!("../../drivers/bmp180.fg")),
    ("mcu/drivers/dht.fg", include_str!("../../drivers/dht.fg")),
    ("mcu/drivers/ds1307.fg", include_str!("../../drivers/ds1307.fg")),
    ("mcu/drivers/ds18b20.fg", include_str!("../../drivers/ds18b20.fg")),
    ("mcu/drivers/ds3231.fg", include_str!("../../drivers/ds3231.fg")),
    ("mcu/drivers/encoder.fg", include_str!("../../drivers/encoder.fg")),
    ("mcu/drivers/font5x7.fg", include_str!("../../drivers/font5x7.fg")),
    ("mcu/drivers/hc595.fg", include_str!("../../drivers/hc595.fg")),
    ("mcu/drivers/hcsr04.fg", include_str!("../../drivers/hcsr04.fg")),
    ("mcu/drivers/hd44780.fg", include_str!("../../drivers/hd44780.fg")),
    ("mcu/drivers/ht16k33.fg", include_str!("../../drivers/ht16k33.fg")),
    ("mcu/drivers/htu21d.fg", include_str!("../../drivers/htu21d.fg")),
    ("mcu/drivers/hx711.fg", include_str!("../../drivers/hx711.fg")),
    ("mcu/drivers/ina219.fg", include_str!("../../drivers/ina219.fg")),
    ("mcu/drivers/keypad.fg", include_str!("../../drivers/keypad.fg")),
    ("mcu/drivers/lcd.fg", include_str!("../../drivers/lcd.fg")),
    ("mcu/drivers/max31855.fg", include_str!("../../drivers/max31855.fg")),
    ("mcu/drivers/max6675.fg", include_str!("../../drivers/max6675.fg")),
    ("mcu/drivers/max7219.fg", include_str!("../../drivers/max7219.fg")),
    ("mcu/drivers/mcp23017.fg", include_str!("../../drivers/mcp23017.fg")),
    ("mcu/drivers/mcp3008.fg", include_str!("../../drivers/mcp3008.fg")),
    ("mcu/drivers/mcp4725.fg", include_str!("../../drivers/mcp4725.fg")),
    ("mcu/drivers/mpu6050.fg", include_str!("../../drivers/mpu6050.fg")),
    ("mcu/drivers/nrf24l01.fg", include_str!("../../drivers/nrf24l01.fg")),
    ("mcu/drivers/onewire.fg", include_str!("../../drivers/onewire.fg")),
    ("mcu/drivers/pca9685.fg", include_str!("../../drivers/pca9685.fg")),
    ("mcu/drivers/pcf8574.fg", include_str!("../../drivers/pcf8574.fg")),
    ("mcu/drivers/servo.fg", include_str!("../../drivers/servo.fg")),
    ("mcu/drivers/sht31.fg", include_str!("../../drivers/sht31.fg")),
    ("mcu/drivers/ssd1306.fg", include_str!("../../drivers/ssd1306.fg")),
    ("mcu/drivers/stepper.fg", include_str!("../../drivers/stepper.fg")),
    ("mcu/drivers/tm1637.fg", include_str!("../../drivers/tm1637.fg")),
    ("mcu/drivers/uln2003.fg", include_str!("../../drivers/uln2003.fg")),
];

/// The folder of the `mcu` library: `$FOGU_MCU_LIB`, or the nearest folder
/// above the tool that has `fogu.json` and `drivers/` (the tool is in
/// `<lib>/bin/` when installed and in `<lib>/tool/target/release/` when built).
pub fn lib_root() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("FOGU_MCU_LIB") {
        return Some(PathBuf::from(d));
    }
    let exe = std::env::current_exe().ok()?;
    exe.ancestors().skip(1).take(6).find(|d| d.join("fogu.json").is_file() && d.join("drivers").is_dir()).map(|d| d.to_path_buf())
}

/// `a/b/../c/./d` → `a/c/d` (no file system access).
fn normalize(path: &str) -> String {
    let mut out: Vec<&str> = vec![];
    for (i, part) in path.split('/').enumerate() {
        match part {
            "." if i > 0 => {}
            ".." if matches!(out.last(), Some(p) if *p != ".." && *p != "." && !p.is_empty()) => {
                out.pop();
            }
            p => out.push(p),
        }
    }
    out.join("/")
}

/// The loader of the tool: `mcu/…` is a module of the library (from its folder,
/// else the copy built into the tool), `./…` and `../…` are files next to the
/// importing file.
fn disk_loader(path: &str, from: &str, main_dir: Option<&str>) -> Result<ModuleSource, String> {
    let with_ext = if path.ends_with(".fg") { path.to_string() } else { format!("{}.fg", path) };
    let relative = path.starts_with("./") || path.starts_with("../");
    let key = if relative {
        let dir = match from.rfind('/') {
            Some(i) => &from[..i],
            None => ".",
        };
        normalize(&format!("{}/{}", dir, with_ext))
    } else if path.starts_with("mcu/") {
        normalize(&with_ext)
    } else {
        return Err(format!(
            "only `import mcu from \"mcu\"`, the library's modules (\"mcu/drivers/bme280\") and your own modules (\"./file.fg\") are available on a microcontroller (found \"{}\")",
            path
        ));
    };
    if let Some(rest) = key.strip_prefix("mcu/") {
        // a module of the library (also when another library module imports it relatively)
        if let Some(root) = lib_root() {
            if let Ok(text) = std::fs::read_to_string(root.join(rest)) {
                return Ok(ModuleSource { name: key.clone(), key, text });
            }
        }
        if let Some((_, text)) = EMBEDDED.iter().find(|(k, _)| *k == key) {
            return Ok(ModuleSource { name: key.clone(), key, text: text.to_string() });
        }
        let known: Vec<&str> = EMBEDDED.iter().filter_map(|(k, _)| k.strip_prefix("mcu/drivers/")).map(|k| k.trim_end_matches(".fg")).collect();
        return Err(format!("the mcu library has no module \"{}\" (drivers: {})", path, known.join(", ")));
    }
    let Some(main_dir) = main_dir else {
        return Err(format!("\"{}\": a relative import needs the program's folder (build the .fg file from disk)", path));
    };
    match std::fs::read_to_string(&key) {
        Ok(text) => {
            // shown as the path from the program's folder: lib/sensor.fg
            let name = key.strip_prefix(main_dir).unwrap_or(&key).to_string();
            Ok(ModuleSource { name, key, text })
        }
        Err(e) => Err(format!("cannot read the module \"{}\" ({}): {}", path, key, e)),
    }
}

/// Compiles a program whose modules come from `loader` (the tests give sources in memory).
pub fn compile_with(source: &str, file: &str, key: &str, chip: &Chip, board: &Board, loader: Loader) -> Result<Output, String> {
    let tokens = Lexer::new(source).tokenize().map_err(|e| format!("{}: {}", file, e))?;
    let program = Parser::new(tokens).parse_program().map_err(|e| format!("{}: {}", file, e))?;
    let lines = source.lines().count() as u32 + 1;
    let mut c = Compiler {
        chip,
        board,
        loader,
        units: vec![Unit { file: file.to_string(), key: key.to_string(), base: 0, lines, prefix: String::new(), short: String::new(), ns: Ns::default() }],
        cur: 0,
        loading: vec![],
        imports: HashMap::new(),
        exports: HashSet::new(),
        prelude: vec![],
        handler_fns: vec![],
        tables: vec![],
        module: vec![],
        members: HashMap::new(),
        globals: HashMap::new(),
        global_order: vec![],
        funcs: vec![],
        fn_index: HashMap::new(),
        handlers: vec![],
        gestures: 0,
        immediate: vec![],
        anon: 0,
        features: Features::default(),
        display_items: vec![],
        ui_used: false,
        pwm_units: vec![],
        timers_used: false,
        spawned: vec![],
        main_globals: vec![],
        main_calls: vec![],
        core1_stack: 8192,
        task_stacks: vec![],
        uarts: 0,
        usb_keyboard: false,
        usb_mouse: false,
        critical_fns: vec![],
        exti_lines: HashMap::new(),
    };
    c.program(&program)
}

fn push(lines: &mut Vec<(String, u32)>, s: &str) {
    lines.push((s.to_string(), 0));
}

/// A Rust byte-string literal (`b"..."`) for `s`, escaping what a byte string cannot hold.
fn byte_lit(s: &str) -> String {
    let mut o = String::from("b\"");
    for &b in s.as_bytes() {
        match b {
            b'"' => o.push_str("\\\""),
            b'\\' => o.push_str("\\\\"),
            0x20..=0x7E => o.push(b as char),
            _ => o.push_str(&format!("\\x{:02X}", b)),
        }
    }
    o.push('"');
    o
}

/// The Fogu line as the u16 the runtime's checks take.
fn l16(line: u32) -> u32 {
    line.min(u16::MAX as u32)
}

fn ident_ok(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn op_str(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Rem => "%",
        BinaryOp::Pow => "**",
        BinaryOp::Eq => "==",
        BinaryOp::Ne => "!=",
        BinaryOp::Lt => "<",
        BinaryOp::Le => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::Ge => ">=",
        BinaryOp::BitAnd => "&",
        BinaryOp::BitOr => "|",
        BinaryOp::BitXor => "^",
        BinaryOp::Shl => "<<",
        BinaryOp::Shr => ">>",
    }
}

/// What `range_of` answers for `char` (not a range: no int range has lo > hi).
pub(crate) const CHAR_CHECK: (i32, i32) = (1, 0);

/// The long name of a sized type: `u8` is `uint8`, `i16` is `int16`… (the short
/// names of Fogu 0.8.2); any other name is returned as it is.
pub(crate) fn sized_name(name: &str) -> &str {
    match name {
        "i8" => "int8",
        "i16" => "int16",
        "i32" => "int32",
        "i64" => "int64",
        "u8" => "uint8",
        "u16" => "uint16",
        "u32" => "uint32",
        "u64" => "uint64",
        "f32" => "float32",
        "f64" => "float64",
        n => n,
    }
}

/// The Rust type a global with this sized annotation is stored in: the RAM it
/// takes is the type's size (1, 2 or 4 bytes). `None`: an `i32`.
pub(crate) fn sized_store(name: &str) -> Option<&'static str> {
    match sized_name(name) {
        "int8" => Some("i8"),
        "uint8" | "byte" => Some("u8"),
        "int16" => Some("i16"),
        "uint16" => Some("u16"),
        "uint32" | "uint" | "uintptr" => Some("u32"),
        _ => None,
    }
}

/// Is every value of `inner` also in `outer`?
fn within(inner: (i32, i32), outer: (i32, i32)) -> bool {
    inner != CHAR_CHECK && outer != CHAR_CHECK && inner.0 >= outer.0 && inner.1 <= outer.1
}

/// The range of a sized integer type on a microcontroller, where an int has
/// 32 bits: `Ok(None)` for `int32` / `rune` (every int fits), an error for
/// the types that need 64 bits or floats.
pub(crate) fn sized_range(name: &str) -> Option<Result<Option<(i32, i32)>, &'static str>> {
    Some(match sized_name(name) {
        "int8" => Ok(Some((i8::MIN as i32, i8::MAX as i32))),
        "int16" => Ok(Some((i16::MIN as i32, i16::MAX as i32))),
        "int32" | "rune" => Ok(None),
        "uint8" | "byte" => Ok(Some((0, u8::MAX as i32))),
        "uint16" => Ok(Some((0, u16::MAX as i32))),
        // an int has 32 bits here: the unsigned 32-bit types hold 0..2147483647
        "uint32" | "uint" | "uintptr" => Ok(Some((0, i32::MAX))),
        "int64" | "uint64" => Err("needs 64 bits (ints are 32-bit on a microcontroller: use int32 or uint32)"),
        "float32" | "float64" => Err("is a float (floats are not supported: use ints, e.g. millivolts instead of volts)"),
        _ => return None,
    })
}

/// What a construct outside the subset is called, for error messages.
fn unsupported_expr(e: &Expr) -> &'static str {
    match e {
        Expr::Float(_) => "floats are not supported (ints are 32-bit; use ints, e.g. millivolts instead of volts)",
        Expr::Nil => "nil is not supported",
        Expr::List(_) => "lists are not supported",
        Expr::Map(_) => "maps are not supported",
        Expr::Index { .. } => "indexing is not supported",
        Expr::OptAccess { .. } | Expr::OptChain(_) => "'?.' is not supported",
        Expr::New { .. } => "structs are not supported",
        Expr::Fn { .. } => "closures / arrow functions are not supported (declare a top-level fn)",
        Expr::Chan { .. } | Expr::Recv { .. } => "channels are not supported",
        Expr::Match { .. } => "match is not supported (use if / else)",
        Expr::Try { .. } => "'?' error propagation is not supported",
        Expr::Range { .. } => "a range is only allowed in 'for i in a..b'",
        _ => "this expression is not supported",
    }
}

impl<'a> Compiler<'a> {
    /// The unit a line number of the generated program belongs to.
    fn unit_of_line(&self, line: u32) -> usize {
        self.units.iter().rposition(|u| line > u.base).unwrap_or(0)
    }

    fn err(&self, line: u32, msg: impl AsRef<str>) -> String {
        if line > 0 {
            let u = &self.units[self.unit_of_line(line)];
            format!("{}:{}: {}", u.file, line - u.base, msg.as_ref())
        } else {
            format!("{}: {}", self.units[self.cur].file, msg.as_ref())
        }
    }

    // ---- units (the program and its modules) ---------------------------------

    /// Makes unit `k` the current one (its names become the visible ones);
    /// returns the unit that was current.
    fn enter(&mut self, k: usize) -> usize {
        let prev = self.cur;
        if k != prev {
            self.swap_ns(prev);
            self.swap_ns(k);
            self.cur = k;
        }
        prev
    }

    fn swap_ns(&mut self, k: usize) {
        let ns = &mut self.units[k].ns;
        std::mem::swap(&mut self.module, &mut ns.module);
        std::mem::swap(&mut self.members, &mut ns.members);
        std::mem::swap(&mut self.globals, &mut ns.globals);
        std::mem::swap(&mut self.fn_index, &mut ns.fn_index);
        std::mem::swap(&mut self.imports, &mut ns.imports);
        std::mem::swap(&mut self.exports, &mut ns.exports);
    }

    /// The module an expression names (`bme280` after `import bme280 from …`),
    /// unless a variable of that name hides it.
    fn import_of(&self, cx: &Cx, e: &Expr) -> Option<usize> {
        match e {
            Expr::Ident(n) if self.lookup(cx, n).is_none() => self.imports.get(&n.text).copied(),
            _ => None,
        }
    }

    /// A function used as a value (a handler, a task): `name` or `module.name`.
    fn fn_ref(&self, cx: &Cx, e: &Expr) -> Option<usize> {
        match e {
            Expr::Ident(n) if self.lookup(cx, n).is_none() => self.fn_index.get(&n.text).copied(),
            Expr::Access { target, field } => {
                let k = self.import_of(cx, target)?;
                let ns = &self.units[k].ns;
                if ns.exports.contains(field.as_str()) { ns.fn_index.get(field.as_str()).copied() } else { None }
            }
            _ => None,
        }
    }

    /// What module `k` exports, for messages.
    fn exported(&self, k: usize) -> String {
        let mut names: Vec<&str> = self.units[k].ns.exports.iter().map(|s| s.as_str()).collect();
        names.sort();
        if names.is_empty() { "it exports nothing".to_string() } else { format!("exported: {}", names.join(", ")) }
    }

    /// An exported function of module `k`.
    fn module_fn(&self, line: u32, k: usize, alias: &str, name: &str) -> Result<usize, String> {
        let ns = &self.units[k].ns;
        match ns.fn_index.get(name) {
            Some(&fi) if ns.exports.contains(name) => Ok(fi),
            Some(_) => Err(self.err(line, format!("'{}' is private to the module {} (only what it declares with export can be used outside)", name, self.units[k].file))),
            None if ns.globals.contains_key(name) => Err(self.err(line, format!("'{}.{}' is a variable, not a function", alias, name))),
            None => Err(self.err(line, format!("the module {} has no function '{}' ({})", self.units[k].file, name, self.exported(k)))),
        }
    }

    /// An exported variable or constant of module `k`.
    fn module_var(&self, line: u32, k: usize, alias: &str, name: &str) -> Result<Var, String> {
        let ns = &self.units[k].ns;
        match ns.globals.get(name) {
            Some(v) if ns.exports.contains(name) => Ok(v.clone()),
            Some(_) => Err(self.err(line, format!("'{}' is private to the module {} (only what it declares with export can be used outside)", name, self.units[k].file))),
            None if ns.fn_index.contains_key(name) => Err(self.err(line, format!("'{}.{}' is a function: call it, {}.{}(…)", alias, name, alias, name))),
            None => Err(self.err(line, format!("the module {} has no '{}' ({})", self.units[k].file, name, self.exported(k)))),
        }
    }

    /// Loads (once) and compiles the module `path` names; returns its unit.
    fn load_module(&mut self, line: u32, path: &str) -> Result<usize, String> {
        let from = self.units[self.cur].key.clone();
        let src = (self.loader)(path, &from).map_err(|e| self.err(line, e))?;
        if let Some(k) = self.units.iter().position(|u| u.key == src.key) {
            if k == self.cur || self.loading.contains(&k) || k == 0 {
                return Err(self.err(line, format!("import cycle: {} is being imported already (a module cannot import itself, directly or through another one)", self.units[k].file)));
            }
            return Ok(k);
        }
        let tokens = Lexer::new(&src.text).tokenize().map_err(|e| format!("{}: {}", src.name, e))?;
        let program = Parser::new(tokens).parse_program().map_err(|e| format!("{}: {}", src.name, e))?;
        let k = self.units.len();
        let last = &self.units[k - 1];
        let base = last.base + last.lines;
        let lines = src.text.lines().count() as u32 + 1;
        if base + lines > u16::MAX as u32 {
            return Err(self.err(line, "the program and its modules have more than 65535 lines together"));
        }
        let stem = Path::new(&src.name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let short: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        self.units.push(Unit { file: src.name, key: src.key, base, lines, prefix: format!("{}{}_", k, short), short, ns: Ns::default() });
        let prev = self.enter(k);
        self.loading.push(k);
        let r = self.module_body(&program);
        self.loading.pop();
        self.enter(prev);
        r?;
        Ok(k)
    }

    /// A module: its imports and function signatures, then its top-level code
    /// (which runs before the program's, in import order), then every function
    /// (so that an unsupported construct is reported even in an unused one).
    fn module_body(&mut self, program: &[Stmt]) -> Result<(), String> {
        let k = self.cur;
        let base = self.units[k].base;
        let first_fn = self.funcs.len();
        let mut line = base;
        for s in program {
            match s {
                Stmt::Line(l) => line = base + *l,
                Stmt::Import { kind, path } => self.import(line, kind, path)?,
                Stmt::FnDecl { name, params, body } => self.declare_fn(line, name, params, body)?,
                Stmt::Export(e) => match &**e {
                    ExportKind::Fn { name, params, body } => {
                        self.declare_fn(line, name, params, body)?;
                        self.exports.insert(name.to_string());
                    }
                    ExportKind::Let { name, .. } => {
                        self.exports.insert(name.to_string());
                    }
                    _ => return Err(self.err(line, "a module exports functions, constants and variables (export fn, export const, export let); structs are not supported")),
                },
                _ => {}
            }
        }
        let mut cx = Cx { scopes: vec![], out: vec![], indent: 2, line: base, loops: 0, func: None, base };
        for s in program {
            match s {
                Stmt::Import { .. } | Stmt::FnDecl { .. } => {}
                Stmt::Export(e) => {
                    if let ExportKind::Let { name, mutable, init, ty } = &**e {
                        self.stmt(&mut cx, &Stmt::Let { name: name.clone(), mutable: *mutable, init: init.clone(), ty: ty.clone(), scoped: Default::default() })?;
                    }
                }
                s => self.stmt(&mut cx, s)?,
            }
        }
        self.prelude.extend(cx.out);
        for i in first_fn..self.funcs.len() {
            self.compile_fn(i)?;
        }
        Ok(())
    }

    /// A constant a module's `const` can be replaced by: an int, bool or
    /// duration literal, or ints combined with `+ - * & | ^ << >> ~` (and the
    /// constants declared before). Returns the Rust literal.
    fn const_literal(&self, cx: &Cx, e: &Expr) -> Option<(String, Ty)> {
        match e {
            Expr::Bool(b) => Some((b.to_string(), Ty::Bool)),
            Expr::Duration(ns) if ns % 1_000_000 == 0 && ns / 1_000_000 <= i32::MAX as i64 => Some(((ns / 1_000_000).to_string(), Ty::Dur)),
            _ => {
                let v = self.const_int(cx, e)?;
                Some((if v < 0 { format!("({}i32)", v) } else { v.to_string() }, Ty::Int))
            }
        }
    }

    /// The value of a constant int expression, when it has one that fits an int.
    fn const_int(&self, cx: &Cx, e: &Expr) -> Option<i64> {
        let fits = |v: i64| (i32::MIN as i64..=i32::MAX as i64).contains(&v).then_some(v);
        let of_var = |v: &Var| -> Option<i64> {
            if v.ty != Ty::Int || v.mutable {
                return None;
            }
            v.rust.trim_start_matches('(').trim_end_matches(')').trim_end_matches("i32").parse::<i64>().ok()
        };
        match e {
            Expr::Int(n) => fits(*n),
            Expr::Ident(n) => of_var(&self.lookup(cx, n)?),
            Expr::Access { target, field } => {
                let k = self.import_of(cx, target)?;
                let ns = &self.units[k].ns;
                of_var(ns.globals.get(field.as_str()).filter(|_| ns.exports.contains(field.as_str()))?)
            }
            Expr::Unary { op: UnaryOp::Neg, right } => fits(-self.const_int(cx, right)?),
            Expr::Unary { op: UnaryOp::BitNot, right } => fits(!(self.const_int(cx, right)? as i32) as i64),
            Expr::Binary { left, op, right } => {
                let a = self.const_int(cx, left)?;
                let b = self.const_int(cx, right)?;
                match op {
                    BinaryOp::Add => fits(a + b),
                    BinaryOp::Sub => fits(a - b),
                    BinaryOp::Mul => fits(a.checked_mul(b)?),
                    BinaryOp::BitAnd => fits(a & b),
                    BinaryOp::BitOr => fits(a | b),
                    BinaryOp::BitXor => fits(a ^ b),
                    BinaryOp::Shl if (0..32).contains(&b) => fits(((a as i32) << b) as i64),
                    BinaryOp::Shr if (0..32).contains(&b) => fits(((a as i32) >> b) as i64),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The range a sized annotation (`uint8`, `int16`…) asks of an int — or
    /// [`CHAR_CHECK`] for `char`, which asks a str to be one character.
    fn range_of(&self, t: &TypeExpr) -> Option<(i32, i32)> {
        match t {
            TypeExpr::Named(n) if n == "char" => Some(CHAR_CHECK),
            TypeExpr::Named(n) => sized_range(n)?.ok().flatten(),
            _ => None,
        }
    }

    /// `code` checked against what a sized annotation asks, if it asks anything.
    fn in_range(&self, code: String, range: Option<(i32, i32)>, line: u32) -> String {
        match range {
            Some(r) if r == CHAR_CHECK => format!("rt::one_char({}, {})", code, l16(line)),
            Some((lo, hi)) => format!("rt::range({}, {}, {}, {})", code, lo, hi, l16(line)),
            None => code,
        }
    }

    /// `code` (the value of `e`) checked against `range`, unless the compiler
    /// can tell that the value is always inside it.
    fn in_range_of(&self, cx: &Cx, code: String, range: Option<(i32, i32)>, e: &Expr) -> String {
        match (range, self.expr_range(cx, e)) {
            (Some(r), Some(known)) if within(known, r) => code,
            _ => self.in_range(code, range, cx.line),
        }
    }

    /// The range the value of an int expression is known to be in, when the
    /// compiler can tell without running it: a constant, a sized global or
    /// constant, the result of a function with a sized result, a sized
    /// conversion, an element of a bytes value, `x & MASK`. Used to leave out
    /// range checks that cannot fail.
    fn expr_range(&self, cx: &Cx, e: &Expr) -> Option<(i32, i32)> {
        if let Some(v) = self.const_int(cx, e) {
            return Some((v as i32, v as i32));
        }
        match e {
            Expr::Ident(n) => self.lookup(cx, n).filter(|v| v.ty == Ty::Int)?.range,
            Expr::Access { target, field } => {
                let k = self.import_of(cx, target)?;
                let ns = &self.units[k].ns;
                ns.globals.get(field.as_str()).filter(|v| v.ty == Ty::Int && ns.exports.contains(field.as_str()))?.range
            }
            Expr::Index { target, .. } => {
                // an element of a bytes value or of a table
                let Expr::Ident(n) = &**target else { return None };
                matches!(self.lookup(cx, n)?.ty, Ty::Bytes | Ty::Table).then_some((0, 255))
            }
            Expr::Binary { left, op: BinaryOp::BitAnd, right } => {
                // x & y is 0..y when y cannot be negative (a mask, a byte)
                let l = self.expr_range(cx, left).filter(|r| r.0 >= 0);
                let r = self.expr_range(cx, right).filter(|r| r.0 >= 0);
                match (l, r) {
                    (Some(a), Some(b)) => Some((0, a.1.min(b.1))),
                    (a, b) => a.or(b).map(|r| (0, r.1)),
                }
            }
            Expr::Call { callee, args } => {
                if let (Expr::Ident(n), 1) = (&**callee, args.len()) {
                    if self.lookup(cx, n).is_none() && !self.fn_index.contains_key(&n.text) && !self.members.contains_key(&n.text) {
                        // the conversions keep the low bits: the result is in the type's range
                        if matches!(sized_name(&n.text), "int8" | "int16" | "uint8" | "byte" | "uint16" | "uint32" | "uint" | "uintptr") {
                            return sized_range(&n.text)?.ok().flatten();
                        }
                    }
                }
                self.call_range(cx, callee)
            }
            _ => None,
        }
    }

    /// The range of the result of a call of a function declared with a sized
    /// result (`fn f(): uint8`): it is checked where the function returns.
    fn call_range(&self, cx: &Cx, callee: &Expr) -> Option<(i32, i32)> {
        let fi = match callee {
            Expr::Ident(n) if self.lookup(cx, n).is_none() => *self.fn_index.get(&n.text)?,
            Expr::Access { target, field } => {
                let k = self.import_of(cx, target)?;
                let ns = &self.units[k].ns;
                *ns.fn_index.get(field.as_str()).filter(|_| ns.exports.contains(field.as_str()))?
            }
            _ => return None,
        };
        self.funcs[fi].ret_range.filter(|r| *r != CHAR_CHECK && self.funcs[fi].ret == Some(Ty::Int))
    }

    fn type_of(&self, line: u32, t: &TypeExpr) -> Result<Ty, String> {
        match t {
            TypeExpr::Named(n) => match n.as_str() {
                "int" => Ok(Ty::Int),
                // sized ints: an int with a range (checked where the value is bound)
                n if sized_range(n).is_some() => match sized_range(n) {
                    Some(Err(why)) => Err(self.err(line, format!("type '{}' {}", n, why))),
                    _ => Ok(Ty::Int),
                },
                "bool" => Ok(Ty::Bool),
                "duration" => Ok(Ty::Dur),
                "pin" => Ok(Ty::Pin),
                "adc" => Ok(Ty::Adc),
                "pwm" => Ok(Ty::Pwm),
                "i2c" => Ok(Ty::I2c),
                "spi" => Ok(Ty::Spi),
                "bytes" => Ok(Ty::Bytes),
                "str" => Ok(Ty::Str),
                // one character: a str whose length is checked where it is bound
                "char" => Ok(Ty::Str),
                "display" => Ok(Ty::Display),
                "touch" => Ok(Ty::Touch),
                "widget" => Ok(Ty::Widget),
                "timer" => Ok(Ty::Timer),
                "atomic" => Ok(Ty::Atomic),
                "mutex" => Ok(Ty::Mutex),
                "task" => Ok(Ty::Task),
                "sd" => Ok(Ty::Sd),
                "file" => Ok(Ty::File),
                "tcp" => Ok(Ty::Tcp),
                "udp" => Ok(Ty::Udp),
                "request" => Ok(Ty::Req),
                "response" => Ok(Ty::Resp),
                "websocket" => Ok(Ty::Ws),
                "mqtt" => Ok(Ty::Mqtt),
                "espnow" => Ok(Ty::EspNow),
                "uart" => Ok(Ty::Uart),
                "watchdog" => Ok(Ty::Watchdog),
                "keyboard" => Ok(Ty::Keyboard),
                "mouse" => Ok(Ty::Mouse),
                "rfid" => Ok(Ty::Rfid),
                "lora" => Ok(Ty::Lora),
                "zigbee" => Ok(Ty::Zigbee),
                "table" => Ok(Ty::Table),
                other => Err(self.err(line, format!("type '{}' is not supported (int, bool, duration, str, pin, bytes, adc, pwm, i2c, spi)", other))),
            },
            other => Err(self.err(line, format!("type '{}' is not supported (int, bool, duration, str, pin, bytes, adc, pwm, i2c, spi)", other))),
        }
    }

    // ---- program ------------------------------------------------------------

    fn program(&mut self, program: &[Stmt]) -> Result<Output, String> {
        // pass 1: imports and function signatures (functions can be called
        // before their declaration, as in Fogu)
        let mut line = 0;
        for s in program {
            match s {
                Stmt::Line(l) => line = *l,
                Stmt::Import { kind, path } => self.import(line, kind, path)?,
                Stmt::FnDecl { name, params, body } => self.declare_fn(line, name, params, body)?,
                _ => {}
            }
        }

        // pass 2: top-level code → main()
        let mut cx = Cx { scopes: vec![], out: vec![], indent: 2, line: 0, loops: 0, func: None, base: 0 };
        for s in program {
            match s {
                Stmt::Import { .. } | Stmt::FnDecl { .. } => {}
                s => self.stmt(&mut cx, s)?,
            }
        }
        // functions never called from the top level are still compiled
        for i in 0..self.funcs.len() {
            self.compile_fn(i)?;
        }

        self.check_immediate()?;
        self.check_cores()?;
        if self.timers_used {
            // the hardware alarm shares a timer with some PWM pins
            let clash = match self.chip.family {
                Family::Avr => self.pwm_units.contains(&1).then_some("Timer1 (D9, D10)"),
                Family::F1 => self.pwm_units.contains(&2).then_some("TIM2 (PA0–PA3)"),
                _ => None,
            };
            if let Some(what) = clash {
                return Err(format!("{}: mcu.timer uses {} on this chip: put the PWM on another pin", self.units[0].file, what));
            }
        }

        // assemble main.rs, remembering the Fogu line of every Rust line
        let mut lines: Vec<(String, u32)> = vec![];
        push(&mut lines, "// Generated by fogu-mcu from Fogu source. Do not edit: edit the .fg file.");
        push(&mut lines, "#![no_std]");
        push(&mut lines, "#![no_main]");
        push(&mut lines, "#![allow(unused, unused_unsafe, unused_parens, unreachable_code, non_snake_case, non_upper_case_globals, static_mut_refs, while_true, unexpected_cfgs)]");
        if self.chip.family == Family::Avr {
            // the AVR runtime has its own vector table, start-up code and tick interrupt
            push(&mut lines, "#![feature(abi_avr_interrupt, asm_experimental_arch)]");
        }
        push(&mut lines, "");
        push(&mut lines, "mod board;");
        push(&mut lines, "mod rt;");
        push(&mut lines, "");
        for (name, ty, store) in &self.global_order {
            match store {
                // a sized global: stored in its size, read as an i32
                Some(st) => lines.push((format!("static mut {}: {} = 0;", name, st), 0)),
                None => lines.push((format!("static mut {}: {} = {};", name, ty.rust(), ty.default_value()), 0)),
            }
        }
        push(&mut lines, "");
        // A module's function that nothing can reach is left out: it was checked
        // above, rustc would drop it anyway, and its lines would still cost two
        // bytes each in LINE_MAP on the chips whose runtime keeps that table.
        // (The program's own functions are all written out, as before.)
        let mut roots: Vec<usize> = self.main_calls.clone();
        roots.extend(self.handler_fns.iter().copied());
        roots.extend(self.spawned.iter().map(|(f, _)| *f));
        roots.extend(self.critical_fns.iter().map(|f| *f as usize));
        roots.extend((0..self.funcs.len()).filter(|&i| self.funcs[i].unit == 0));
        let mut used = vec![false; self.funcs.len()];
        for i in self.reachable(&roots) {
            used[i] = true;
        }
        for (i, f) in self.funcs.iter().enumerate() {
            if !used[i] {
                continue;
            }
            let params: Vec<String> = f.params.iter().map(|(n, t)| format!("mut v_{}: {}", n, t.rust())).collect();
            let ret = f.ret.unwrap_or(Ty::Unit);
            let arrow = if ret == Ty::Unit { String::new() } else { format!(" -> {}", ret.rust()) };
            lines.push((format!("fn f_{}({}){} {{", f.rust, params.join(", "), arrow), f.line));
            lines.push(("    unsafe {".into(), f.line));
            lines.extend(f.code.iter().cloned());
            if ret != Ty::Unit {
                lines.push((format!("        rt::fail(rt::E_NO_RETURN, {})", l16(f.line)), f.line));
            }
            lines.push(("    }".into(), f.line));
            lines.push(("}".into(), 0));
            lines.push(("".into(), 0));
        }
        match self.chip.family {
            Family::Avr => {
                // called by the start-up code in rt.rs
                push(&mut lines, "#[no_mangle]");
                push(&mut lines, "pub extern \"C\" fn main() -> ! {");
            }
            Family::Esp32c3 | Family::Esp32 => {
                push(&mut lines, "#[esp_hal::main]");
                push(&mut lines, "fn main() -> ! {");
            }
            _ => {
                push(&mut lines, "#[cortex_m_rt::entry]");
                push(&mut lines, "fn main() -> ! {");
            }
        }
        push(&mut lines, "    unsafe {");
        push(&mut lines, "        rt::init();");
        // the top-level code of the imported modules, then the program's
        lines.extend(std::mem::take(&mut self.prelude));
        lines.extend(cx.out);
        lines.push(("        rt::finish()".into(), 0));
        lines.push(("    }".into(), 0));
        lines.push(("}".into(), 0));
        lines.push(("".into(), 0));
        // event handlers: rt::poll() calls this with the pending bits
        push(&mut lines, "/// Calls the Fogu event handlers whose bits are set (from rt::poll; immediate ones from the interrupt).");
        push(&mut lines, "pub fn dispatch(bits: u32) {");
        push(&mut lines, "    unsafe {");
        for (i, h) in self.handlers.iter().enumerate() {
            lines.push((format!("        if bits & (1 << {}) != 0 {{ {} }}", i, h), 0));
        }
        push(&mut lines, "    }");
        push(&mut lines, "}");
        lines.push((format!("pub const NHANDLERS: usize = {};", self.handlers.len()), 0));
        lines.push((format!("pub const NGESTURES: usize = {};", self.gestures), 0));
        let imm: u32 = self.immediate.iter().enumerate().filter(|(_, x)| x.is_some()).map(|(i, _)| 1u32 << i).sum();
        push(&mut lines, "/// Handlers that run inside the interrupt (`{ immediate: true }`).");
        lines.push((format!("pub const IMMEDIATE: u32 = 0x{:X};", imm), 0));
        push(&mut lines, "/// A second core runs Fogu code (mcu.spawn): the runtime locks its shared state.");
        lines.push((format!("pub const MULTICORE: bool = {};", !self.spawned.is_empty() || !self.task_stacks.is_empty()), 0));
        push(&mut lines, "/// Tasks (mcu.task / fg): how many may be created and the bytes of stack they share.");
        lines.push((format!("pub const TASK_SLOTS: usize = {};", self.task_stacks.len()), 0));
        lines.push((format!("pub const TASK_POOL: usize = {};", self.task_stacks.iter().map(|s| (*s as usize + 15) & !15).sum::<usize>().max(16)), 0));
        if self.chip.family.is_esp() {
            // the heap of esp-rtos (task stacks) and, with networking, of the radio driver and smoltcp
            let heap = if self.features.net {
                96 * 1024
            } else if self.features.ble {
                64 * 1024 + self.task_stacks.iter().map(|s| *s as usize + 1024).sum::<usize>()
            } else {
                16 * 1024 + self.task_stacks.iter().map(|s| *s as usize + 1024).sum::<usize>()
            };
            lines.push((format!("pub const HEAP_SIZE: usize = {};", heap), 0));
        }
        lines.push((format!("pub const CORE1_STACK: usize = {};", self.core1_stack), 0));
        push(&mut lines, "/// USB HID interfaces (mcu.usb), created with the USB device before the host enumerates it.");
        lines.push((format!("pub const USB_HID: bool = {};", self.features.usb), 0));
        lines.push((format!("pub const USB_KEYBOARD: bool = {};", self.usb_keyboard), 0));
        lines.push((format!("pub const USB_MOUSE: bool = {};", self.usb_mouse), 0));
        if self.chip.family.is_esp() {
            push(&mut lines, "/// Work at every delay / poll for the optional runtime parts (touch, network).");
            push(&mut lines, "pub fn extra_poll() {");
            if self.features.display {
                push(&mut lines, "    rt::touch_poll();");
            }
            if self.features.net {
                push(&mut lines, "    rt::net_poll();");
            }
            if self.features.uart {
                push(&mut lines, "    rt::uart_poll();");
            }
            push(&mut lines, "}");
        }
        if self.features.display {
            lines.push(("/// Widgets (mcu.ui) are linked in only when the program creates some.".into(), 0));
            lines.push((format!("pub const UI: bool = {};", self.ui_used), 0));
        }
        for it in std::mem::take(&mut self.display_items) {
            lines.push((it, 0));
        }
        for it in std::mem::take(&mut self.tables) {
            lines.push((it, 0));
        }
        // runtime errors name the file: the lines of module k are base_k + 1 ..
        push(&mut lines, "/// The source file and the line in it of a line number of this program (the modules' lines follow the program's).");
        push(&mut lines, "pub fn source_of(line: u16) -> (&'static [u8], u16) {");
        for u in self.units.iter().skip(1).rev() {
            lines.push((format!("    if line > {} {{ return (crate::pstr!({}), line - {}); }}", u.base, byte_lit(&u.file), u.base), 0));
        }
        push(&mut lines, "    (&SOURCE, line)");
        push(&mut lines, "}");
        lines.push(("".into(), 0));

        let map: Vec<String> = lines.iter().map(|(_, l)| (*l).min(u16::MAX as u32).to_string()).collect();
        let mut main_rs = String::new();
        for (s, _) in &lines {
            main_rs.push_str(s);
            main_rs.push('\n');
        }
        main_rs.push_str("/// Fogu source line of each line of this file (for runtime error messages).\n");
        if self.chip.family == Family::Avr {
            // in flash, not in the 2 KB of RAM (rt::line_entry reads it with lpm)
            main_rs.push_str("#[link_section = \".progmem.data\"]\n");
        }
        main_rs.push_str(&format!("static LINE_MAP: [u16; {}] = [{}];\n", map.len(), map.join(",")));
        main_rs.push_str("/// The .fg file name (in flash on the AVR).\n");
        main_rs.push_str(&format!(
            "#[cfg_attr(target_arch = \"avr\", link_section = \".progmem.data\")]\nstatic SOURCE: [u8; {}] = *{};\n",
            self.units[0].file.len(),
            byte_lit(&self.units[0].file)
        ));
        Ok(Output { main_rs, features: self.features })
    }

    fn import(&mut self, line: u32, kind: &ImportKind, path: &str) -> Result<(), String> {
        if path != "mcu" {
            let k = self.load_module(line, path)?;
            return self.bind_module(line, kind, k);
        }
        match kind {
            ImportKind::Named { alias } | ImportKind::Namespace { alias } => self.module.push(alias.clone()),
            ImportKind::Members { members } => {
                for (orig, alias) in members {
                    if !MCU_MEMBERS.contains(&orig.as_str()) {
                        return Err(self.err(line, format!("'mcu' has no member '{}' (available: {})", orig, MCU_MEMBERS.join(", "))));
                    }
                    self.members.insert(alias.clone(), orig.clone());
                }
            }
            // `import mcu, { delay } from "mcu"`
            ImportKind::Combined { alias, rest } => {
                self.module.push(alias.clone());
                self.import(line, rest, path)?;
            }
        }
        Ok(())
    }

    /// Makes module `k` visible in the current unit, as the import says:
    /// `import m from …` (then `m.f()`), `import { f, N as n } from …`, or both.
    fn bind_module(&mut self, line: u32, kind: &ImportKind, k: usize) -> Result<(), String> {
        match kind {
            ImportKind::Named { alias } | ImportKind::Namespace { alias } => {
                if self.imports.contains_key(alias.as_str()) || self.module.iter().any(|m| m == alias) {
                    return Err(self.err(line, format!("'{}' is already the name of an imported module (give this one another name: import other from …)", alias)));
                }
                if self.fn_index.contains_key(alias.as_str()) {
                    return Err(self.err(line, format!("'{}' is a function of this file and cannot also name a module", alias)));
                }
                self.imports.insert(alias.to_string(), k);
            }
            ImportKind::Members { members } => {
                for (orig, alias) in members {
                    let (is_fn, is_var) = {
                        let ns = &self.units[k].ns;
                        (ns.fn_index.contains_key(orig.as_str()), ns.globals.contains_key(orig.as_str()))
                    };
                    if self.fn_index.contains_key(alias.as_str()) || self.globals.contains_key(alias.as_str()) || self.members.contains_key(alias.as_str()) {
                        return Err(self.err(line, format!("'{}' is already declared here (rename it: import {{ {} as other }} from …)", alias, orig)));
                    }
                    if is_fn {
                        let fi = self.module_fn(line, k, &self.units[k].short, orig)?;
                        self.fn_index.insert(alias.to_string(), fi);
                    } else if is_var {
                        let v = self.module_var(line, k, &self.units[k].short, orig)?;
                        if v.mutable {
                            return Err(self.err(line, format!("'{}' is a variable of the module: import the module (import m from …) and read m.{}", orig, orig)));
                        }
                        self.globals.insert(alias.to_string(), v);
                    } else {
                        return Err(self.err(line, format!("the module {} has no '{}' ({})", self.units[k].file, orig, self.exported(k))));
                    }
                }
            }
            ImportKind::Combined { alias, rest } => {
                self.bind_module(line, &ImportKind::Named { alias: alias.clone() }, k)?;
                self.bind_module(line, rest, k)?;
            }
        }
        Ok(())
    }

    fn declare_fn(&mut self, line: u32, name: &str, params: &[String], body: &Block) -> Result<(), String> {
        if self.fn_index.contains_key(name) {
            return Err(self.err(line, format!("function '{}' is declared twice", name)));
        }
        if !ident_ok(name) {
            return Err(self.err(line, format!("unsupported function name '{}'", name)));
        }
        let mut ps: Vec<(String, Ty)> = Vec::new();
        for p in params {
            if p.starts_with(fogu_core::runtime::ast::REST_PREFIX) {
                return Err(self.err(line, "variadic parameters (...args) are not supported"));
            }
            if !ident_ok(p) {
                return Err(self.err(line, format!("unsupported parameter name '{}'", p)));
            }
            ps.push((p.clone(), Ty::Int)); // unannotated parameters are ints
        }
        let mut ret = None;
        let mut ret_range = None;
        let mut param_ranges: Vec<Option<(i32, i32)>> = vec![None; ps.len()];
        let mut l = line;
        let base = self.units[self.cur].base;
        for s in body.iter() {
            match s {
                Stmt::Line(n) => l = base + *n,
                Stmt::ReturnType(t) => {
                    ret = Some(if matches!(t, TypeExpr::Named(n) if n == "nil") { Ty::Unit } else { self.type_of(l, t)? });
                    ret_range = self.range_of(t);
                }
                Stmt::CheckType { name: pn, ty } => {
                    let t = self.type_of(l, ty)?;
                    if let Some(i) = ps.iter().position(|(n, _)| n == pn) {
                        ps[i].1 = t;
                        param_ranges[i] = self.range_of(ty);
                    }
                }
                Stmt::Expr(Expr::Assign { value, .. }) if matches!(&**value, Expr::Logical { op: LogicalOp::Coalesce, .. }) => {
                    return Err(self.err(l, "default parameter values are not supported"));
                }
                _ => break,
            }
        }
        self.fn_index.insert(name.to_string(), self.funcs.len());
        let unit = &self.units[self.cur];
        self.funcs.push(Func {
            name: if self.cur == 0 { name.to_string() } else { format!("{}.{}", unit.short, name) },
            rust: format!("{}{}", unit.prefix, name),
            unit: self.cur,
            params: ps,
            ret_declared: ret.is_some(),
            ret,
            ret_range,
            param_ranges,
            body: body.clone(),
            line,
            state: State::Pending,
            code: vec![],
            blocks: None,
            shared: None,
            calls: vec![],
            globals: vec![],
        });
        Ok(())
    }

    fn compile_fn(&mut self, i: usize) -> Result<(), String> {
        if self.funcs[i].state != State::Pending {
            return Ok(());
        }
        // the function's own file: its names, its line numbers
        let prev = self.enter(self.funcs[i].unit);
        let r = self.compile_fn_body(i);
        self.enter(prev);
        r
    }

    fn compile_fn_body(&mut self, i: usize) -> Result<(), String> {
        self.funcs[i].state = State::Compiling;
        let mut scope = HashMap::new();
        for (n, t) in &self.funcs[i].params {
            scope.insert(n.clone(), Var::plain(format!("v_{}", n), *t, true, None));
        }
        let mut cx = Cx { scopes: vec![scope], out: vec![], indent: 2, line: self.funcs[i].line, loops: 0, func: Some(i), base: self.units[self.cur].base };
        let body = self.funcs[i].body.clone();
        for s in body.iter() {
            match s {
                Stmt::ReturnType(_) | Stmt::CheckType { .. } => {}
                s => self.stmt(&mut cx, s)?,
            }
        }
        let f = &mut self.funcs[i];
        if f.ret.is_none() {
            f.ret = Some(Ty::Unit);
        }
        f.code = cx.out;
        f.state = State::Done;
        Ok(())
    }

    // ---- names --------------------------------------------------------------

    fn lookup(&self, cx: &Cx, name: &str) -> Option<Var> {
        for s in cx.scopes.iter().rev() {
            if let Some(v) = s.get(name) {
                return Some(v.clone());
            }
        }
        self.globals.get(name).cloned()
    }

    fn is_module(&self, cx: &Cx, e: &Expr) -> bool {
        matches!(e, Expr::Ident(n) if self.module.contains(&n.text) && self.lookup(cx, n).is_none())
    }

    /// `mcu.serial` or an imported `serial`.
    fn is_serial(&self, cx: &Cx, e: &Expr) -> bool {
        match e {
            Expr::Access { target, field } => field == "serial" && self.is_module(cx, target),
            Expr::Ident(n) => self.members.get(&n.text).map(|m| m == "serial").unwrap_or(false) && self.lookup(cx, n).is_none(),
            _ => false,
        }
    }

    fn declare(&mut self, cx: &mut Cx, name: &str, ty: Ty, mutable: bool, pin: Option<periph::P>) -> Result<String, String> {
        if !ident_ok(name) {
            return Err(self.err(cx.line, format!("unsupported variable name '{}'", name)));
        }
        if cx.top_level() {
            if self.globals.contains_key(name) {
                return Err(self.err(cx.line, format!("'{}' is already declared", name)));
            }
            let rust = format!("g_{}{}", self.units[self.cur].prefix, name);
            self.globals.insert(name.to_string(), Var::plain(rust.clone(), ty, mutable, pin));
            self.global_order.push((rust.clone(), ty, None));
            Ok(rust)
        } else {
            let scope = cx.scopes.last_mut().unwrap();
            if scope.contains_key(name) {
                return Err(self.err(cx.line, format!("'{}' is already declared in this block", name)));
            }
            let rust = format!("v_{}", name);
            scope.insert(name.to_string(), Var::plain(rust.clone(), ty, mutable, pin));
            Ok(rust)
        }
    }

    // ---- statements ---------------------------------------------------------

    fn body(&mut self, cx: &mut Cx, s: &Stmt) -> Result<(), String> {
        cx.indent += 1;
        cx.scopes.push(HashMap::new());
        let r = match s {
            Stmt::Block(stmts) => stmts.iter().try_for_each(|s| self.stmt(cx, s)),
            s => self.stmt(cx, s),
        };
        cx.scopes.pop();
        cx.indent -= 1;
        r
    }

    fn stmt(&mut self, cx: &mut Cx, s: &Stmt) -> Result<(), String> {
        match s {
            Stmt::Line(l) => cx.line = cx.base + *l,
            Stmt::Let { name, mutable, init, ty, .. } if matches!(init, Expr::Nil) => {
                // `let bus: i2c = nil`: a peripheral handle that is set later (by a
                // module's begin(), say); using it before stops the program
                let t = match ty {
                    Some(ann) => self.type_of(cx.line, ann)?,
                    None => Ty::Unit,
                };
                if matches!(t, Ty::Unit | Ty::Int | Ty::Bool | Ty::Dur | Ty::Str | Ty::Bytes | Ty::Table) || !*mutable {
                    return Err(self.err(
                        cx.line,
                        "nil is only the initial value of a peripheral handle that is set later: let bus: i2c = nil (also pin, spi, pwm, adc, uart…)",
                    ));
                }
                let rust = self.declare(cx, name, t, true, None)?;
                if rust.starts_with("g_") {
                    cx.emit(format!("{} = {};", rust, t.default_value()));
                } else {
                    cx.emit(format!("let mut {}: {} = {};", rust, t.rust(), t.default_value()));
                }
            }
            Stmt::Let { name, mutable, init, ty, .. } => {
                // a module's `const N = 0x76` is a compile-time constant: no variable, no RAM
                if self.cur != 0 && cx.top_level() && !*mutable {
                    if let Some((code, t)) = self.const_literal(cx, init) {
                        if let Some(ann) = ty {
                            let want = self.type_of(cx.line, ann)?;
                            if want != t {
                                return Err(self.err(cx.line, format!("'{}' is declared {} but the value is {}", name, want.name(), t.name())));
                            }
                        }
                        // with a sized annotation too, when the value is inside the type's
                        // range (outside it, the variable below stops the program there)
                        let range = ty.as_ref().and_then(|a| self.range_of(a));
                        let fits = match range {
                            None => true,
                            Some(r) => self.const_int(cx, init).is_some_and(|v| within((v as i32, v as i32), r)),
                        };
                        if fits {
                            if !ident_ok(name) {
                                return Err(self.err(cx.line, format!("unsupported variable name '{}'", name)));
                            }
                            if self.globals.contains_key(name.as_str()) {
                                return Err(self.err(cx.line, format!("'{}' is already declared", name)));
                            }
                            self.globals.insert(name.to_string(), Var::plain(code, t, false, None));
                            return Ok(());
                        }
                    }
                }
                let (code, t) = self.expr(cx, init)?;
                match t {
                    Ty::Unit => return Err(self.err(cx.line, "this call returns no value")),
                    _ => {}
                }
                let mut code = code;
                if let Some(ann) = ty {
                    let want = self.type_of(cx.line, ann)?;
                    if want != t {
                        return Err(self.err(cx.line, format!("'{}' is declared {} but the value is {}", name, want.name(), t.name())));
                    }
                    code = self.in_range_of(cx, code, self.range_of(ann), init);
                }
                // a top-level `const FONT = mcu.table([...])` is the table itself: no variable
                if t == Ty::Table && !*mutable && cx.top_level() && code.starts_with("rt::Table::of(") {
                    if !ident_ok(name) {
                        return Err(self.err(cx.line, format!("unsupported variable name '{}'", name)));
                    }
                    if self.globals.contains_key(name.as_str()) {
                        return Err(self.err(cx.line, format!("'{}' is already declared", name)));
                    }
                    self.globals.insert(name.to_string(), Var::plain(code, t, false, None));
                    return Ok(());
                }
                // a const pin keeps its identity, so mcu.pwm(led) knows the pin at compile time
                let pin = if t == Ty::Pin && !*mutable { self.static_pin(cx, init)? } else { None };
                // a sized int: its range, and for a global the size it is stored in
                let range = if t == Ty::Int { ty.as_ref().and_then(|a| self.range_of(a)).filter(|r| *r != CHAR_CHECK) } else { None };
                let store = match ty {
                    Some(TypeExpr::Named(n)) if range.is_some() => sized_store(n),
                    _ => None,
                };
                let rust = self.declare(cx, name, t, *mutable, pin)?;
                if rust.starts_with("g_") {
                    if let (Some(st), Some(v)) = (store, self.globals.get_mut(name.as_str())) {
                        // every write is checked, so the range always holds
                        v.range = range;
                        v.store = Some(st);
                        self.global_order.last_mut().unwrap().2 = Some(st);
                        cx.emit(format!("{} = ({}) as {};", rust, code, st));
                        return Ok(());
                    }
                    cx.emit(format!("{} = {};", rust, code));
                } else {
                    if !*mutable {
                        // a local constant keeps the range it was checked against
                        if let Some(v) = cx.scopes.last_mut().and_then(|s| s.get_mut(name.as_str())) {
                            v.range = range;
                        }
                    }
                    cx.emit(format!("let mut {}: {} = {};", rust, t.rust(), code));
                }
            }
            Stmt::Expr(Expr::Assign { target, op, value }) if matches!(&**target, Expr::Index { .. }) => {
                let Expr::Index { target: obj, index } = &**target else { unreachable!() };
                let Expr::Ident(name) = &**obj else {
                    return Err(self.err(cx.line, "only a bytes variable can be indexed in an assignment (b[i] = v)"));
                };
                let Some(var) = self.lookup(cx, name) else {
                    return Err(self.err(cx.line, format!("unknown variable '{}'", name.text)));
                };
                if var.ty != Ty::Bytes {
                    return Err(self.err(cx.line, format!("'{}' is {}, not bytes: only bytes can be indexed", name.text, var.ty.name())));
                }
                if !var.mutable {
                    return Err(self.err(cx.line, format!("'{}' is a constant (declare it with let to change it)", name.text)));
                }
                let i = self.arg_of(cx, "an index", index, Ty::Int)?;
                let (mut code, t) = self.expr(cx, value)?;
                if t != Ty::Int {
                    return Err(self.err(cx.line, format!("a byte is an int 0..255, not {}", t.name())));
                }
                if let Some(op) = op {
                    let cur = format!("{}.get({}, {})", var.rust, i, l16(cx.line));
                    code = self.binary(cx.line, *op, (cur, Ty::Int), (code, t))?.0;
                }
                cx.emit(format!("{}.set({}, {}, {});", var.rust, i, code, l16(cx.line)));
            }
            Stmt::Expr(Expr::Assign { target, op, value }) => {
                let Expr::Ident(name) = &**target else {
                    if let Expr::Access { target: m, field } = &**target {
                        if self.import_of(cx, m).is_some() {
                            return Err(self.err(cx.line, format!("'{}' belongs to the module: only the module's own functions change its variables (call one of them)", field)));
                        }
                    }
                    return Err(self.err(cx.line, "only plain variables (and bytes elements, b[i]) can be assigned"));
                };
                let Some(var) = self.lookup(cx, name) else {
                    return Err(self.err(cx.line, format!("unknown variable '{}'", name.text)));
                };
                if !var.mutable {
                    return Err(self.err(cx.line, format!("'{}' is a constant (declare it with let to change it)", name.text)));
                }
                if var.rust.starts_with("g_") {
                    self.note_global(cx, &var.rust);
                }
                let (mut code, mut t) = self.expr(cx, value)?;
                if let Some(op) = op {
                    let (c2, t2) = self.binary(cx.line, *op, (var.read(), var.ty), (code, t))?;
                    code = c2;
                    t = t2;
                }
                if t != var.ty {
                    return Err(self.err(cx.line, format!("cannot assign {} to '{}' ({})", t.name(), name.text, var.ty.name())));
                }
                if let Some(st) = var.store {
                    // a sized global: the value must be in the type's range (checked
                    // unless the compiler knows it is), then it is stored in its size
                    let code = match op {
                        None => self.in_range_of(cx, code, var.range, value),
                        Some(_) => self.in_range(code, var.range, cx.line),
                    };
                    cx.emit(format!("{} = ({}) as {};", var.rust, code, st));
                    return Ok(());
                }
                cx.emit(format!("{} = {};", var.rust, code));
            }
            Stmt::Expr(e) => {
                let (code, t) = self.expr(cx, e)?;
                match t {
                    Ty::Unit => cx.emit(format!("{};", code)),
                    Ty::Str => return Err(self.err(cx.line, "a string on its own does nothing (use print)")),
                    _ => cx.emit(format!("let _ = {};", code)),
                }
            }
            Stmt::Block(_) => {
                cx.emit("{");
                self.body(cx, s)?;
                cx.emit("}");
            }
            Stmt::If { cond, then_branch, else_branch } => {
                let c = self.cond(cx, cond, "if")?;
                cx.emit(format!("if {} {{", c));
                self.body(cx, then_branch)?;
                let mut els = else_branch.as_deref();
                while let Some(e) = els {
                    match e {
                        Stmt::If { cond, then_branch, else_branch } => {
                            let c = self.cond(cx, cond, "else if")?;
                            cx.emit(format!("}} else if {} {{", c));
                            self.body(cx, then_branch)?;
                            els = else_branch.as_deref();
                        }
                        other => {
                            cx.emit("} else {");
                            self.body(cx, other)?;
                            els = None;
                        }
                    }
                }
                cx.emit("}");
            }
            Stmt::While { cond, body, .. } => {
                if matches!(cond, Expr::Bool(true)) {
                    cx.emit("loop {");
                } else {
                    let c = self.cond(cx, cond, "while")?;
                    cx.emit(format!("while {} {{", c));
                }
                cx.emit("    rt::poll();");
                cx.loops += 1;
                let r = self.body(cx, body);
                cx.loops -= 1;
                r?;
                cx.emit("}");
            }
            Stmt::For { var, var2, iter, body, .. } => {
                if var2.is_some() {
                    return Err(self.err(cx.line, "'for a, b in ...' is not supported (use 'for i in a..b')"));
                }
                if !ident_ok(var) {
                    return Err(self.err(cx.line, format!("unsupported variable name '{}'", var)));
                }
                if let Expr::Range { start, end } = iter {
                    let (a, ta) = self.expr(cx, start)?;
                    let (b, tb) = self.expr(cx, end)?;
                    if ta != Ty::Int || tb != Ty::Int {
                        return Err(self.err(cx.line, "the bounds of a range must be ints"));
                    }
                    cx.emit(format!("for v_{} in ({})..({}) {{", var, a, b));
                } else {
                    let (b, tb) = self.expr(cx, iter)?;
                    if tb != Ty::Bytes {
                        return Err(self.err(cx.line, "only 'for i in a..b' (an int range) and 'for b in bytes' are supported"));
                    }
                    // a copy: the loop body may change the variable
                    cx.emit(format!("for v_{} in {{ let b: rt::Bytes = {}; b }}.as_slice().iter().map(|&v| v as i32) {{", var, b));
                }
                cx.emit("    rt::poll();");
                cx.indent += 1;
                let mut scope = HashMap::new();
                scope.insert(var.clone(), Var::plain(format!("v_{}", var), Ty::Int, false, None));
                cx.scopes.push(scope);
                cx.loops += 1;
                let r = match &**body {
                    Stmt::Block(stmts) => stmts.iter().try_for_each(|s| self.stmt(cx, s)),
                    s => self.stmt(cx, s),
                };
                cx.loops -= 1;
                cx.scopes.pop();
                cx.indent -= 1;
                r?;
                cx.emit("}");
            }
            Stmt::Break | Stmt::Continue => {
                if cx.loops == 0 {
                    return Err(self.err(cx.line, "break/continue outside a loop"));
                }
                cx.emit(if matches!(s, Stmt::Break) { "break;" } else { "continue;" });
            }
            Stmt::Return(value) => {
                let Some(fi) = cx.func else {
                    return Err(self.err(cx.line, "'return' at the top level is not supported"));
                };
                let (code, t) = match value {
                    Some(v) => self.expr(cx, v)?,
                    None => (String::new(), Ty::Unit),
                };
                match self.funcs[fi].ret {
                    None => self.funcs[fi].ret = Some(t),
                    Some(r) if r != t => {
                        let how = if self.funcs[fi].ret_declared { "is declared to return" } else { "already returns" };
                        return Err(self.err(
                            cx.line,
                            format!("function '{}' {} {}, but this returns {}", self.funcs[fi].name, how, r.name(), t.name()),
                        ));
                    }
                    _ => {}
                }
                if t == Ty::Unit {
                    cx.emit("return;");
                } else {
                    let code = match value {
                        Some(v) => self.in_range_of(cx, code, self.funcs[fi].ret_range, v),
                        None => code,
                    };
                    cx.emit(format!("return {};", code));
                }
            }
            Stmt::FnDecl { name, .. } => {
                return Err(self.err(cx.line, format!("function '{}': nested functions are not supported (declare it at the top level)", name)));
            }
            Stmt::Import { .. } => return Err(self.err(cx.line, "imports must be at the top level")),
            Stmt::LetList { .. } => return Err(self.err(cx.line, "destructuring (const [a, b] = ...) is not supported")),
            Stmt::Defer(_) | Stmt::Deferring(_) => return Err(self.err(cx.line, "'defer' is not supported on a microcontroller (call the clean-up before each return)")),
            Stmt::Struct(_) => return Err(self.err(cx.line, "structs are not supported")),
            Stmt::Interface(_) => return Err(self.err(cx.line, "interfaces are not supported")),
            Stmt::Export(_) => return Err(self.err(cx.line, "export belongs at the top level of a module that a program imports (this file is the program)")),
            Stmt::Select { .. } | Stmt::SendStmt { .. } => return Err(self.err(cx.line, "channels are not supported")),
            Stmt::MatchStmt { .. } => return Err(self.err(cx.line, "match is not supported (use if / else)")),
            Stmt::CheckType { .. } | Stmt::ReturnType(_) => {}
        }
        Ok(())
    }

    fn cond(&mut self, cx: &mut Cx, e: &Expr, what: &str) -> Result<String, String> {
        let (c, t) = self.expr(cx, e)?;
        if t != Ty::Bool {
            return Err(self.err(
                cx.line,
                format!("the condition of '{}' must be a bool, not {} (write e.g. 'x != 0')", what, t.name()),
            ));
        }
        Ok(c)
    }

    // ---- expressions --------------------------------------------------------

    fn expr(&mut self, cx: &mut Cx, e: &Expr) -> Result<(String, Ty), String> {
        match e {
            Expr::Int(n) => {
                if *n > i32::MAX as i64 {
                    return Err(self.err(cx.line, format!("{} does not fit in a 32-bit int", n)));
                }
                Ok((n.to_string(), Ty::Int))
            }
            Expr::Bool(b) => Ok((b.to_string(), Ty::Bool)),
            Expr::Duration(ns) => {
                if ns % 1_000_000 != 0 {
                    return Err(self.err(cx.line, "durations must be whole milliseconds"));
                }
                let ms = ns / 1_000_000;
                if ms > i32::MAX as i64 {
                    return Err(self.err(cx.line, "duration too long"));
                }
                Ok((ms.to_string(), Ty::Dur))
            }
            Expr::Ident(name) => match self.lookup(cx, name) {
                Some(v) => {
                    if v.rust.starts_with("g_") && v.mutable {
                        self.note_global(cx, &v.rust);
                    }
                    Ok((v.read(), v.ty))
                }
                None if self.fn_index.contains_key(&name.text) => {
                    Err(self.err(cx.line, format!("'{}' is a function: functions cannot be used as values", name.text)))
                }
                None if self.module.contains(&name.text) || self.members.contains_key(&name.text) || self.imports.contains_key(&name.text) => {
                    Err(self.err(cx.line, format!("'{}' cannot be used as a value", name.text)))
                }
                None if name.text == "mcu" => Err(self.err(cx.line, "unknown name 'mcu' (add: import mcu from \"mcu\")")),
                None => Err(self.err(cx.line, format!("unknown name '{}'", name.text))),
            },
            Expr::Unary { op, right } => {
                if let (UnaryOp::Neg, Expr::Int(n)) = (op, &**right) {
                    if *n > i32::MAX as i64 + 1 {
                        return Err(self.err(cx.line, format!("-{} does not fit in a 32-bit int", n)));
                    }
                    return Ok((format!("(-{}i32)", n), Ty::Int));
                }
                let (c, t) = self.expr(cx, right)?;
                match (op, t) {
                    (UnaryOp::Neg, Ty::Int | Ty::Dur) => Ok((format!("rt::neg({}, {})", c, l16(cx.line)), t)),
                    (UnaryOp::Not, Ty::Bool) => Ok((format!("(!{})", c), Ty::Bool)),
                    (UnaryOp::BitNot, Ty::Int) => Ok((format!("(!{})", c), Ty::Int)),
                    (UnaryOp::BitNot, t) => Err(self.err(cx.line, format!("'~' needs an int, not {}", t.name()))),
                    (UnaryOp::Neg, t) => Err(self.err(cx.line, format!("cannot negate {}", t.name()))),
                    (UnaryOp::Not, t) => Err(self.err(cx.line, format!("'!' needs a bool, not {}", t.name()))),
                }
            }
            Expr::Binary { left, op, right } => {
                let l = self.expr(cx, left)?;
                let r = self.expr(cx, right)?;
                self.binary(cx.line, *op, l, r)
            }
            Expr::Logical { left, op, right } => {
                if *op == LogicalOp::Coalesce {
                    return Err(self.err(cx.line, "'??' is not supported (there is no nil)"));
                }
                let (a, ta) = self.expr(cx, left)?;
                let (b, tb) = self.expr(cx, right)?;
                if ta != Ty::Bool || tb != Ty::Bool {
                    return Err(self.err(cx.line, format!("'&&' / '||' need bools, not {} and {}", ta.name(), tb.name())));
                }
                let o = if *op == LogicalOp::And { "&&" } else { "||" };
                Ok((format!("({} {} {})", a, o, b), Ty::Bool))
            }
            Expr::Call { callee, args } => self.call(cx, callee, args),
            Expr::Fg { call } => {
                // `fg work()`: the function runs as a task
                let Expr::Call { callee, args } = &**call else {
                    return Err(self.err(cx.line, "fg takes a call of a top-level fn: fg work()"));
                };
                if !args.is_empty() {
                    return Err(self.err(cx.line, "a task's function takes no arguments (share values through globals, channels or atomics)"));
                }
                self.task_new(cx, callee, &HashMap::new())
            }
            Expr::List(items) => self.bytes_literal(cx, items),
            Expr::Index { target, index } => {
                let (t, tt) = self.expr(cx, target)?;
                if tt != Ty::Bytes && tt != Ty::Table {
                    return Err(self.err(cx.line, format!("{} cannot be indexed (only bytes and tables)", tt.name())));
                }
                let i = self.arg_of(cx, "an index", index, Ty::Int)?;
                Ok((format!("{}.get({}, {})", t, i, l16(cx.line)), Ty::Int))
            }
            Expr::Assign { .. } => Err(self.err(cx.line, "an assignment cannot be used as a value")),
            Expr::Str(s) => Ok((format!("rt::Str::lit(crate::pstr!({}), {})", byte_lit(s.as_str()), l16(cx.line)), Ty::Str)),
            Expr::Template(_) => {
                // built through the output sink: the parts print into the str
                let mut parts = vec![];
                self.print_value(cx, e, &mut parts)?;
                Ok((format!("{{ rt::out_lock(); let __s = rt::str_begin({}); {}; let __r = rt::str_end(__s); rt::out_unlock(); __r }}", l16(cx.line), parts.join("; ")), Ty::Str))
            }
            Expr::Access { target, field } if self.import_of(cx, target).is_some() => {
                // a module's exported constant or variable: bme280.ADDRESS
                let k = self.import_of(cx, target).unwrap();
                let alias = match &**target {
                    Expr::Ident(n) => n.text.clone(),
                    _ => String::new(),
                };
                let v = self.module_var(cx.line, k, &alias, field)?;
                if v.rust.starts_with("g_") && v.mutable {
                    self.note_global(cx, &v.rust);
                }
                Ok((v.read(), v.ty))
            }
            Expr::Access { field, .. } => {
                Err(self.err(cx.line, format!("'.{}' is only supported as a method call (e.g. led.toggle())", field)))
            }
            other => Err(self.err(cx.line, unsupported_expr(other))),
        }
    }

    fn binary(&self, line: u32, op: BinaryOp, (a, ta): (String, Ty), (b, tb): (String, Ty)) -> Result<(String, Ty), String> {
        use BinaryOp::*;
        use Ty::*;
        let result = match (op, ta, tb) {
            (Add | Sub | Mul | Div | Rem | Pow, Int, Int) => Some(Int),
            // bits of two ints (32-bit two's complement)
            (BitAnd | BitOr | BitXor | Shl | Shr, Int, Int) => Some(Int),
            (Add | Sub, Dur, Dur) => Some(Dur),
            (Mul, Dur, Int) | (Mul, Int, Dur) | (Div, Dur, Int) => Some(Dur),
            (Div, Dur, Dur) => Some(Int),
            (Eq | Ne, x, y) if x == y && matches!(x, Int | Bool | Dur | Str | Bytes) => Some(Bool),
            (Add, Str, Str) => return Ok((format!("rt::Str::concat({}, {}, {})", a, b, l16(line)), Str)),
            (Lt | Le | Gt | Ge, Int, Int) | (Lt | Le | Gt | Ge, Dur, Dur) => Some(Bool),
            _ => None,
        };
        // checked arithmetic with the Fogu line (see the module comment)
        let checked = match op {
            Add => Some("add"),
            Sub => Some("sub"),
            Mul => Some("mul"),
            Div => Some("div"),
            Rem => Some("rem"),
            Pow => Some("pow"),
            // a shift checks its count (negative: an error; 32 or more: all bits out)
            Shl => Some("shl"),
            Shr => Some("shr"),
            _ => None,
        };
        match (result, checked) {
            (Some(t), Some(f)) => Ok((format!("rt::{}({}, {}, {})", f, a, b, l16(line)), t)),
            (Some(t), None) => Ok((format!("({} {} {})", a, op_str(op), b), t)),
            (None, _) => Err(self.err(line, format!("cannot apply '{}' to {} and {}", op_str(op), ta.name(), tb.name()))),
        }
    }

    fn args_n(&self, line: u32, what: &str, args: &[Expr], n: usize) -> Result<(), String> {
        if args.len() != n {
            return Err(self.err(line, format!("{} takes {} argument(s), got {}", what, n, args.len())));
        }
        Ok(())
    }

    fn arg_of(&mut self, cx: &mut Cx, what: &str, e: &Expr, want: Ty) -> Result<String, String> {
        let (c, t) = self.expr(cx, e)?;
        if t != want {
            let hint = if want == Ty::Dur && t == Ty::Int { " (write e.g. 500ms, or use mcu.delayMs(n))" } else { "" };
            return Err(self.err(cx.line, format!("{} needs {}, got {}{}", what, want.name(), t.name(), hint)));
        }
        Ok(c)
    }

    fn call(&mut self, cx: &mut Cx, callee: &Expr, args: &[Expr]) -> Result<(String, Ty), String> {
        match callee {
            Expr::Ident(name) if self.lookup(cx, name).is_none() => {
                if let Some(&fi) = self.fn_index.get(&name.text) {
                    return self.user_call(cx, fi, args);
                }
                if let Some(m) = self.members.get(&name.text).cloned() {
                    return self.mcu_call(cx, &m, args);
                }
                if name.text == "print" {
                    return self.print(cx, args, true);
                }
                if name.text == "len" {
                    self.args_n(cx.line, "len", args, 1)?;
                    let (b, t) = self.expr(cx, &args[0])?;
                    if t != Ty::Bytes && t != Ty::Str && t != Ty::Table {
                        return Err(self.err(cx.line, format!("len needs bytes or a str, got {}", t.name())));
                    }
                    return Ok((format!("{}.len()", b), Ty::Int));
                }
                if name.text == "int" {
                    self.args_n(cx.line, "int", args, 1)?;
                    let (c, t) = self.expr(cx, &args[0])?;
                    return match t {
                        Ty::Str => Ok((format!("{}.to_int({})", c, l16(cx.line)), Ty::Int)),
                        Ty::Int => Ok((c, Ty::Int)),
                        Ty::Bool => Ok((format!("({} as i32)", c), Ty::Int)),
                        Ty::Dur => Ok((c, Ty::Int)),
                        t => Err(self.err(cx.line, format!("int() takes a str, int, bool or duration, not {}", t.name()))),
                    };
                }
                // char(x): one character, from its code (0..255) or from a str of length 1
                if name.text == "char" {
                    self.args_n(cx.line, "char", args, 1)?;
                    let (c, t) = self.expr(cx, &args[0])?;
                    return match t {
                        Ty::Int => Ok((format!("rt::Str::of_code({}, {})", c, l16(cx.line)), Ty::Str)),
                        Ty::Str => Ok((format!("rt::one_char({}, {})", c, l16(cx.line)), Ty::Str)),
                        t => Err(self.err(cx.line, format!("char() takes an int (the character's code) or a str of one character, not {}", t.name()))),
                    };
                }
                // int8(x) … uint32(x), byte(x), rune(x): Go's conversions (the low bits)
                if let Some(r) = sized_range(&name.text) {
                    let what = name.text.clone();
                    self.args_n(cx.line, &what, args, 1)?;
                    if let Err(why) = r {
                        return Err(self.err(cx.line, format!("{}() {}", what, why)));
                    }
                    let (c, t) = self.expr(cx, &args[0])?;
                    let c = match t {
                        Ty::Int | Ty::Dur => c,
                        Ty::Bool => format!("({} as i32)", c),
                        t => return Err(self.err(cx.line, format!("{}() takes an int or a bool, not {}", what, t.name()))),
                    };
                    return Ok((
                        match sized_name(what.as_str()) {
                            "int8" => format!("(({}) as i8 as i32)", c),
                            "int16" => format!("(({}) as i16 as i32)", c),
                            "uint8" | "byte" => format!("(({}) as u8 as i32)", c),
                            "uint16" => format!("(({}) as u16 as i32)", c),
                            // 32 bits are all an int has: a negative value cannot become unsigned
                            "uint32" | "uint" | "uintptr" => format!("rt::range({}, 0, i32::MAX, {})", c, l16(cx.line)),
                            _ => c,
                        },
                        Ty::Int,
                    ));
                }
                if name.text == "str" {
                    // str(x): the text print shows
                    self.args_n(cx.line, "str", args, 1)?;
                    let mut parts = vec![];
                    self.print_value(cx, &args[0], &mut parts)?;
                    return Ok((format!("{{ let __s = rt::str_begin({}); {}; rt::str_end(__s) }}", l16(cx.line), parts.join("; ")), Ty::Str));
                }
                Err(self.err(cx.line, format!("unknown function '{}'", name.text)))
            }
            Expr::Ident(name) => Err(self.err(cx.line, format!("'{}' is a variable, not a function", name.text))),
            Expr::Access { target, field } => {
                if let Some(k) = self.import_of(cx, target) {
                    // a function of an imported module: bme280.read()
                    let alias = match &**target {
                        Expr::Ident(n) => n.text.clone(),
                        _ => String::new(),
                    };
                    let fi = self.module_fn(cx.line, k, &alias, field)?;
                    return self.user_call(cx, fi, args);
                }
                if self.is_module(cx, target) {
                    return self.mcu_call(cx, field, args);
                }
                if self.is_serial(cx, target) {
                    return self.serial_call(cx, field, args);
                }
                if let Expr::Access { target: t2, field: ns } = &**target {
                    if self.is_module(cx, t2) && NET_NS.contains(&ns.as_str()) {
                        return self.net_call(cx, ns, field, args);
                    }
                    if self.is_module(cx, t2) && ns == "ui" {
                        return self.ui_call(cx, field, args);
                    }
                    if self.is_module(cx, t2) && (ns == "fs" || ns == "storage") {
                        return self.fs_call(cx, ns, field, args);
                    }
                    if self.is_module(cx, t2) && ns == "usb" {
                        return self.usb_call(cx, field, args);
                    }
                    if self.is_module(cx, t2) && ns == "rfid" {
                        return self.rfid_call(cx, field, args);
                    }
                    if self.is_module(cx, t2) && ns == "ble" {
                        return self.ble_call(cx, field, args);
                    }
                    if self.is_module(cx, t2) && ns == "zigbee" {
                        return self.zigbee_call(cx, field, args);
                    }
                }
                let (obj, t) = self.expr(cx, target)?;
                match t {
                    Ty::Pin => self.pin_call(cx, target, obj, field, args),
                    Ty::Adc => self.adc_call(cx, obj, field, args),
                    Ty::Pwm => self.pwm_call(cx, obj, field, args),
                    Ty::I2c => self.i2c_call(cx, obj, field, args),
                    Ty::Spi => self.spi_call(cx, obj, field, args),
                    Ty::Bytes => self.bytes_call(cx, target, obj, field, args),
                    Ty::Str => self.str_call(cx, obj, field, args),
                    Ty::Display => self.display_call(cx, obj, field, args),
                    Ty::Touch => self.touch_call(cx, obj, field, args),
                    Ty::Widget => self.widget_method(cx, obj, field, args),
                    Ty::Timer => self.timer_method(cx, obj, field, args),
                    Ty::ChanInt | Ty::ChanStr | Ty::ChanBytes => self.chan_method(cx, t, obj, field, args),
                    Ty::Atomic => self.atomic_method(cx, obj, field, args),
                    Ty::Mutex => self.mutex_method(cx, obj, field, args),
                    Ty::Task => self.task_method(cx, obj, field, args),
                    Ty::Sd => self.sd_method(cx, obj, field, args),
                    Ty::File => self.file_method(cx, obj, field, args),
                    Ty::Uart => self.uart_method(cx, obj, field, args),
                    Ty::Keyboard | Ty::Mouse => self.hid_method(cx, t, obj, field, args),
                    Ty::Rfid => self.rfid_method(cx, obj, field, args),
                    Ty::Lora => self.lora_method(cx, obj, field, args),
                    Ty::Zigbee => self.zigbee_method(cx, obj, field, args),
                    Ty::Table => match field.as_str() {
                        "len" => {
                            self.args_n(cx.line, "table.len", args, 0)?;
                            Ok((format!("{}.len()", obj), Ty::Int))
                        }
                        // n bytes from position i, as a bytes value (a glyph of a font, a row of a table)
                        "slice" => {
                            self.args_n(cx.line, "table.slice", args, 2)?;
                            let i = self.arg_of(cx, "table.slice", &args[0], Ty::Int)?;
                            let n = self.arg_of(cx, "table.slice", &args[1], Ty::Int)?;
                            Ok((format!("{}.slice({}, {}, {})", obj, i, n, l16(cx.line)), Ty::Bytes))
                        }
                        other => Err(self.err(cx.line, format!("a table has no method '{}' (len, slice(start, count); t[i] reads a byte)", other))),
                    },
                    Ty::Watchdog => match field.as_str() {
                        "feed" => {
                            self.args_n(cx.line, "watchdog.feed", args, 0)?;
                            Ok((format!("{}.feed()", obj), Ty::Unit))
                        }
                        "timeout" => {
                            self.args_n(cx.line, "watchdog.timeout", args, 0)?;
                            Ok((format!("{}.timeout()", obj), Ty::Int))
                        }
                        other => Err(self.err(cx.line, format!("watchdog has no method '{}' (feed, timeout)", other))),
                    },
                    Ty::Tcp | Ty::Udp | Ty::Req | Ty::Resp | Ty::WsServer | Ty::Ws | Ty::Mqtt | Ty::EspNow => self.net_method(cx, t, obj, field, args),
                    t => Err(self.err(cx.line, format!("{} has no method '{}'", t.name(), field))),
                }
            }
            other => Err(self.err(cx.line, unsupported_expr(other))),
        }
    }

    fn user_call(&mut self, cx: &mut Cx, fi: usize, args: &[Expr]) -> Result<(String, Ty), String> {
        let name = self.funcs[fi].name.clone();
        let params = self.funcs[fi].params.clone();
        if args.len() != params.len() {
            return Err(self.err(cx.line, format!("'{}' takes {} argument(s), got {}", name, params.len(), args.len())));
        }
        let ranges = self.funcs[fi].param_ranges.clone();
        let mut codes = vec![];
        for (i, (a, (pn, pt))) in args.iter().zip(&params).enumerate() {
            let c = self.arg_of(cx, &format!("parameter '{}' of '{}'", pn, name), a, *pt)?;
            codes.push(self.in_range_of(cx, c, ranges.get(i).copied().flatten(), a));
        }
        self.compile_fn(fi)?;
        match cx.func {
            Some(cur) => self.funcs[cur].calls.push(fi),
            None => self.main_calls.push(fi),
        }
        let Some(ret) = self.funcs[fi].ret else {
            return Err(self.err(
                cx.line,
                format!("recursive function '{}' needs a return type annotation, e.g. fn {}(n: int): int", name, name),
            ));
        };
        Ok((format!("f_{}({})", self.funcs[fi].rust, codes.join(", ")), ret))
    }

    /// Pins taken by the console, which programs cannot use.
    fn console_pins(&self) -> Vec<(&'static str, &'static str)> {
        match (self.board.console, self.chip.family) {
            (Console::Usb, Family::Esp32c3) => vec![("USB D-", "GPIO18"), ("USB D+", "GPIO19")],
            (Console::Usb, _) => vec![],
            (Console::Uart, _) => vec![("TX", self.board.tx), ("RX", self.board.rx)],
        }
    }

    /// A pin name → (port, n), refusing the console pins.
    fn resolve_user_pin(&self, line: u32, name: &str) -> Result<periph::P, String> {
        let (port, n) = chips::resolve_pin(self.chip, name).map_err(|e| self.err(line, e))?;
        for (role, p) in self.console_pins() {
            if chips::resolve_pin(self.chip, p) == Ok((port, n)) {
                let what = if role.starts_with("USB") { "USB console" } else { "serial console" };
                return Err(self.err(
                    line,
                    format!("{} is the {} {} pin on the {} (used by print)", name, what, role, self.board.name),
                ));
            }
        }
        Ok((port, n))
    }

    fn pin_literal(&self, line: u32, e: &Expr) -> Result<String, String> {
        let Expr::Str(s) = e else {
            return Err(self.err(
                line,
                format!("mcu.pin(...) needs a pin name as a string literal, e.g. mcu.pin({})", self.chip.family.pin_example()),
            ));
        };
        let (port, n) = self.resolve_user_pin(line, s.as_str())?;
        Ok(format!("rt::Pin::at({}, {})", port, n))
    }

    /// Which pin an expression is, when that is known at compile time: a pin
    /// name, mcu.pin("…"), mcu.led(), mcu.button(), a const pin, or one of
    /// these followed by .output() / .input…().
    fn static_pin(&self, cx: &Cx, e: &Expr) -> Result<Option<periph::P>, String> {
        let line = cx.line;
        match e {
            Expr::Str(s) => Ok(Some(self.resolve_user_pin(line, s.as_str())?)),
            Expr::Ident(n) => Ok(self.lookup(cx, n).and_then(|v| v.pin)),
            Expr::Call { callee, args } => {
                let member = match &**callee {
                    Expr::Access { target, field } if self.is_module(cx, target) => Some(field.as_str()),
                    Expr::Ident(n) if self.lookup(cx, n).is_none() => self.members.get(&n.text).map(|s| s.as_str()),
                    Expr::Access { target, field } if matches!(field.as_str(), "output" | "input" | "inputPullUp" | "inputPullDown") => {
                        return self.static_pin(cx, target);
                    }
                    _ => None,
                };
                match (member, args.first()) {
                    (Some("pin"), Some(a)) => self.static_pin(cx, a),
                    (Some(m @ ("led" | "button")), None) => {
                        let p = if m == "led" { self.board.led } else { self.board.button };
                        if p.is_empty() {
                            return Ok(None);
                        }
                        Ok(Some(chips::resolve_pin(self.chip, p).map_err(|e| self.err(line, e))?))
                    }
                    _ => Ok(None),
                }
            }
            _ => Ok(None),
        }
    }

    /// A pin argument that must be known at compile time (PWM, ADC).
    fn fixed_pin(&self, cx: &Cx, what: &str, e: &Expr) -> Result<periph::P, String> {
        match self.static_pin(cx, e)? {
            Some(p) => Ok(p),
            None => Err(self.err(
                cx.line,
                format!(
                    "{} needs a pin known at compile time: a name like {}, mcu.led(), or a const pin",
                    what,
                    self.chip.family.pin_example()
                ),
            )),
        }
    }

    /// `{ key: value, … }` options; every key must be one of `allowed`.
    fn options<'e>(&self, line: u32, what: &str, e: Option<&'e Expr>, allowed: &[&str]) -> Result<HashMap<String, &'e Expr>, String> {
        let mut m = HashMap::new();
        let Some(e) = e else { return Ok(m) };
        let Expr::Map(items) = e else {
            return Err(self.err(line, format!("the options of {} are written {{ {}: … }}", what, allowed[0])));
        };
        for (k, v) in items {
            if !allowed.contains(&k.as_str()) {
                return Err(self.err(line, format!("{} has no option '{}' (options: {})", what, k, allowed.join(", "))));
            }
            m.insert(k.to_string(), v);
        }
        Ok(m)
    }

    /// An int option, or `default` when it is missing.
    fn int_option(&mut self, cx: &mut Cx, what: &str, opts: &HashMap<String, &Expr>, key: &str, default: i64) -> Result<String, String> {
        match opts.get(key) {
            Some(e) => self.arg_of(cx, &format!("option '{}' of {}", key, what), e, Ty::Int),
            None => Ok(default.to_string()),
        }
    }

    /// A pin option (a pin name or a known pin), or the board's default.
    fn pin_option(&self, cx: &Cx, opts: &HashMap<String, &Expr>, key: &str, default: &str) -> Result<periph::P, String> {
        match opts.get(key) {
            Some(e) => self.fixed_pin(cx, &format!("option '{}'", key), e),
            None => self.resolve_user_pin(cx.line, default),
        }
    }

    /// An event handler: a top-level `fn` without parameters, or `() => { … }`.
    /// Returns its slot (bit in the pending mask).
    fn handler(&mut self, cx: &mut Cx, e: &Expr) -> Result<usize, String> {
        self.handler_opts(cx, e, None, false)
    }

    /// The slot of the handler whose function is `fi` (the first one registered with it).
    fn handler_slot_of(&self, fi: usize) -> Option<usize> {
        self.handler_fns.iter().position(|&h| h == fi)
    }

    /// A handler with optional `{ immediate: true }` (when `can_be_immediate`).
    fn handler_opts(&mut self, cx: &mut Cx, e: &Expr, opts: Option<&Expr>, can_be_immediate: bool) -> Result<usize, String> {
        let line = cx.line;
        let o = self.options(line, "the handler", opts, &["immediate"])?;
        let immediate = match o.get("immediate") {
            None | Some(Expr::Bool(false)) => false,
            Some(Expr::Bool(true)) => true,
            Some(_) => return Err(self.err(line, "immediate is true or false (a literal)")),
        };
        if immediate && !can_be_immediate {
            return Err(self.err(line, "only pin events (onPress, onRelease, onEdge) and serial.onReceive on a UART/USB console with an interrupt can be immediate"));
        }
        let fi = match e {
            fe if self.fn_ref(cx, fe).is_some() => self.fn_ref(cx, fe).unwrap(),
            Expr::Fn { params, body } => {
                if !params.is_empty() {
                    return Err(self.err(line, "an event handler takes no parameters"));
                }
                self.anon += 1;
                let name = format!("handler{}", self.anon);
                self.declare_fn(line, &name, &[], body)?;
                self.fn_index[&name]
            }
            _ => {
                return Err(self.err(
                    line,
                    "an event handler is a function name (fn onPress() { … } … button.onPress(onPress)) or () => { … }",
                ));
            }
        };
        if !self.funcs[fi].params.is_empty() {
            return Err(self.err(line, format!("event handler '{}' must take no parameters", self.funcs[fi].name)));
        }
        if self.handlers.len() >= MAX_HANDLERS {
            return Err(self.err(line, format!("at most {} event handlers", MAX_HANDLERS)));
        }
        self.compile_fn(fi)?;
        self.handlers.push(format!("let _ = f_{}();", self.funcs[fi].rust));
        self.handler_fns.push(fi);
        self.immediate.push(if immediate { Some(fi as u32) } else { None });
        let _ = line;
        Ok(self.handlers.len() - 1)
    }

    /// A network handler with one parameter of type `ty` (`(req) => …`): the
    /// dispatcher calls it once per waiting item, `take` names the runtime
    /// function that hands them out, `after` runs after each call.
    fn handler_param(&mut self, cx: &mut Cx, e: &Expr, ty: Ty, take: &str, after: &str) -> Result<usize, String> {
        let line = cx.line;
        let fi = match e {
            fe if self.fn_ref(cx, fe).is_some() => self.fn_ref(cx, fe).unwrap(),
            Expr::Fn { params, body } => {
                if params.len() > 1 {
                    return Err(self.err(line, format!("this handler takes one parameter (the {})", ty.name())));
                }
                self.anon += 1;
                let name = format!("handler{}", self.anon);
                self.declare_fn(line, &name, params, body)?;
                self.fn_index[&name]
            }
            _ => return Err(self.err(line, format!("a handler here is a function name or ({}) => {{ … }}", ty.name()))),
        };
        match self.funcs[fi].params.len() {
            0 => {}
            1 => {
                let (pn, pt) = self.funcs[fi].params[0].clone();
                // an unannotated parameter (int by default) takes the handler's type
                if pt != ty && pt != Ty::Int {
                    return Err(self.err(line, format!("parameter '{}' of this handler is a {}, not {}", pn, ty.name(), pt.name())));
                }
                self.funcs[fi].params[0].1 = ty;
            }
            _ => return Err(self.err(line, format!("this handler takes one parameter (the {})", ty.name()))),
        }
        if self.handlers.len() >= MAX_HANDLERS {
            return Err(self.err(line, format!("at most {} event handlers", MAX_HANDLERS)));
        }
        self.compile_fn(fi)?;
        let arg = if self.funcs[fi].params.is_empty() { String::new() } else { format!("{}(h)", ty.rust()) };
        let slot = self.handlers.len();
        self.handlers.push(format!("while let Some(h) = rt::{}({}) {{ let _ = f_{}({}); {} }}", take, slot, self.funcs[fi].rust, arg, after.replace("{h}", "h")));
        self.handler_fns.push(fi);
        self.immediate.push(None);
        Ok(slot)
    }

    /// Records that the function being compiled waits or uses a shared bus.
    fn note_block(&mut self, cx: &Cx, what: &str) {
        if let Some(f) = cx.func {
            if self.funcs[f].blocks.is_none() {
                self.funcs[f].blocks = Some((cx.line, what.to_string()));
            }
            // waits are fine on the second core; buses, the display, the network, the card… are not
            let is_wait = what.starts_with("mcu.delay") || what == "mcu.poll" || what == "serial.flush" || what.starts_with("channel.") || what.starts_with("mutex.");
            if !is_wait && self.funcs[f].shared.is_none() {
                self.funcs[f].shared = Some((cx.line, what.to_string()));
            }
        }
    }

    /// Records that the code being compiled touches global `name`.
    fn note_global(&mut self, cx: &Cx, name: &str) {
        let list = match cx.func {
            Some(f) => &mut self.funcs[f].globals,
            None => &mut self.main_globals,
        };
        if !list.iter().any(|g| g == name) {
            list.push(name.to_string());
        }
    }

    /// Functions reachable from `start` (inclusive), by the recorded calls.
    fn reachable(&self, start: &[usize]) -> Vec<usize> {
        let mut seen = vec![false; self.funcs.len()];
        let mut stack: Vec<usize> = start.to_vec();
        let mut out = vec![];
        while let Some(i) = stack.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            out.push(i);
            stack.extend(self.funcs[i].calls.iter().copied());
        }
        out
    }

    /// The second core may not share plain mutable globals with the rest of the
    /// program, nor use the peripherals and services of the main core.
    fn check_cores(&self) -> Result<(), String> {
        if self.spawned.is_empty() {
            return Ok(());
        }
        let handlers: Vec<usize> = self.handler_fns.clone();
        let mut main_side = self.main_calls.clone();
        main_side.extend(handlers);
        let main_reach = self.reachable(&main_side);
        let mut main_globals: Vec<String> = self.main_globals.clone();
        for &j in &main_reach {
            main_globals.extend(self.funcs[j].globals.iter().cloned());
        }
        for &(fi, line) in &self.spawned {
            for j in self.reachable(&[fi]) {
                if let Some((l, what)) = &self.funcs[j].shared {
                    return Err(self.err(*l, format!("{} is used on the second core (in '{}'): the display, the buses, the network, the card, the flash store and the widgets belong to the main core; send a value over a channel instead", what, self.funcs[j].name)));
                }
                for g in &self.funcs[j].globals {
                    if main_globals.contains(g) {
                        return Err(self.err(line, format!("'{}' is changed by the second core and used by the main program too: share it with mcu.atomic(…) or send it over mcu.channel(…) (plain variables are not safe between cores)", g.trim_start_matches("g_"))));
                    }
                }
            }
        }
        Ok(())
    }

    /// An immediate handler runs inside an interrupt: it (and what it calls)
    /// must not wait (delay, poll, serial.flush) nor use I2C / SPI, which the
    /// interrupted code may be in the middle of using.
    fn check_immediate(&self) -> Result<(), String> {
        for fi in self.immediate.iter().flatten().chain(self.critical_fns.iter().map(|f| f as &u32)) {
            let mut seen = vec![false; self.funcs.len()];
            let mut stack = vec![*fi as usize];
            while let Some(i) = stack.pop() {
                if std::mem::replace(&mut seen[i], true) {
                    continue;
                }
                if let Some((l, what)) = &self.funcs[i].blocks {
                    let via = if i == *fi as usize { String::new() } else { format!(" (in '{}', called by the handler)", self.funcs[i].name) };
                    return Err(self.err(
                        *l,
                        format!("{} cannot be used in an immediate handler{}: it runs inside the interrupt (use a normal handler, which runs at delay/poll)", what, via),
                    ));
                }
                stack.extend(self.funcs[i].calls.iter().copied());
            }
        }
        Ok(())
    }

    fn mcu_call(&mut self, cx: &mut Cx, member: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let l = l16(line);
        match member {
            "pin" => {
                self.args_n(line, "mcu.pin", args, 1)?;
                Ok((self.pin_literal(line, &args[0])?, Ty::Pin))
            }
            "led" | "button" => {
                self.args_n(line, &format!("mcu.{}", member), args, 0)?;
                let p = if member == "led" { self.board.led } else { self.board.button };
                if p.is_empty() {
                    return Err(self.err(
                        line,
                        format!("the {} has no user {}: wire one and use mcu.pin(...), e.g. mcu.pin({})", self.board.name, member, self.chip.family.pin_example()),
                    ));
                }
                let (port, n) = chips::resolve_pin(self.chip, p).map_err(|e| self.err(line, e))?;
                Ok((format!("rt::Pin::at({}, {})", port, n), Ty::Pin))
            }
            "delay" => {
                self.args_n(line, "mcu.delay", args, 1)?;
                let c = self.arg_of(cx, "mcu.delay", &args[0], Ty::Dur)?;
                self.note_block(cx, "mcu.delay");
                Ok((format!("rt::delay_ms({})", c), Ty::Unit))
            }
            "delayMs" | "delayUs" => {
                self.args_n(line, &format!("mcu.{}", member), args, 1)?;
                let c = self.arg_of(cx, &format!("mcu.{}", member), &args[0], Ty::Int)?;
                let f = if member == "delayMs" { "delay_ms" } else { "delay_us" };
                self.note_block(cx, &format!("mcu.{}", member));
                Ok((format!("rt::{}({})", f, c), Ty::Unit))
            }
            "millis" | "micros" => {
                self.args_n(line, &format!("mcu.{}", member), args, 0)?;
                Ok((format!("rt::{}()", member), Ty::Int))
            }
            "poll" => {
                self.args_n(line, "mcu.poll", args, 0)?;
                self.note_block(cx, "mcu.poll");
                Ok(("rt::poll()".into(), Ty::Unit))
            }
            "timer" => {
                // mcu.timer(period, handler, { oneShot, immediate }): a duration is in ms, an int in µs
                if args.len() < 2 || args.len() > 3 {
                    return Err(self.err(line, "mcu.timer(period, handler, { oneShot, immediate }): a duration (1ms) or microseconds (500)"));
                }
                let (c, t) = self.expr(cx, &args[0])?;
                let us = match t {
                    Ty::Dur => format!("rt::mul({}, 1000, {})", c, l),
                    Ty::Int => c,
                    t => return Err(self.err(line, format!("the period is a duration or an int of microseconds, not {}", t.name()))),
                };
                let o = self.options(line, "mcu.timer", args.get(2), &["oneShot", "immediate"])?;
                let one_shot = self.lit_bool(line, &o, "oneShot", false)?;
                let imm = match o.get("immediate") {
                    Some(e) => Some(Expr::Map(vec![("immediate".to_string().into(), (*e).clone())])),
                    None => None,
                };
                let slot = self.handler_opts(cx, &args[1], imm.as_ref(), true)?;
                self.timers_used = true;
                Ok((format!("rt::timer_new({}, {}, {})", us, one_shot, slot), Ty::Timer))
            }
            "elapsed" => {
                self.args_n(line, "mcu.elapsed", args, 1)?;
                let since = self.arg_of(cx, "mcu.elapsed", &args[0], Ty::Int)?;
                Ok((format!("rt::millis().wrapping_sub({})", since), Ty::Int))
            }
            "delayMicros" => {
                self.args_n(line, "mcu.delayMicros", args, 1)?;
                let c = self.arg_of(cx, "mcu.delayMicros", &args[0], Ty::Int)?;
                self.note_block(cx, "mcu.delayMicros");
                Ok((format!("rt::delay_us({})", c), Ty::Unit))
            }
            "spawn" => {
                // mcu.spawn(fn, { core: 1, stack })
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, "mcu.spawn(fn, { core: 1, stack: 8192 })"));
                }
                let fi = match &args[0] {
                    fe if self.fn_ref(cx, fe).is_some() => self.fn_ref(cx, fe).unwrap(),
                    _ => return Err(self.err(line, "mcu.spawn takes the name of a top-level fn without parameters")),
                };
                if !self.funcs[fi].params.is_empty() {
                    return Err(self.err(line, "the function given to mcu.spawn takes no parameters"));
                }
                let o = self.options(line, "mcu.spawn", args.get(1), &["core", "stack"])?;
                let core = self.lit_int(line, &o, "core", 1)?;
                if core != 1 {
                    return Err(self.err(line, "core is 1 (the second core; the main program is core 0)"));
                }
                let stack = self.lit_int(line, &o, "stack", 8192)?;
                if !(1024..=65536).contains(&stack) {
                    return Err(self.err(line, "stack: 1024..65536 bytes"));
                }
                self.core1_stack = stack as u32;
                if cx.func.is_some() {
                    return Err(self.err(line, "mcu.spawn is called from the top-level code"));
                }
                self.compile_fn(fi)?;
                self.spawned.push((fi, line));
                self.features.cores = true;
                Ok((format!("rt::spawn_core1(f_{})", self.funcs[fi].rust), Ty::Bool))
            }
            "coreId" | "cores" | "coreRunning" => {
                self.args_n(line, &format!("mcu.{}", member), args, 0)?;
                let cores = if matches!(self.chip.family, Family::Esp32 | Family::Rp2040) { 2 } else { 1 };
                match member {
                    "cores" => Ok((cores.to_string(), Ty::Int)),
                    "coreId" => Ok(("(rt::core_id_hw() as i32)".into(), Ty::Int)),
                    _ => {
                        self.features.cores = true;
                        Ok(("rt::core1_running()".into(), Ty::Bool))
                    }
                }
            }
            "channel" => {
                // mcu.channel(capacity, "int" | "str" | "bytes")
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, "mcu.channel(capacity, \"int\" | \"str\" | \"bytes\")"));
                }
                let cap = self.arg_of(cx, "mcu.channel", &args[0], Ty::Int)?;
                let ty = match args.get(1) {
                    None => Ty::ChanInt,
                    Some(Expr::Str(t)) => match t.as_str() {
                        "int" => Ty::ChanInt,
                        "str" => Ty::ChanStr,
                        "bytes" => Ty::ChanBytes,
                        other => return Err(self.err(line, format!("a channel carries \"int\", \"str\" or \"bytes\", not '{}'", other))),
                    },
                    Some(_) => return Err(self.err(line, "the element type is a string literal: \"int\", \"str\" or \"bytes\"")),
                };
                self.features.cores = true;
                Ok((format!("rt::Chan::new({})", cap), ty))
            }
            "atomic" => {
                self.args_n(line, "mcu.atomic", args, 1)?;
                let v = self.arg_of(cx, "mcu.atomic", &args[0], Ty::Int)?;
                self.features.cores = true;
                Ok((format!("rt::Atomic::new({})", v), Ty::Atomic))
            }
            "mutex" => {
                self.args_n(line, "mcu.mutex", args, 0)?;
                self.features.cores = true;
                Ok(("rt::Mutex::new()".into(), Ty::Mutex))
            }
            "task" => {
                // mcu.task(fn, { stack, priority, name })
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, "mcu.task(fn, { stack, priority, name })"));
                }
                let o = self.options(line, "mcu.task", args.get(1), &["stack", "priority", "name"])?;
                let callee = args[0].clone();
                self.task_new(cx, &callee, &o)
            }
            "delayUntil" => {
                self.args_n(line, "mcu.delayUntil", args, 1)?;
                let t = self.arg_of(cx, "mcu.delayUntil", &args[0], Ty::Int)?;
                self.note_block(cx, "mcu.delayUntil");
                Ok((format!("rt::delay_until({})", t), Ty::Unit))
            }
            "cpuMain" => {
                self.args_n(line, "mcu.cpuMain", args, 0)?;
                self.features.tasks = true;
                Ok(("rt::cpu_main()".into(), Ty::Int))
            }
            "yield" => {
                self.args_n(line, "mcu.yield", args, 0)?;
                self.features.tasks = true;
                self.note_block(cx, "mcu.yield");
                Ok(("rt::yield_now()".into(), Ty::Unit))
            }
            "tasks" => {
                self.args_n(line, "mcu.tasks", args, 0)?;
                self.features.tasks = true;
                Ok(("rt::task_count()".into(), Ty::Int))
            }
            "taskInfo" => {
                self.args_n(line, "mcu.taskInfo", args, 1)?;
                let i = self.arg_of(cx, "mcu.taskInfo", &args[0], Ty::Int)?;
                self.features.tasks = true;
                Ok((format!("rt::task_info({})", i), Ty::Str))
            }
            "tasksSupported" => {
                self.args_n(line, "mcu.tasksSupported", args, 0)?;
                self.features.tasks = true;
                Ok(("rt::tasks_supported()".into(), Ty::Bool))
            }
            "every" => {
                self.args_n(line, "mcu.every", args, 2)?;
                let ms = self.arg_of(cx, "mcu.every", &args[0], Ty::Dur)?;
                let slot = self.handler(cx, &args[1])?;
                Ok((format!("rt::every({}, {})", ms, slot), Ty::Unit))
            }
            "temperature" => {
                if args.len() > 1 {
                    return Err(self.err(line, "mcu.temperature takes optional { offset, gain }: °C = reading × gain / 1000 + offset"));
                }
                let raw = match periph::adc_internal(self.chip, "temp") {
                    Some(Ok(_)) => "rt::temperature()".to_string(),
                    _ if self.chip.family == Family::Esp32c3 => "rt::temperature()".to_string(),
                    _ => return Err(self.err(line, format!("the {} has no internal temperature sensor in this runtime", self.chip.display_name()))),
                };
                // calibration: °C = reading × gain / 1000 + offset (gain in thousandths)
                let opts = self.options(line, "mcu.temperature", args.first(), &["offset", "gain"])?;
                if opts.is_empty() {
                    return Ok((raw, Ty::Int));
                }
                let gain = self.int_option(cx, "mcu.temperature", &opts, "gain", 1000)?;
                let offset = self.int_option(cx, "mcu.temperature", &opts, "offset", 0)?;
                Ok((format!("rt::add(rt::div(rt::mul({}, {}, {l}), 1000, {l}), {}, {l})", raw, gain, offset), Ty::Int))
            }
            "adc" | "analog" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, format!("mcu.{}(pin, {{ samples, resolution, reference }})", member)));
                }
                let internal = match &args[0] {
                    Expr::Str(s) => periph::adc_internal(self.chip, s.as_str())
                        .or_else(|| periph::adc_analog_only(self.chip, s.as_str()).map(Ok))
                        .or_else(|| periph::adc_nth(self.chip, self.board, s.as_str())),
                    _ => None,
                };
                let m = match internal {
                    Some(r) => r.map_err(|e| self.err(line, e))?,
                    None => {
                        let p = self.fixed_pin(cx, &format!("mcu.{}", member), &args[0])?;
                        periph::adc(self.chip, p).map_err(|e| self.err(line, e))?
                    }
                };
                let opts = self.options(line, &format!("mcu.{}", member), args.get(1), &["samples", "resolution", "reference", "range"])?;
                let samples = self.int_option(cx, "mcu.analog", &opts, "samples", 1)?;
                let bits = self.int_option(cx, "mcu.analog", &opts, "resolution", 0)?;
                // the low range: the ATmega328P's internal 1.1 V reference, the ESP chips' 0 dB attenuation (about 0..1 V)
                let is_board_analog0 = matches!(&args[0], Expr::Str(s) if s.as_str() == "analog0") && self.board.analog_low;
                let internal_ref = match opts.get("reference").or(opts.get("range")) {
                    None => is_board_analog0,
                    Some(Expr::Str(r)) if matches!(r.as_str(), "internal" | "1.1V" | "1V" | "low") => {
                        if !matches!(self.chip.family, Family::Avr | Family::Esp32 | Family::Esp32c3) {
                            return Err(self.err(line, "range: \"1V\" exists on the ATmega328P (its 1.1 V reference) and the ESP chips (0 dB attenuation); the Pico and the STM32 measure against their fixed 3.3 V"));
                        }
                        true
                    }
                    Some(Expr::Str(r)) if matches!(r.as_str(), "default" | "supply" | "3.3V" | "5V" | "full") => false,
                    Some(_) => return Err(self.err(line, "range is \"3.3V\" (the default) or \"1V\" (a literal)")),
                };
                Ok((format!("rt::Analog::new(rt::Adc::new({}, {}, {}), {}, {}, {})", m.ch, m.pin.0, m.pin.1, samples, bits, internal_ref), Ty::Adc))
            }
            "pwm" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, "mcu.pwm takes a pin and optionally { freq: hertz }, e.g. mcu.pwm(\"PA5\", { freq: 1000 })"));
                }
                let p = self.fixed_pin(cx, "mcu.pwm", &args[0])?;
                let m = periph::pwm(self.chip, p).map_err(|e| self.err(line, e))?;
                self.pwm_units.push(m.unit);
                let opts = self.options(line, "mcu.pwm", args.get(1), &["freq"])?;
                let freq = self.int_option(cx, "mcu.pwm", &opts, "freq", 1000)?;
                Ok((format!("rt::Pwm::new({}, {}, {}, {}, {}, {}, {})", p.0, p.1, m.unit, m.ch, m.af, freq, l), Ty::Pwm))
            }
            "i2c" => {
                if args.len() > 1 {
                    return Err(self.err(line, "mcu.i2c takes optional { sda, scl, freq }"));
                }
                let opts = self.options(line, "mcu.i2c", args.first(), &["sda", "scl", "freq"])?;
                Ok((self.i2c_new(cx, &opts)?, Ty::I2c))
            }
            "spi" => {
                if args.len() > 1 {
                    return Err(self.err(line, "mcu.spi takes optional { sck, mosi, miso, freq, mode, bitOrder, cs }"));
                }
                let opts = self.options(line, "mcu.spi", args.first(), &["sck", "mosi", "miso", "freq", "mode", "bitOrder", "cs"])?;
                let (dsck, dmosi, dmiso) = periph::default_spi(self.board);
                let sck = self.pin_option(cx, &opts, "sck", dsck)?;
                let mosi = self.pin_option(cx, &opts, "mosi", dmosi)?;
                let miso = self.pin_option(cx, &opts, "miso", dmiso)?;
                let m = periph::spi(self.chip, sck, mosi, miso).map_err(|e| self.err(line, e))?;
                let freq = self.int_option(cx, "mcu.spi", &opts, "freq", 1_000_000)?;
                let mode = self.lit_int(line, &opts, "mode", 0)?;
                if !(0..=3).contains(&mode) {
                    return Err(self.err(line, "mode: 0..3 (CPOL / CPHA)"));
                }
                let lsb = match opts.get("bitOrder") {
                    None => false,
                    Some(Expr::Str(o)) if o.as_str() == "msb" => false,
                    Some(Expr::Str(o)) if o.as_str() == "lsb" => true,
                    Some(_) => return Err(self.err(line, "bitOrder: \"msb\" (the default) or \"lsb\" (a literal)")),
                };
                let mut code = format!(
                    "rt::Spi::new({}, {}, ({}, {}), ({}, {}), ({}, {}), {}, {}, {})",
                    m.unit, m.af, sck.0, sck.1, mosi.0, mosi.1, miso.0, miso.1, freq, mode, l
                );
                if let Some(e) = opts.get("cs") {
                    let p = self.fixed_pin(cx, "option 'cs'", e)?;
                    if [sck, mosi, miso].contains(&p) {
                        return Err(self.err(line, "cs is a pin of its own, not SCK / MOSI / MISO"));
                    }
                    code.push_str(&format!(".with_cs(rt::Pin::at({}, {}))", p.0, p.1));
                }
                if lsb {
                    code.push_str(".with_lsb(true)");
                }
                Ok((code, Ty::Spi))
            }
            "rgb" => {
                self.args_n(line, "mcu.rgb", args, 3)?;
                let r = self.arg_of(cx, "mcu.rgb", &args[0], Ty::Int)?;
                let g = self.arg_of(cx, "mcu.rgb", &args[1], Ty::Int)?;
                let b = self.arg_of(cx, "mcu.rgb", &args[2], Ty::Int)?;
                // a plain RGB565 int; computed here so it works on every chip
                Ok((format!("((({}).clamp(0, 255) >> 3) << 11 | (({}).clamp(0, 255) >> 2) << 5 | (({}).clamp(0, 255) >> 3))", r, g, b), Ty::Int))
            }
            "display" => self.display_new(cx, args),
            "sd" => self.sd_new(cx, args),
            "uart" => self.uart_new(cx, args),
            "lora" => self.lora_new(cx, args),
            "critical" => {
                // a top-level fn without parameters, or () => { … }; waits are refused inside (like an immediate handler)
                self.args_n(line, "mcu.critical", args, 1)?;
                let fi = match &args[0] {
                    fe if self.fn_ref(cx, fe).is_some() => self.fn_ref(cx, fe).unwrap(),
                    Expr::Fn { params, body } => {
                        if !params.is_empty() {
                            return Err(self.err(line, "the function of mcu.critical takes no parameters"));
                        }
                        self.anon += 1;
                        let name = format!("critical{}", self.anon);
                        self.declare_fn(line, &name, &[], body)?;
                        self.fn_index[&name]
                    }
                    _ => return Err(self.err(line, "mcu.critical(f): a function name or () => { … }; it runs with interrupts masked")),
                };
                if !self.funcs[fi].params.is_empty() {
                    return Err(self.err(line, "the function of mcu.critical takes no parameters"));
                }
                self.critical_fns.push(fi as u32);
                if let Some(f) = cx.func {
                    if !self.funcs[f].calls.contains(&fi) {
                        self.funcs[f].calls.push(fi);
                    }
                } else if !self.main_calls.contains(&fi) {
                    self.main_calls.push(fi);
                }
                Ok((format!("rt::critical_run(f_{})", self.funcs[fi].rust), Ty::Unit))
            }
            "interrupts" => {
                self.args_n(line, "mcu.interrupts", args, 1)?;
                let on = self.arg_of(cx, "mcu.interrupts", &args[0], Ty::Bool)?;
                Ok((format!("rt::interrupts_set({})", on), Ty::Unit))
            }
            "inInterrupt" => {
                self.args_n(line, "mcu.inInterrupt", args, 0)?;
                Ok(("rt::in_isr()".into(), Ty::Bool))
            }
            "isrQueue" => {
                // an int channel: trySend from an immediate handler, receive / tryReceive in the main program
                self.args_n(line, "mcu.isrQueue", args, 1)?;
                let cap = match &args[0] {
                    Expr::Int(n) if (1..=256).contains(n) => *n,
                    _ => return Err(self.err(line, "mcu.isrQueue(capacity): 1..256 (a literal)")),
                };
                self.features.cores = true;
                Ok((format!("rt::Chan::new({})", cap), Ty::ChanInt))
            }
            "handled" | "missed" => {
                self.args_n(line, &format!("mcu.{}", member), args, 1)?;
                let slot = match &args[0] {
                    Expr::Ident(n) if self.lookup(cx, n).is_none() && self.fn_index.contains_key(&n.text) => {
                        let fi = self.fn_index[&n.text];
                        self.handler_slot_of(fi).ok_or_else(|| self.err(line, format!("'{}' is not registered as a handler (yet): mcu.{} takes the function of an onInterrupt / onPress / timer handler", n.text, member)))?
                    }
                    _ => return Err(self.err(line, format!("mcu.{}(handler): the handler's function name", member))),
                };
                let k = if member == "handled" { 0 } else { 1 };
                Ok((format!("rt::handler_counts({}).{}", slot, k), Ty::Int))
            }
            "reset" => {
                self.args_n(line, "mcu.reset", args, 0)?;
                self.note_block(cx, "mcu.reset");
                Ok(("rt::reset_now()".into(), Ty::Unit))
            }
            "resetReason" => {
                self.args_n(line, "mcu.resetReason", args, 0)?;
                Ok(("rt::reset_reason()".into(), Ty::Str))
            }
            "watchdog" => {
                self.args_n(line, "mcu.watchdog", args, 1)?;
                let (c, t) = self.expr(cx, &args[0])?;
                let ms = match t {
                    Ty::Dur | Ty::Int => c,
                    t => return Err(self.err(line, format!("mcu.watchdog(timeout): a duration (2s) or ms, not {}", t.name()))),
                };
                let max = match self.chip.family {
                    Family::Rp2040 => "8388 ms",
                    Family::Avr => "16 ms .. 8 s (the nearest of 10 steps)",
                    Family::F1 | Family::F4 => "32 s (the LSI is about ±10 %)",
                    _ => "the RTC watchdog's range",
                };
                let _ = max;
                self.note_block(cx, "mcu.watchdog");
                Ok((format!("rt::Watchdog::new({}, {})", ms, l), Ty::Watchdog))
            }
            "deepSleep" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, "mcu.deepSleep(duration, { wake: pin })"));
                }
                let (c, t) = self.expr(cx, &args[0])?;
                let ms = match t {
                    Ty::Dur | Ty::Int => c,
                    t => return Err(self.err(line, format!("the time to sleep is a duration (10s) or ms, not {}", t.name()))),
                };
                let opts = self.options(line, "mcu.deepSleep", args.get(1), &["wake"])?;
                let wake = match opts.get("wake") {
                    Some(e) => {
                        let p = self.fixed_pin(cx, "option 'wake'", e)?;
                        if self.chip.family == Family::Esp32c3 && p.1 > 5 {
                            return Err(self.err(line, "wake: on the ESP32-C3 only GPIO0..GPIO5 can wake the chip from deep sleep"));
                        }
                        format!("rt::Pin::at({}, {})", p.0, p.1)
                    }
                    None => "rt::Pin::NONE".to_string(),
                };
                self.note_block(cx, "mcu.deepSleep");
                Ok((format!("rt::sleep_deep({}, {})", ms, wake), Ty::Unit))
            }
            "crc16" => {
                self.args_n(line, "mcu.crc16", args, 1)?;
                let b = self.arg_of(cx, "mcu.crc16", &args[0], Ty::Bytes)?;
                self.features.uart = true;
                Ok((format!("rt::crc16_modbus({})", b), Ty::Int))
            }
            "touch" => self.touch_new(cx, args),
            "bytes" => {
                self.args_n(line, "mcu.bytes", args, 1)?;
                let n = self.arg_of(cx, "mcu.bytes", &args[0], Ty::Int)?;
                Ok((format!("rt::Bytes::zeros({}, {})", n, l), Ty::Bytes))
            }
            "table" => {
                // mcu.table([1, 2, 0xFF, …]): constant bytes kept in flash (in program
                // memory on the AVR), of any length: fonts, lookup tables, init sequences
                self.args_n(line, "mcu.table", args, 1)?;
                let Expr::List(items) = &args[0] else {
                    return Err(self.err(line, "mcu.table takes a list of constant bytes: mcu.table([0x3E, 0x51, 0x49])"));
                };
                if items.is_empty() || items.len() > 16384 {
                    return Err(self.err(line, "a table holds 1..16384 bytes"));
                }
                let mut vals = Vec::with_capacity(items.len());
                for it in items {
                    match self.const_int(cx, it) {
                        Some(v) if (0..=255).contains(&v) => vals.push(v.to_string()),
                        Some(v) => return Err(self.err(line, format!("{} is not a byte (0..255)", v))),
                        None => return Err(self.err(line, "the items of a table are constant bytes (literals such as 0x3E), known when the program is compiled")),
                    }
                }
                let id = self.tables.len();
                self.tables.push(format!(
                    "#[cfg_attr(target_arch = \"avr\", link_section = \".progmem.data\")]\nstatic TABLE_{}: [u8; {}] = [{}];",
                    id,
                    vals.len(),
                    vals.join(",")
                ));
                Ok((format!("rt::Table::of(&TABLE_{})", id), Ty::Table))
            }
            "serial" => Err(self.err(line, "use mcu.serial.print(...), .write(...), .read() or .available()")),
            other => Err(self.err(line, format!("'mcu' has no function '{}' (available: {})", other, MCU_MEMBERS.join(", ")))),
        }
    }

    fn serial_call(&mut self, cx: &mut Cx, method: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        match method {
            "print" => self.print(cx, args, true),
            "write" => self.print(cx, args, false),
            "read" => {
                self.args_n(cx.line, "serial.read", args, 0)?;
                Ok(("rt::getc()".into(), Ty::Int))
            }
            "available" => {
                self.args_n(cx.line, "serial.available", args, 0)?;
                Ok(("rt::available()".into(), Ty::Bool))
            }
            "flush" => {
                self.args_n(cx.line, "serial.flush", args, 0)?;
                self.note_block(cx, "serial.flush");
                Ok(("rt::flush()".into(), Ty::Unit))
            }
            "readLine" => {
                self.args_n(cx.line, "serial.readLine", args, 0)?;
                self.note_block(cx, "serial.readLine");
                Ok(("rt::read_line()".into(), Ty::Str))
            }
            "readBytes" => {
                self.args_n(cx.line, "serial.readBytes", args, 0)?;
                Ok(("rt::rx_bytes()".into(), Ty::Bytes))
            }
            "onReceive" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(cx.line, "serial.onReceive takes a handler and optionally { immediate: true }"));
                }
                let polled = self.chip.family.is_esp();
                let slot = self.handler_opts(cx, &args[0], args.get(1), !polled)?;
                Ok((format!("rt::on_receive({})", slot), Ty::Unit))
            }
            other => Err(self.err(cx.line, format!("serial has no method '{}' (print, write, read, readLine, readBytes, available, flush, onReceive)", other))),
        }
    }

    fn pin_call(&mut self, cx: &mut Cx, target: &Expr, obj: String, method: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let simple = |s: &Self, n: usize| s.args_n(line, &format!("pin.{}", method), args, n);
        match method {
            "output" => {
                simple(self, 0)?;
                Ok((format!("{}.output()", obj), Ty::Pin))
            }
            "input" | "inputPullUp" | "inputPullDown" => {
                simple(self, 0)?;
                if method == "inputPullDown" && self.chip.family == Family::Avr {
                    return Err(self.err(line, "the ATmega328P has no pull-down resistors: use inputPullUp() (and read true when released) or an external resistor"));
                }
                let pull = match method {
                    "input" => 0,
                    "inputPullUp" => 1,
                    _ => 2,
                };
                Ok((format!("{}.input({})", obj, pull), Ty::Pin))
            }
            "high" | "low" | "toggle" => {
                simple(self, 0)?;
                Ok((format!("{}.{}()", obj, method), Ty::Unit))
            }
            "read" => {
                simple(self, 0)?;
                Ok((format!("{}.read()", obj), Ty::Bool))
            }
            "write" => {
                simple(self, 1)?;
                let v = self.arg_of(cx, "pin.write", &args[0], Ty::Bool)?;
                Ok((format!("{}.write({})", obj, v), Ty::Unit))
            }
            "onEdge" => {
                if args.len() != 2 && args.len() != 3 {
                    return Err(self.err(line, "pin.onEdge takes an edge, a handler and optionally { immediate: true }"));
                }
                let edge = match &args[0] {
                    Expr::Str(s) => match s.as_str() {
                        "rising" => 1,
                        "falling" => 2,
                        "both" | "change" => 3,
                        other => return Err(self.err(line, format!("unknown edge '{}' (\"rising\", \"falling\" or \"both\")", other))),
                    },
                    _ => return Err(self.err(line, "pin.onEdge needs \"rising\", \"falling\" or \"both\" as a string literal")),
                };
                let slot = self.handler_opts(cx, &args[1], args.get(2), true)?;
                Ok((format!("rt::on_edge({}, {}, {}, false)", obj, edge, slot), Ty::Unit))
            }
            "onInterrupt" => {
                // pin.onInterrupt("rising" | "falling" | "change" | "low" | "high", handler, { immediate, debounce, priority })
                if args.len() != 2 && args.len() != 3 {
                    return Err(self.err(line, "pin.onInterrupt(mode, handler, { immediate, debounce, priority })"));
                }
                let mode = match &args[0] {
                    Expr::Str(s) => match s.as_str() {
                        "rising" => 1,
                        "falling" => 2,
                        "change" | "both" => 3,
                        "low" => 4,
                        "high" => 5,
                        _ => return Err(self.err(line, "the mode is \"rising\", \"falling\", \"change\", \"low\" or \"high\"")),
                    },
                    _ => return Err(self.err(line, "the mode is a string literal: \"rising\", \"falling\", \"change\", \"low\" or \"high\"")),
                };
                if mode >= 4 && matches!(self.chip.family, Family::F1 | Family::F4 | Family::Avr) {
                    return Err(self.err(line, "\"low\" / \"high\": the STM32's EXTI and the ATmega328P's pin-change interrupts see edges only — use \"falling\" / \"rising\" (the RP2040 and the ESP chips have level interrupts)"));
                }
                let o = self.options(line, "pin.onInterrupt", args.get(2), &["immediate", "debounce", "priority"])?;
                let imm = o.get("immediate").map(|e| Expr::Map(vec![("immediate".to_string().into(), (*e).clone())]));
                let debounce = self.lit_bool(line, &o, "debounce", false)?;
                let prio = match o.get("priority") {
                    Some(Expr::Int(p)) if (0..=3).contains(p) => Some(*p),
                    Some(_) => return Err(self.err(line, "priority: 0 (highest) .. 3 (a literal); the NVIC's on the STM32 and the RP2040, ignored on the ESP chips and the Uno")),
                    None => None,
                };
                let p = self.static_pin(cx, target)?;
                if let Some(p) = p {
                    if matches!(self.chip.family, Family::F1 | Family::F4) {
                        if let Some(other) = self.exti_lines.get(&p.1) {
                            if *other != p {
                                return Err(self.err(line, format!("{} and {} share EXTI line {}: the STM32 has one interrupt line per pin number, so only one of them can interrupt", periph::pin_name(self.chip, p), periph::pin_name(self.chip, *other), p.1)));
                            }
                        }
                        self.exti_lines.insert(p.1, p);
                    }
                }
                let slot = self.handler_opts(cx, &args[1], imm.as_ref(), true)?;
                let mut code = format!("{{ rt::on_edge({}, {}, {}, {});", obj, mode, slot, debounce);
                if let Some(pr) = prio {
                    code.push_str(&format!(" rt::pin_irq_priority({}, {});", obj, pr));
                }
                code.push_str(" }");
                Ok((code, Ty::Unit))
            }
            "detachInterrupt" | "off" | "on" => {
                simple(self, 0)?;
                let f = match method {
                    "detachInterrupt" => format!("rt::pin_irq_detach({})", obj),
                    "off" => format!("rt::pin_irq_enable({}, false)", obj),
                    _ => format!("rt::pin_irq_enable({}, true)", obj),
                };
                Ok((f, Ty::Unit))
            }
            "pulseCount" => {
                simple(self, 0)?;
                Ok((format!("rt::pulse_count({})", obj), Ty::Int))
            }
            "resetPulseCount" => {
                simple(self, 0)?;
                Ok((format!("rt::pulse_reset({})", obj), Ty::Unit))
            }
            // pin.onChange(h, { interrupt, debounce, immediate }) · pin.onClick(h, { interrupt, immediate })
            // · pin.onDblClick(h, { interrupt, window, immediate })
            "onChange" | "onClick" | "onDblClick" => {
                let what = format!("pin.{}", method);
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, format!("{} takes a handler and optionally {{ interrupt, debounce, window, immediate }}", what)));
                }
                let o = self.options(line, &what, args.get(1), &["interrupt", "debounce", "window", "immediate"])?;
                let interrupt = self.lit_bool(line, &o, "interrupt", true)?;
                let ms = |c: &Self, key: &str, default: i64| -> Result<i64, String> {
                    match o.get(key) {
                        None => Ok(default),
                        Some(Expr::Duration(ns)) => Ok(*ns / 1_000_000),
                        Some(Expr::Int(n)) => Ok(*n),
                        Some(_) => Err(c.err(line, format!("option '{}' is a duration (e.g. 20ms) or milliseconds, as a literal", key))),
                    }
                };
                // a button bounces: clicks are always debounced; a change only when asked
                let quiet = match (method, o.get("debounce")) {
                    ("onChange", None | Some(Expr::Bool(false))) => 0,
                    (_, None | Some(Expr::Bool(true))) => 20,
                    ("onChange", Some(_)) => ms(self, "debounce", 20)?,
                    (_, Some(Expr::Bool(false))) => return Err(self.err(line, format!("{} is always debounced (give a time: debounce: 10ms)", what))),
                    _ => ms(self, "debounce", 20)?,
                };
                let window = ms(self, "window", 400)?;
                if method != "onDblClick" && o.contains_key("window") {
                    return Err(self.err(line, "'window' is the time between the two clicks of pin.onDblClick"));
                }
                if !(0..=2000).contains(&quiet) || !(50..=5000).contains(&window) {
                    return Err(self.err(line, "debounce: 0..2s, window: 50ms..5s"));
                }
                let immediate = matches!(o.get("immediate"), Some(Expr::Bool(true)));
                if immediate && !interrupt {
                    return Err(self.err(line, format!("{}: an immediate handler runs inside the interrupt, so it needs interrupt: true", what)));
                }
                if interrupt && matches!(self.chip.family, Family::F1 | Family::F4) {
                    if let Some(p) = self.static_pin(cx, target)? {
                        if let Some(other) = self.exti_lines.get(&p.1) {
                            if *other != p {
                                return Err(self.err(line, format!("{} and {} share EXTI line {}: only one of them can interrupt — watch this one with {{ interrupt: false }}", periph::pin_name(self.chip, p), periph::pin_name(self.chip, *other), p.1)));
                            }
                        }
                        self.exti_lines.insert(p.1, p);
                    }
                }
                let imm = o.get("immediate").map(|e| Expr::Map(vec![("immediate".to_string().into(), (*e).clone())]));
                let slot = self.handler_opts(cx, &args[0], imm.as_ref(), true)?;
                self.gestures += 1;
                let (kind, pin) = match method {
                    "onChange" => (1, obj.clone()),
                    // a button to GND: pull-up, pressed = low
                    "onClick" => (2, format!("{}.input(1)", obj)),
                    _ => (3, format!("{}.input(1)", obj)),
                };
                Ok((format!("rt::on_gesture({}, {}, {}, {}, {}, {})", pin, kind, slot, interrupt, quiet, window), Ty::Unit))
            }
            "onPress" | "onRelease" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, format!("pin.{} takes a handler and optionally {{ immediate: true }}", method)));
                }
                let slot = self.handler_opts(cx, &args[0], args.get(1), true)?;
                // a button to GND: pull-up, pressed = falling edge; debounced
                let edge = if method == "onPress" { 2 } else { 1 };
                Ok((format!("rt::on_edge({}.input(1), {}, {}, true)", obj, edge, slot), Ty::Unit))
            }
            other => Err(self.err(
                line,
                format!("pin has no method '{}' (output, input, inputPullUp, inputPullDown, high, low, toggle, write, read, onEdge, onPress, onRelease, onChange, onClick, onDblClick, onInterrupt)", other),
            )),
        }
    }

    fn adc_call(&mut self, cx: &mut Cx, obj: String, method: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("adc.{}", method);
        match method {
            "read" | "millivolts" | "bits" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.{}()", obj, method), Ty::Int))
            }
            "onChange" => {
                let (a, o) = self.split_opts(line, &what, args, &["delta", "every"])?;
                self.args_n(line, &what, a, 1)?;
                let slot = self.handler_value(cx, &a[0], "analog_take", "rt::analog_value(h)")?;
                let delta = self.int_option(cx, &what, &o, "delta", 8)?;
                let every = self.dur_option(cx, &what, &o, "every", 50)?;
                Ok((format!("{}.on_change({}, {}, {})", obj, slot, delta, every), Ty::Unit))
            }
            "onAbove" | "onBelow" => {
                let (a, o) = self.split_opts(line, &what, args, &["every"])?;
                self.args_n(line, &what, a, 2)?;
                let v = self.arg_of(cx, &what, &a[0], Ty::Int)?;
                let slot = self.handler_value(cx, &a[1], "analog_take", "rt::analog_value(h)")?;
                let every = self.dur_option(cx, &what, &o, "every", 50)?;
                let f = if method == "onAbove" { "on_above" } else { "on_below" };
                Ok((format!("{}.{}({}, {}, {})", obj, f, v, slot, every), Ty::Unit))
            }
            other => Err(self.err(line, format!("adc has no method '{}' (read, millivolts, bits, onChange, onAbove, onBelow)", other))),
        }
    }

    /// A handler with an optional int parameter (`(v) => …`): `take` hands out the
    /// pending events, `value` (with `h` = what `take` returned) is the argument.
    fn handler_value(&mut self, cx: &mut Cx, e: &Expr, take: &str, value: &str) -> Result<usize, String> {
        let line = cx.line;
        let fi = match e {
            fe if self.fn_ref(cx, fe).is_some() => self.fn_ref(cx, fe).unwrap(),
            Expr::Fn { params, body } => {
                if params.len() > 1 {
                    return Err(self.err(line, "this handler takes at most one parameter (the value)"));
                }
                self.anon += 1;
                let name = format!("handler{}", self.anon);
                self.declare_fn(line, &name, params, body)?;
                self.fn_index[&name]
            }
            _ => return Err(self.err(line, "a handler here is a function name or (value) => { … }")),
        };
        let arg = match self.funcs[fi].params.len() {
            0 => String::new(),
            1 if self.funcs[fi].params[0].1 == Ty::Int => value.to_string(),
            1 => return Err(self.err(line, "the handler's parameter is the reading, an int")),
            _ => return Err(self.err(line, "this handler takes at most one parameter (the value)")),
        };
        if self.handlers.len() >= MAX_HANDLERS {
            return Err(self.err(line, format!("at most {} event handlers", MAX_HANDLERS)));
        }
        self.compile_fn(fi)?;
        let slot = self.handlers.len();
        self.handlers.push(format!("while let Some(h) = rt::{}({}) {{ let _ = f_{}({}); }}", take, slot, self.funcs[fi].rust, arg));
        self.handler_fns.push(fi);
        self.immediate.push(None);
        Ok(slot)
    }

    fn pwm_call(&mut self, cx: &mut Cx, obj: String, method: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        match method {
            "duty" | "dutyFine" => {
                self.args_n(line, &format!("pwm.{}", method), args, 1)?;
                if let Expr::Float(f) = &args[0] {
                    return Err(self.err(
                        line,
                        format!("floats are not supported: pwm.duty takes a percentage, e.g. pwm.duty({})", (f * 100.0).round() as i64),
                    ));
                }
                let v = self.arg_of(cx, &format!("pwm.{}", method), &args[0], Ty::Int)?;
                let f = if method == "duty" { "duty" } else { "duty_fine" };
                Ok((format!("{}.{}({})", obj, f, v), Ty::Unit))
            }
            "off" => {
                self.args_n(line, "pwm.off", args, 0)?;
                Ok((format!("{}.duty_fine(0)", obj), Ty::Unit))
            }
            other => Err(self.err(line, format!("pwm has no method '{}' (duty, dutyFine, off)", other))),
        }
    }

    fn i2c_call(&mut self, cx: &mut Cx, obj: String, method: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        self.note_block(cx, &format!("i2c.{}", method));
        let line = cx.line;
        let l = l16(line);
        let what = format!("i2c.{}", method);
        match method {
            "write" => {
                self.args_n(line, &what, args, 2)?;
                let a = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                let b = self.arg_of(cx, &what, &args[1], Ty::Bytes)?;
                Ok((format!("{}.write({}, {}, {})", obj, a, b, l), Ty::Bool))
            }
            "read" => {
                self.args_n(line, &what, args, 2)?;
                let a = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                let n = self.arg_of(cx, &what, &args[1], Ty::Int)?;
                Ok((format!("{}.write_read({}, rt::Bytes::EMPTY, {}, {})", obj, a, n, l), Ty::Bytes))
            }
            "writeRead" => {
                self.args_n(line, &what, args, 3)?;
                let a = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                let b = self.arg_of(cx, &what, &args[1], Ty::Bytes)?;
                let n = self.arg_of(cx, &what, &args[2], Ty::Int)?;
                Ok((format!("{}.write_read({}, {}, {}, {})", obj, a, b, n, l), Ty::Bytes))
            }
            "probe" => {
                self.args_n(line, &what, args, 1)?;
                let a = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                Ok((format!("{}.write({}, rt::Bytes::EMPTY, {})", obj, a, l), Ty::Bool))
            }
            other => Err(self.err(line, format!("i2c has no method '{}' (write, read, writeRead, probe)", other))),
        }
    }

    fn spi_call(&mut self, cx: &mut Cx, obj: String, method: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        self.note_block(cx, &format!("spi.{}", method));
        let line = cx.line;
        let what = format!("spi.{}", method);
        match method {
            "transfer" | "write" => {
                self.args_n(line, &what, args, 1)?;
                let b = self.arg_of(cx, &what, &args[0], Ty::Bytes)?;
                if method == "write" {
                    Ok((format!("{{ let _ = {}.transfer({}); }}", obj, b), Ty::Unit))
                } else {
                    Ok((format!("{}.transfer({})", obj, b), Ty::Bytes))
                }
            }
            "read" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, "spi.read(n, fill): n bytes clocked in while fill (0 by default) goes out"));
                }
                let n = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                let fill = match args.get(1) {
                    Some(e) => self.arg_of(cx, &what, e, Ty::Int)?,
                    None => "0".to_string(),
                };
                Ok((format!("{}.read_fill({}, {}, {})", obj, n, fill, l16(line)), Ty::Bytes))
            }
            "writeRead" => {
                if args.len() < 2 || args.len() > 3 {
                    return Err(self.err(line, "spi.writeRead(command, n, fill): the command bytes out, then n bytes in, under one chip select"));
                }
                let c = self.arg_of(cx, &what, &args[0], Ty::Bytes)?;
                let n = self.arg_of(cx, &what, &args[1], Ty::Int)?;
                let fill = match args.get(2) {
                    Some(e) => self.arg_of(cx, &what, e, Ty::Int)?,
                    None => "0".to_string(),
                };
                Ok((format!("{}.write_read({}, {}, {}, {})", obj, c, n, fill, l16(line)), Ty::Bytes))
            }
            "transferByte" => {
                self.args_n(line, &what, args, 1)?;
                let x = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                Ok((format!("{}.transfer_byte({})", obj, x), Ty::Int))
            }
            "select" | "deselect" => {
                self.args_n(line, &what, args, 0)?;
                let f = if method == "select" { "select" } else { "deselect" };
                Ok((format!("{{ let mut __s = {}; __s.{}({}); }}", obj, f, l16(line)), Ty::Unit))
            }
            "freq" | "mode" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.{}()", obj, method), Ty::Int))
            }
            other => Err(self.err(line, format!("spi has no method '{}' (transfer, write, read, writeRead, transferByte, select, deselect, freq, mode)", other))),
        }
    }

    fn bytes_call(&mut self, cx: &mut Cx, target: &Expr, obj: String, method: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        match method {
            "len" => {
                self.args_n(line, "bytes.len", args, 0)?;
                Ok((format!("{}.len()", obj), Ty::Int))
            }
            "push" => {
                self.args_n(line, "bytes.push", args, 1)?;
                let var = match target {
                    Expr::Ident(n) => self.lookup(cx, n),
                    _ => None,
                };
                match var {
                    Some(v) if v.mutable => {}
                    Some(_) => return Err(self.err(line, "push changes the bytes: declare the variable with let")),
                    None => return Err(self.err(line, "push needs a bytes variable")),
                }
                let v = self.arg_of(cx, "bytes.push", &args[0], Ty::Int)?;
                Ok((format!("{}.push({}, {})", obj, v, l16(line)), Ty::Unit))
            }
            "text" => {
                self.args_n(line, "bytes.text", args, 0)?;
                Ok((format!("{}.text()", obj), Ty::Str))
            }
            other => Err(self.err(line, format!("bytes has no method '{}' (len, push, text; b[i] reads and writes a byte)", other))),
        }
    }

    /// A pin name from a `{ key: "GPIO14" }` option or the board default, as the GPIO number.
    fn gpio_option(&self, line: u32, opts: &HashMap<String, &Expr>, key: &str, default: &str) -> Result<u8, String> {
        let name = match opts.get(key) {
            Some(Expr::Str(s)) => s.as_str().to_string(),
            Some(_) => return Err(self.err(line, format!("option '{}' is a pin name, e.g. \"GPIO14\"", key))),
            None => default.to_string(),
        };
        if name.is_empty() {
            return Ok(255);
        }
        Ok(self.resolve_user_pin(line, &name)?.1)
    }

    fn lit_bool(&self, line: u32, opts: &HashMap<String, &Expr>, key: &str, default: bool) -> Result<bool, String> {
        match opts.get(key) {
            None => Ok(default),
            Some(Expr::Bool(b)) => Ok(*b),
            Some(_) => Err(self.err(line, format!("option '{}' is true or false (a literal)", key))),
        }
    }

    fn lit_int(&self, line: u32, opts: &HashMap<String, &Expr>, key: &str, default: i64) -> Result<i64, String> {
        match opts.get(key) {
            None => Ok(default),
            Some(Expr::Int(n)) => Ok(*n),
            Some(_) => Err(self.err(line, format!("option '{}' is a number (a literal)", key))),
        }
    }

    /// `mcu.display({ rotation, driver, invert, bgr, mirror, width, height, freq, sck, mosi, miso, cs, dc, backlight })`.
    fn display_new(&mut self, cx: &mut Cx, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        if !self.chip.family.is_esp() {
            return Err(self.err(line, "mcu.display() is available on the ESP32 and ESP32-C3 boards (e.g. --board esp32-2432s028)"));
        }
        if args.len() > 1 {
            return Err(self.err(line, "mcu.display takes optional { rotation, driver, invert, bgr, … }"));
        }
        if self.display_items.iter().any(|l| l.contains("DISPLAY_PINS")) {
            return Err(self.err(line, "mcu.display() is called twice (keep the first one in a const)"));
        }
        let keys = ["rotation", "driver", "invert", "bgr", "mirror", "width", "height", "freq", "sck", "mosi", "miso", "cs", "dc", "backlight"];
        let opts = self.options(line, "mcu.display", args.first(), &keys)?;
        let def = self.board.display;
        if def.is_none() && !opts.contains_key("sck") {
            return Err(self.err(
                line,
                format!("the {} has no display of its own: give its pins, e.g. mcu.display({{ driver: \"ili9341\", sck: \"GPIO14\", mosi: \"GPIO13\", cs: \"GPIO15\", dc: \"GPIO2\" }})", self.board.name),
            ));
        }
        let d = def.unwrap_or(chips::DisplayPins {
            driver: "ili9341",
            sck: "",
            mosi: "",
            miso: "",
            cs: "",
            dc: "",
            backlight: "",
            width: 240,
            height: 320,
            invert: false,
            bgr: true,
        });
        let driver = match opts.get("driver") {
            Some(Expr::Str(s)) => s.as_str().to_ascii_lowercase(),
            Some(_) => return Err(self.err(line, "driver is \"ili9341\" or \"st7789\"")),
            None => d.driver.to_string(),
        };
        let model = match driver.as_str() {
            "ili9341" => "mipidsi::models::ILI9341Rgb565",
            "st7789" => "mipidsi::models::ST7789",
            other => return Err(self.err(line, format!("unknown display driver '{}' (ili9341, st7789)", other))),
        };
        let pins = [
            self.gpio_option(line, &opts, "sck", d.sck)?,
            self.gpio_option(line, &opts, "mosi", d.mosi)?,
            self.gpio_option(line, &opts, "miso", d.miso)?,
            self.gpio_option(line, &opts, "cs", d.cs)?,
            self.gpio_option(line, &opts, "dc", d.dc)?,
            self.gpio_option(line, &opts, "backlight", d.backlight)?,
        ];
        if pins[0] == 255 || pins[1] == 255 || pins[3] == 255 || pins[4] == 255 {
            return Err(self.err(line, "mcu.display needs the sck, mosi, cs and dc pins"));
        }
        let invert = self.lit_bool(line, &opts, "invert", d.invert)?;
        let bgr = self.lit_bool(line, &opts, "bgr", d.bgr)?;
        let mirror = self.lit_bool(line, &opts, "mirror", false)?;
        let w = self.lit_int(line, &opts, "width", d.width as i64)?;
        let h = self.lit_int(line, &opts, "height", d.height as i64)?;
        let mhz = self.lit_int(line, &opts, "freq", 40_000_000)? / 1_000_000;
        if !(1..=80).contains(&mhz) {
            return Err(self.err(line, "freq: 1000000..80000000 (Hz)"));
        }
        let rotation = self.int_option(cx, "mcu.display", &opts, "rotation", 1)?;
        self.features.display = true;
        self.display_items.extend([
            "/// mcu.display(): controller, pins (SCK, MOSI, MISO, CS, DC, backlight; 255 = none), size, colors.".to_string(),
            format!("pub type DisplayModel = {};", model),
            format!("pub const DISPLAY_MODEL: DisplayModel = {};", model),
            format!("pub const DISPLAY_PINS: (u8, u8, u8, u8, u8, u8) = ({}, {}, {}, {}, {}, {});", pins[0], pins[1], pins[2], pins[3], pins[4], pins[5]),
            format!("pub const DISPLAY_SIZE: (u16, u16) = ({}, {});", w, h),
            format!("pub const DISPLAY_INVERT: bool = {};", invert),
            format!("pub const DISPLAY_BGR: bool = {};", bgr),
            format!("pub const DISPLAY_MIRROR: bool = {};", mirror),
            format!("pub const DISPLAY_MHZ: u32 = {};", mhz),
        ]);
        Ok((format!("rt::Display::new({}, {})", rotation, l16(line)), Ty::Display))
    }

    /// `mcu.touch({ xMin, xMax, yMin, yMax, clk, mosi, miso, cs, irq })`.
    fn touch_new(&mut self, cx: &mut Cx, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        if !self.chip.family.is_esp() {
            return Err(self.err(line, "mcu.touch() is available on the ESP32 and ESP32-C3 boards (e.g. --board esp32-2432s028)"));
        }
        if args.len() > 1 {
            return Err(self.err(line, "mcu.touch takes optional { xMin, xMax, yMin, yMax, clk, mosi, miso, cs, irq }"));
        }
        let keys = ["xMin", "xMax", "yMin", "yMax", "clk", "mosi", "miso", "cs", "irq"];
        let opts = self.options(line, "mcu.touch", args.first(), &keys)?;
        let t = match self.board.touch {
            Some(t) => t,
            None if opts.contains_key("clk") => chips::TouchPins { clk: "", mosi: "", miso: "", cs: "", irq: "", cal: (300, 3800, 250, 3750) },
            None => return Err(self.err(line, format!("the {} has no touch controller of its own: give its pins (clk, mosi, miso, cs, irq)", self.board.name))),
        };
        let pins = [
            self.gpio_option(line, &opts, "clk", t.clk)?,
            self.gpio_option(line, &opts, "mosi", t.mosi)?,
            self.gpio_option(line, &opts, "miso", t.miso)?,
            self.gpio_option(line, &opts, "cs", t.cs)?,
            self.gpio_option(line, &opts, "irq", t.irq)?,
        ];
        let x0 = self.int_option(cx, "mcu.touch", &opts, "xMin", t.cal.0 as i64)?;
        let x1 = self.int_option(cx, "mcu.touch", &opts, "xMax", t.cal.1 as i64)?;
        let y0 = self.int_option(cx, "mcu.touch", &opts, "yMin", t.cal.2 as i64)?;
        let y1 = self.int_option(cx, "mcu.touch", &opts, "yMax", t.cal.3 as i64)?;
        self.features.display = true;
        self.display_items.push(format!(
            "/// mcu.touch(): XPT2046 pins (CLK, MOSI, MISO, CS, IRQ).\npub const TOUCH_PINS: (u8, u8, u8, u8, u8) = ({}, {}, {}, {}, {});",
            pins[0], pins[1], pins[2], pins[3], pins[4]
        ));
        Ok((format!("rt::Touch::new({}, {}, {}, {})", x0, x1, y0, y1), Ty::Touch))
    }

    fn display_call(&mut self, cx: &mut Cx, obj: String, method: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        self.note_block(cx, &format!("display.{}", method));
        let what = format!("display.{}", method);
        let ints = |s: &mut Self, cx: &mut Cx, n: usize| -> Result<Vec<String>, String> {
            s.args_n(line, &what, args, n)?;
            let mut v = vec![];
            for a in args {
                v.push(s.arg_of(cx, &what, a, Ty::Int)?);
            }
            Ok(v)
        };
        let (f, n) = match method {
            "width" | "height" => {
                self.args_n(line, &what, args, 0)?;
                return Ok((format!("{}.{}()", obj, method), Ty::Int));
            }
            "backlight" => {
                self.args_n(line, &what, args, 1)?;
                let b = self.arg_of(cx, &what, &args[0], Ty::Bool)?;
                return Ok((format!("{}.backlight({})", obj, b), Ty::Unit));
            }
            "text" => {
                // text(x, y, s, color, { size, bg })
                if args.len() < 3 || args.len() > 5 {
                    return Err(self.err(line, "display.text(x, y, text, color, { size, bg })"));
                }
                let x = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                let y = self.arg_of(cx, &what, &args[1], Ty::Int)?;
                let (sv, st) = self.expr(cx, &args[2])?;
                let sv = match st {
                    Ty::Str => sv,
                    _ => {
                        let mut parts = vec![];
                        self.print_value(cx, &args[2], &mut parts)?;
                        format!("{{ let __s = rt::str_begin({}); {}; rt::str_end(__s) }}", l16(line), parts.join("; "))
                    }
                };
                let c = match args.get(3) {
                    Some(e) if !matches!(e, Expr::Map(_)) => self.arg_of(cx, &what, e, Ty::Int)?,
                    _ => "0xFFFF".into(),
                };
                let opts = self.options(line, &what, args.iter().skip(3).find(|e| matches!(e, Expr::Map(_))), &["size", "bg"])?;
                let size = self.int_option(cx, &what, &opts, "size", 1)?;
                let bg = self.int_option(cx, &what, &opts, "bg", -1)?;
                return Ok((format!("{}.text({}, {}, {}, {}, {}, {})", obj, x, y, sv, c, size, bg), Ty::Int));
            }
            "fill" => ("fill", 1),
            "pixel" => ("pixel", 3),
            "rect" => ("rect", 5),
            "fillRect" => ("fill_rect", 5),
            "line" => ("line", 5),
            "circle" => ("circle", 4),
            "fillCircle" => ("fill_circle", 4),
            other => {
                return Err(self.err(
                    line,
                    format!("display has no method '{}' (fill, pixel, rect, fillRect, line, circle, fillCircle, text, width, height, backlight)", other),
                ))
            }
        };
        let v = ints(self, cx, n)?;
        Ok((format!("{}.{}({})", obj, f, v.join(", ")), Ty::Unit))
    }

    fn touch_call(&mut self, cx: &mut Cx, obj: String, method: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("touch.{}", method);
        match method {
            "touched" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.touched()", obj), Ty::Bool))
            }
            "x" | "y" | "rawX" | "rawY" | "pressure" => {
                self.args_n(line, &what, args, 0)?;
                let f = match method {
                    "rawX" => "raw_x",
                    "rawY" => "raw_y",
                    m => m,
                };
                Ok((format!("{}.{}()", obj, f), Ty::Int))
            }
            "onTouch" | "onRelease" => {
                self.args_n(line, &what, args, 1)?;
                let slot = self.handler(cx, &args[0])?;
                let f = if method == "onTouch" { "on_touch" } else { "on_release" };
                Ok((format!("{}.{}({})", obj, f, slot), Ty::Unit))
            }
            other => Err(self.err(line, format!("touch has no method '{}' (touched, x, y, rawX, rawY, pressure, onTouch, onRelease)", other))),
        }
    }

    // ---- widgets: mcu.ui.* -------------------------------------------------------

    /// A widget handler: `take` hands out the widgets with a waiting event; the
    /// parameter (if any) is the value (int, the default), `checked` (bool),
    /// the text (str) or the widget itself, by its annotation; `default` replaces
    /// an unannotated int.
    fn handler_ui(&mut self, cx: &mut Cx, e: &Expr, take: &str, default: Ty) -> Result<usize, String> {
        let line = cx.line;
        let fi = match e {
            fe if self.fn_ref(cx, fe).is_some() => self.fn_ref(cx, fe).unwrap(),
            Expr::Fn { params, body } => {
                if params.len() > 1 {
                    return Err(self.err(line, "a widget handler takes at most one parameter (the value)"));
                }
                self.anon += 1;
                let name = format!("handler{}", self.anon);
                self.declare_fn(line, &name, params, body)?;
                self.fn_index[&name]
            }
            _ => return Err(self.err(line, "a handler here is a function name or (value) => { … }")),
        };
        let arg = match self.funcs[fi].params.len() {
            0 => String::new(),
            1 => {
                let mut t = self.funcs[fi].params[0].1;
                if t == Ty::Int && default != Ty::Int {
                    t = default;
                    self.funcs[fi].params[0].1 = t;
                }
                match t {
                    Ty::Int => "rt::Widget(h).value()".into(),
                    Ty::Bool => "rt::Widget(h).checked()".into(),
                    Ty::Str => "rt::Widget(h).text()".into(),
                    Ty::Widget => "rt::Widget(h)".into(),
                    t => return Err(self.err(line, format!("a widget handler's parameter is an int, bool, str or widget, not {}", t.name()))),
                }
            }
            _ => return Err(self.err(line, "a widget handler takes at most one parameter (the value)")),
        };
        if self.handlers.len() >= MAX_HANDLERS {
            return Err(self.err(line, format!("at most {} event handlers", MAX_HANDLERS)));
        }
        self.compile_fn(fi)?;
        let slot = self.handlers.len();
        self.handlers.push(format!("while let Some(h) = rt::{}({}) {{ let _ = f_{}({}); }}", take, slot, self.funcs[fi].rust, arg));
        self.handler_fns.push(fi);
        self.immediate.push(None);
        Ok(slot)
    }

    /// `mcu.ui.button({ … })` and the other widgets, `mcu.ui.show(n)`, `screen()`, `theme({ … })`.
    fn ui_call(&mut self, cx: &mut Cx, f: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("mcu.ui.{}", f);
        if !self.chip.family.is_esp() {
            return Err(self.err(line, "mcu.ui is available on the ESP boards with a display (e.g. --board esp32-2432s028)"));
        }
        if !self.display_items.iter().any(|l| l.contains("DISPLAY_PINS")) || !self.display_items.iter().any(|l| l.contains("TOUCH_PINS")) {
            return Err(self.err(line, "create the display and the touch controller first: const d = mcu.display() and const t = mcu.touch()"));
        }
        self.note_block(cx, &what);
        self.ui_used = true;
        match f {
            "show" => {
                self.args_n(line, &what, args, 1)?;
                let n = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                return Ok((format!("rt::ui_show({})", n), Ty::Unit));
            }
            "screen" => {
                self.args_n(line, &what, args, 0)?;
                return Ok(("rt::ui_screen()".into(), Ty::Int));
            }
            "theme" => {
                self.args_n(line, &what, args, 1)?;
                let o = self.options(line, &what, args.first(), &["bg", "fg", "accent", "on", "size"])?;
                let mut v = vec![];
                for k in ["bg", "fg", "accent", "on", "size"] {
                    v.push(self.int_option(cx, &what, &o, k, -1)?);
                }
                return Ok((format!("rt::ui_theme({})", v.join(", ")), Ty::Unit));
            }
            _ => {}
        }
        let kind = match f {
            "button" => 1,
            "toggle" | "switch" => 2,
            "checkbox" => 3,
            "radio" => 4,
            "slider" => 5,
            "stepper" => 6,
            "progress" => 7,
            "label" => 8,
            "input" => 9,
            "select" => 10,
            "list" => 11,
            "tabs" => 12,
            "panel" => 13,
            "dialog" => 14,
            other => {
                return Err(self.err(
                    line,
                    format!("mcu.ui has no '{}' (button, toggle, checkbox, radio, slider, stepper, progress, label, input, select, list, tabs, panel, dialog, show, screen, theme)", other),
                ))
            }
        };
        if args.len() > 1 {
            return Err(self.err(line, format!("{} takes one {{ … }} of options", what)));
        }
        let keys = [
            "x", "y", "w", "h", "text", "items", "value", "checked", "min", "max", "step", "group", "rows", "color", "textColor", "size", "screen",
            "in", "numeric", "dir", "gap", "padding", "ok", "cancel", "onClick", "onChange", "onSubmit", "onClose",
        ];
        let o = self.options(line, &what, args.first(), &keys)?;
        let mut fields: Vec<String> = vec![format!("kind: {}", kind)];
        for (key, field) in [("x", "x"), ("y", "y"), ("w", "w"), ("h", "h"), ("value", "value"), ("min", "min"), ("max", "max"), ("step", "step"), ("group", "group"), ("rows", "rows"), ("color", "color"), ("textColor", "fg"), ("size", "size"), ("screen", "screen"), ("gap", "gap"), ("padding", "pad")] {
            if o.contains_key(key) {
                let v = self.int_option(cx, &what, &o, key, 0)?;
                fields.push(format!("{}: {}", field, v));
            }
        }
        if let Some(e) = o.get("checked") {
            let b = self.arg_of(cx, &what, e, Ty::Bool)?;
            fields.push(format!("value: ({}) as i32", b));
        }
        if let Some(e) = o.get("text") {
            let (c, t) = self.expr(cx, e)?;
            if t != Ty::Str {
                return Err(self.err(line, format!("option 'text' of {} is a str", what)));
            }
            fields.push(format!("text: {}", c));
        }
        for (key, field) in [("items", "items"), ("ok", "ok"), ("cancel", "cancel")] {
            match o.get(key) {
                Some(Expr::Str(s)) => fields.push(format!("{}: {}", field, byte_lit(s.as_str()).replacen("b\"", "b\"", 1))),
                Some(_) => return Err(self.err(line, format!("option '{}' of {} is a string literal (items: \"Red|Green|Blue\")", key, what))),
                None => {}
            }
        }
        if let Some(e) = o.get("in") {
            let p = self.arg_of(cx, &what, e, Ty::Widget)?;
            fields.push(format!("parent: ({}).0", p));
        }
        if let Some(b) = o.get("numeric") {
            match b {
                Expr::Bool(v) => fields.push(format!("numeric: {}", v)),
                _ => return Err(self.err(line, "numeric is true or false (a literal)")),
            }
        }
        match o.get("dir") {
            Some(Expr::Str(d)) if d.as_str() == "column" => fields.push("column: true".into()),
            Some(Expr::Str(d)) if d.as_str() == "row" => {}
            Some(_) => return Err(self.err(line, "dir is \"row\" or \"column\"")),
            None => {}
        }
        let mut code = format!("rt::ui_new(rt::WOpts {{ {}, ..rt::WOpts::DEF }})", fields.join(", "));
        let mut regs = vec![];
        for (key, take, def, method) in [
            ("onClick", "ui_take_click", Ty::Widget, "on_click"),
            ("onChange", "ui_take_change", if matches!(kind, 2 | 3 | 4) { Ty::Bool } else if matches!(kind, 9) { Ty::Str } else { Ty::Int }, "on_change"),
            ("onSubmit", "ui_take_submit", Ty::Str, "on_submit"),
            ("onClose", "ui_take_change", Ty::Bool, "on_change"),
        ] {
            if let Some(h) = o.get(key) {
                let slot = self.handler_ui(cx, h, take, def)?;
                regs.push(format!("__w.{}({});", method, slot));
            }
        }
        if !regs.is_empty() {
            code = format!("{{ let __w = {}; {} __w }}", code, regs.join(" "));
        }
        Ok((code, Ty::Widget))
    }

    fn widget_method(&mut self, cx: &mut Cx, obj: String, m: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("widget.{}", m);
        self.note_block(cx, &what);
        let none = |c: &Self, ret: Ty, f: &str| -> Result<(String, Ty), String> {
            c.args_n(line, &what, args, 0)?;
            Ok((format!("{}.{}()", obj, f), ret))
        };
        match m {
            "onClick" | "onChange" | "onSubmit" | "onClose" => {
                self.args_n(line, &what, args, 1)?;
                let (take, def, method) = match m {
                    "onClick" => ("ui_take_click", Ty::Widget, "on_click"),
                    "onChange" => ("ui_take_change", Ty::Int, "on_change"),
                    "onSubmit" => ("ui_take_submit", Ty::Str, "on_submit"),
                    _ => ("ui_take_change", Ty::Bool, "on_change"),
                };
                let slot = self.handler_ui(cx, &args[0], take, def)?;
                Ok((format!("{}.{}({})", obj, method, slot), Ty::Unit))
            }
            "value" => none(self, Ty::Int, "value"),
            "checked" => none(self, Ty::Bool, "checked"),
            "text" => none(self, Ty::Str, "text"),
            "visible" => none(self, Ty::Bool, "visible"),
            "enabled" => none(self, Ty::Bool, "enabled"),
            "show" | "hide" | "open" => none(self, Ty::Unit, m),
            "enable" | "disable" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.enable({})", obj, m == "enable"), Ty::Unit))
            }
            "setValue" | "setColor" => {
                self.args_n(line, &what, args, 1)?;
                let v = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                Ok((format!("{}.{}({})", obj, if m == "setValue" { "set_value" } else { "set_color" }, v), Ty::Unit))
            }
            "setChecked" => {
                self.args_n(line, &what, args, 1)?;
                let v = self.arg_of(cx, &what, &args[0], Ty::Bool)?;
                Ok((format!("{}.set_checked({})", obj, v), Ty::Unit))
            }
            "setText" => {
                if args.is_empty() {
                    return Err(self.err(line, "widget.setText(text …)"));
                }
                // like print: any printable values, joined without separators
                let mut parts = vec![];
                for a in args {
                    match a {
                        Expr::Str(_) | Expr::Template(_) => self.print_value(cx, a, &mut parts)?,
                        e => {
                            let (c, t) = self.expr(cx, e)?;
                            parts.push(match t {
                                Ty::Int => format!("rt::print_int({})", c),
                                Ty::Bool => format!("rt::print_bool({})", c),
                                Ty::Dur => format!("rt::print_dur({})", c),
                                Ty::Str => format!("rt::print_str(&{})", c),
                                Ty::Bytes => format!("rt::print_bytes({})", c),
                                t => return Err(self.err(line, format!("cannot show {}", t.name()))),
                            });
                        }
                    }
                }
                Ok((format!("{}.set_text({{ let __s = rt::str_begin({}); {}; rt::str_end(__s) }})", obj, l16(line), parts.join("; ")), Ty::Unit))
            }
            other => Err(self.err(
                line,
                format!("widget has no method '{}' (onClick, onChange, onSubmit, onClose, value, setValue, checked, setChecked, text, setText, show, hide, visible, enable, disable, enabled, setColor, open)", other),
            )),
        }
    }

    /// `rt::I2c::new(...)` from `{ sda, scl, freq }` options (the board's defaults otherwise).
    fn i2c_new(&mut self, cx: &mut Cx, opts: &HashMap<String, &Expr>) -> Result<String, String> {
        let line = cx.line;
        let (dsda, dscl) = periph::default_i2c(self.board);
        let sda = self.pin_option(cx, opts, "sda", dsda)?;
        let scl = self.pin_option(cx, opts, "scl", dscl)?;
        let m = periph::i2c(self.chip, sda, scl).map_err(|e| self.err(line, e))?;
        let freq = self.int_option(cx, "mcu.i2c", opts, "freq", 100_000)?;
        Ok(format!(
            "rt::I2c::new({}, ({}, {}), {}, ({}, {}), {}, {}, {})",
            m.unit, m.sda.0, m.sda.1, m.sda_af, m.scl.0, m.scl.1, m.scl_af, freq, l16(line)
        ))
    }

    /// `rt::Spi::new(...)` from `{ sck, mosi, miso, freq, mode }` options, with a required `cs`.
    fn spi_device_new(&mut self, cx: &mut Cx, what: &str, opts: &HashMap<String, &Expr>, default_freq: i64, mode: i64) -> Result<String, String> {
        let line = cx.line;
        let (dsck, dmosi, dmiso) = periph::default_spi(self.board);
        let sck = self.pin_option(cx, opts, "sck", dsck)?;
        let mosi = self.pin_option(cx, opts, "mosi", dmosi)?;
        let miso = self.pin_option(cx, opts, "miso", dmiso)?;
        let m = periph::spi(self.chip, sck, mosi, miso).map_err(|e| self.err(line, e))?;
        let freq = self.int_option(cx, what, opts, "freq", default_freq)?;
        let cs = match opts.get("cs") {
            Some(e) => self.fixed_pin(cx, "option 'cs'", e)?,
            None => return Err(self.err(line, format!("{} needs the module's chip select: {{ cs: \"{}\" }}", what, self.chip.family.pin_example().split(',').next().unwrap_or("\"GPIO5\"").trim()))),
        };
        if [sck, mosi, miso].contains(&cs) {
            return Err(self.err(line, "cs is a pin of its own, not SCK / MOSI / MISO"));
        }
        Ok(format!(
            "rt::Spi::new({}, {}, ({}, {}), ({}, {}), ({}, {}), {}, {}, {}).with_cs(rt::Pin::at({}, {}))",
            m.unit, m.af, sck.0, sck.1, mosi.0, mosi.1, miso.0, miso.1, freq, mode, l16(line), cs.0, cs.1
        ))
    }

    /// `mcu.rfid.mfrc522({ cs, reset, sck, mosi, miso, freq })` / `mcu.rfid.pn532({ sda, scl, address })`.
    fn rfid_call(&mut self, cx: &mut Cx, f: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        if args.len() > 1 {
            return Err(self.err(line, "mcu.rfid.mfrc522({ cs, reset, sck, mosi, miso, freq }) or mcu.rfid.pn532({ sda, scl, address })"));
        }
        self.features.rfid = true;
        self.note_block(cx, "mcu.rfid");
        match f {
            "mfrc522" => {
                let opts = self.options(line, "mcu.rfid.mfrc522", args.first(), &["cs", "reset", "sck", "mosi", "miso", "freq"])?;
                let spi = self.spi_device_new(cx, "mcu.rfid.mfrc522", &opts, 4_000_000, 0)?;
                let reset = match opts.get("reset") {
                    Some(e) => {
                        let p = self.fixed_pin(cx, "option 'reset'", e)?;
                        format!("rt::Pin::at({}, {})", p.0, p.1)
                    }
                    None => "rt::Pin::NONE".to_string(),
                };
                Ok((format!("rt::Rfid::mfrc522({}, {})", spi, reset), Ty::Rfid))
            }
            "pn532" => {
                let opts = self.options(line, "mcu.rfid.pn532", args.first(), &["sda", "scl", "address"])?;
                let i2c = self.i2c_new(cx, &opts)?;
                let addr = self.lit_int(line, &opts, "address", 0x24)?;
                Ok((format!("rt::Rfid::pn532({}, {})", i2c, addr), Ty::Rfid))
            }
            other => Err(self.err(line, format!("mcu.rfid has no '{}' (mfrc522, pn532)", other))),
        }
    }

    fn rfid_method(&mut self, cx: &mut Cx, obj: String, m: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("rfid.{}", m);
        self.note_block(cx, &what);
        let key = |s: &mut Self, cx: &mut Cx, e: Option<&Expr>| -> Result<String, String> {
            match e {
                Some(e) => s.arg_of(cx, &what, e, Ty::Bytes),
                None => Ok("rt::Bytes::EMPTY".to_string()),
            }
        };
        match m {
            "version" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.version()", obj), Ty::Int))
            }
            "scan" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.scan()", obj), Ty::Bytes))
            }
            "present" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.present()", obj), Ty::Bool))
            }
            "halt" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.halt()", obj), Ty::Unit))
            }
            "readBlock" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, "rfid.readBlock(block, key): 16 bytes of a MIFARE Classic block (key A, FF×6 by default)"));
                }
                let b = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                let k = key(self, cx, args.get(1))?;
                Ok((format!("{}.read_block({}, {})", obj, b, k), Ty::Bytes))
            }
            "writeBlock" => {
                if args.len() < 2 || args.len() > 3 {
                    return Err(self.err(line, "rfid.writeBlock(block, bytes16, key)"));
                }
                let b = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                let d = self.arg_of(cx, &what, &args[1], Ty::Bytes)?;
                let k = key(self, cx, args.get(2))?;
                Ok((format!("{}.write_block({}, {}, {})", obj, b, d, k), Ty::Bool))
            }
            other => Err(self.err(line, format!("rfid has no method '{}' (version, scan, present, readBlock, writeBlock, halt)", other))),
        }
    }

    /// `mcu.ble.advertise({ name, data, interval, connectable })`, `stop()`, `scan(duration)`, `device…(i)`, `address()`.
    fn ble_call(&mut self, cx: &mut Cx, f: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("mcu.ble.{}", f);
        if !self.chip.family.is_esp() {
            return Err(self.err(line, format!("{}: Bluetooth needs an ESP32-C3 or ESP32 board", what)));
        }
        self.features.ble = true;
        self.note_block(cx, &what);
        match f {
            "advertise" => {
                if args.len() > 1 {
                    return Err(self.err(line, "mcu.ble.advertise({ name, data, interval, connectable })"));
                }
                let o = self.options(line, &what, args.first(), &["name", "data", "interval", "connectable"])?;
                let name = match o.get("name") {
                    Some(e) => self.arg_of(cx, &what, e, Ty::Str)?,
                    None => "rt::Str::EMPTY".to_string(),
                };
                let data = match o.get("data") {
                    Some(e) => self.arg_of(cx, &what, e, Ty::Bytes)?,
                    None => "rt::Bytes::EMPTY".to_string(),
                };
                let interval = match o.get("interval") {
                    Some(e) => {
                        let (c, t) = self.expr(cx, e)?;
                        match t {
                            Ty::Int | Ty::Dur => c,
                            t => return Err(self.err(line, format!("interval: a duration or ms, not {}", t.name()))),
                        }
                    }
                    None => "100".to_string(),
                };
                let connectable = self.lit_bool(line, &o, "connectable", false)?;
                Ok((format!("rt::ble_advertise(&{}, {}, {}, {})", name, data, interval, connectable), Ty::Bool))
            }
            "stop" => {
                self.args_n(line, &what, args, 0)?;
                Ok(("rt::ble_stop()".into(), Ty::Unit))
            }
            "scan" => {
                self.args_n(line, &what, args, 1)?;
                let (c, t) = self.expr(cx, &args[0])?;
                let ms = match t {
                    Ty::Int | Ty::Dur => c,
                    t => return Err(self.err(line, format!("mcu.ble.scan(duration): a duration or ms, not {}", t.name()))),
                };
                Ok((format!("rt::ble_scan({})", ms), Ty::Int))
            }
            "address" => {
                self.args_n(line, &what, args, 0)?;
                Ok(("rt::ble_address()".into(), Ty::Str))
            }
            "deviceName" | "deviceAddress" | "deviceRssi" | "deviceData" | "deviceSeen" => {
                self.args_n(line, &what, args, 1)?;
                let i = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                let (rf, ty) = match f {
                    "deviceName" => ("ble_device_name", Ty::Str),
                    "deviceAddress" => ("ble_device_address", Ty::Str),
                    "deviceRssi" => ("ble_device_rssi", Ty::Int),
                    "deviceData" => ("ble_device_data", Ty::Bytes),
                    _ => ("ble_device_seen", Ty::Int),
                };
                Ok((format!("rt::{}({})", rf, i), ty))
            }
            other => Err(self.err(line, format!("mcu.ble has no '{}' (advertise, stop, scan, deviceName, deviceAddress, deviceRssi, deviceData, deviceSeen, address)", other))),
        }
    }

    /// `mcu.lora({ cs, reset, dio0, freq, sf, bw, cr, power, syncWord, paBoost, sck, mosi, miso })`.
    fn lora_new(&mut self, cx: &mut Cx, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        if args.len() != 1 {
            return Err(self.err(line, "mcu.lora({ cs, reset, dio0, freq, sf, bw, cr, power, syncWord, paBoost, sck, mosi, miso })"));
        }
        let opts = self.options(line, "mcu.lora", args.first(), &["cs", "reset", "dio0", "freq", "sf", "bw", "cr", "power", "syncWord", "paBoost", "sck", "mosi", "miso"])?;
        let spi = self.spi_device_new(cx, "mcu.lora", &opts, 8_000_000, 0)?;
        let pin = |s: &mut Self, cx: &mut Cx, key: &str| -> Result<String, String> {
            match opts.get(key) {
                Some(e) => {
                    let p = s.fixed_pin(cx, &format!("option '{}'", key), e)?;
                    Ok(format!("rt::Pin::at({}, {})", p.0, p.1))
                }
                None => Ok("rt::Pin::NONE".to_string()),
            }
        };
        let reset = pin(self, cx, "reset")?;
        let dio0 = pin(self, cx, "dio0")?;
        let freq = self.lit_int(line, &opts, "freq", 915_000_000)?;
        if !(137_000_000..=1_020_000_000).contains(&freq) {
            return Err(self.err(line, "freq: the carrier in Hz, 137 MHz .. 1020 MHz (433000000, 868000000, 915000000 are the usual bands)"));
        }
        let sf = self.lit_int(line, &opts, "sf", 7)?;
        if !(6..=12).contains(&sf) {
            return Err(self.err(line, "sf: the spreading factor, 6..12"));
        }
        let bw_hz = self.lit_int(line, &opts, "bw", 125_000)?;
        let bw = match bw_hz {
            7_800 => 0,
            10_400 => 1,
            15_600 => 2,
            20_800 => 3,
            31_250 => 4,
            41_700 => 5,
            62_500 => 6,
            125_000 => 7,
            250_000 => 8,
            500_000 => 9,
            _ => return Err(self.err(line, "bw: the bandwidth in Hz: 7800, 10400, 15600, 20800, 31250, 41700, 62500, 125000, 250000 or 500000")),
        };
        let cr = self.lit_int(line, &opts, "cr", 5)?;
        if !(5..=8).contains(&cr) {
            return Err(self.err(line, "cr: the coding rate's denominator, 5..8 (4/5 .. 4/8)"));
        }
        let pa_boost = self.lit_bool(line, &opts, "paBoost", true)?;
        let power = self.lit_int(line, &opts, "power", 17)?;
        if pa_boost && !(2..=20).contains(&power) || !pa_boost && !(0..=14).contains(&power) {
            return Err(self.err(line, "power: dBm, 2..20 through PA_BOOST (the RFM9x / Ra-02 antenna pin), 0..14 with paBoost: false (RFO)"));
        }
        let sync = self.lit_int(line, &opts, "syncWord", 0x12)?;
        if !(0..=255).contains(&sync) {
            return Err(self.err(line, "syncWord: 0..255 (0x12 private networks, 0x34 LoRaWAN)"));
        }
        self.features.lora = true;
        self.note_block(cx, "mcu.lora");
        Ok((
            format!("rt::Lora::new({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})", spi, reset, dio0, freq, sf, bw, cr - 4, power, sync, pa_boost, l16(line)),
            Ty::Lora,
        ))
    }

    fn lora_method(&mut self, cx: &mut Cx, obj: String, m: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("lora.{}", m);
        self.note_block(cx, &what);
        match m {
            "send" => {
                self.args_n(line, &what, args, 1)?;
                let (c, t) = self.expr(cx, &args[0])?;
                let b = match t {
                    Ty::Bytes => c,
                    Ty::Str => format!("rt::Bytes::of({}.as_bytes())", c),
                    t => return Err(self.err(line, format!("lora.send takes bytes or a str, not {}", t.name()))),
                };
                Ok((format!("{}.send({})", obj, b), Ty::Bool))
            }
            "receive" => {
                if args.len() > 1 {
                    return Err(self.err(line, "lora.receive(timeout): the packet, or no bytes after the wait (1 s by default)"));
                }
                let t = match args.first() {
                    Some(e) => {
                        let (c, ty) = self.expr(cx, e)?;
                        match ty {
                            Ty::Int | Ty::Dur => c,
                            t => return Err(self.err(line, format!("the timeout is a duration or ms, not {}", t.name()))),
                        }
                    }
                    None => "1000".to_string(),
                };
                Ok((format!("{}.receive({})", obj, t), Ty::Bytes))
            }
            "available" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.available()", obj), Ty::Bool))
            }
            "rssi" | "snr" | "version" | "rssiNow" => {
                self.args_n(line, &what, args, 0)?;
                let f = if m == "rssiNow" { "rssi_now" } else { m };
                Ok((format!("{}.{}()", obj, f), Ty::Int))
            }
            "sleep" | "standby" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.{}()", obj, m), Ty::Unit))
            }
            other => Err(self.err(line, format!("lora has no method '{}' (send, receive, available, rssi, snr, rssiNow, version, sleep, standby)", other))),
        }
    }

    /// `mcu.uart(unit, { tx, rx, baud, parity, stopBits, de, turnaround })`.
    fn uart_new(&mut self, cx: &mut Cx, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let usage = "mcu.uart(unit, { tx, rx, baud, parity, stopBits, de, turnaround })";
        if args.len() > 2 {
            return Err(self.err(line, usage));
        }
        let (unit, opts_e) = match args.first() {
            None => (None, None),
            Some(Expr::Int(n)) => (Some(*n), args.get(1)),
            Some(Expr::Map(_)) if args.len() == 1 => (None, args.first()),
            Some(_) => return Err(self.err(line, format!("{}: the unit is a number (a literal)", usage))),
        };
        let unit = match unit {
            Some(n) if !(0..=6).contains(&n) => return Err(self.err(line, format!("unit {}: {}", n, periph::uart_table(self.chip, self.board)))),
            Some(n) => Some(n as u8),
            None => None,
        };
        Ok((self.uart_build(cx, unit, opts_e)?, Ty::Uart))
    }

    /// The `rt::UartPort::new(...)` of a unit and `{ tx, rx, baud, parity, stopBits, de, turnaround }`.
    fn uart_build(&mut self, cx: &mut Cx, unit: Option<u8>, opts_e: Option<&Expr>) -> Result<String, String> {
        let line = cx.line;
        let opts = self.options(line, "mcu.uart", opts_e, &["tx", "rx", "baud", "parity", "stopBits", "de", "turnaround"])?;
        let tx = match opts.get("tx") {
            Some(e) => Some(self.fixed_pin(cx, "option 'tx'", e)?),
            None => None,
        };
        let rx = match opts.get("rx") {
            Some(e) => Some(self.fixed_pin(cx, "option 'rx'", e)?),
            None => None,
        };
        let m = periph::uart(self.chip, self.board, unit, tx, rx).map_err(|e| self.err(line, e))?;
        let baud = self.lit_int(line, &opts, "baud", 9600)?;
        let max = if self.chip.family == Family::Avr { 9600 } else { 2_000_000 };
        if baud < 300 || baud > max {
            return Err(self.err(line, format!("baud: 300..{} on the {}", max, self.chip.display_name())));
        }
        let parity = match opts.get("parity") {
            None => 0,
            Some(Expr::Str(s)) => match s.as_str() {
                "none" => 0,
                "even" => 1,
                "odd" => 2,
                _ => return Err(self.err(line, "parity: \"none\", \"even\" or \"odd\"")),
            },
            Some(_) => return Err(self.err(line, "parity: \"none\", \"even\" or \"odd\" (a literal)")),
        };
        if parity != 0 && self.chip.family == Family::Avr {
            return Err(self.err(line, "the software UART of the ATmega328P is 8N1 only"));
        }
        let stop = self.lit_int(line, &opts, "stopBits", 1)?;
        if stop != 1 && stop != 2 {
            return Err(self.err(line, "stopBits: 1 or 2"));
        }
        let de = match opts.get("de") {
            Some(e) => {
                let p = self.fixed_pin(cx, "option 'de'", e)?;
                format!("Some(rt::Pin::at({}, {}))", p.0, p.1)
            }
            None => "None".to_string(),
        };
        let turnaround = self.lit_int(line, &opts, "turnaround", 0)?;
        if !(0..=100_000).contains(&turnaround) {
            return Err(self.err(line, "turnaround: microseconds, 0..100000"));
        }
        if self.uarts >= 2 {
            return Err(self.err(line, "at most two UARTs beyond the console"));
        }
        let slot = self.uarts;
        self.uarts += 1;
        self.features.uart = true;
        self.note_block(cx, "mcu.uart");
        Ok(format!(
            "rt::UartPort::new({}, {}, ({}, {}), ({}, {}), {}, {}, {}, {}, {}, {})",
            slot, m.unit, m.tx.0, m.tx.1, m.rx.0, m.rx.1, baud, parity, stop, de, turnaround, l16(line)
        ))
    }

    /// `mcu.usb.keyboard()` / `mcu.usb.mouse()`.
    fn usb_call(&mut self, cx: &mut Cx, f: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let ok = match self.chip.family {
            Family::Rp2040 => self.board.console == Console::Usb,
            Family::F4 => true,
            _ => false,
        };
        if !ok {
            return Err(self.err(
                line,
                match self.chip.family {
                    Family::Rp2040 => "mcu.usb needs the Pico's USB device, which `--console uart` leaves unused: build with the USB console".to_string(),
                    Family::F1 => "the STM32F1 has no OTG controller in this runtime: mcu.usb works on the STM32F4 (Black Pill, PA11 / PA12) and the Pico".to_string(),
                    _ => format!("the {} has no USB device of its own (its USB port is a serial bridge): mcu.usb works on the Pico and the STM32F4 Black Pill", self.chip.display_name()),
                },
            ));
        }
        self.args_n(line, &format!("mcu.usb.{}", f), args, 0)?;
        self.features.usb = true;
        self.note_block(cx, "mcu.usb");
        match f {
            "keyboard" => {
                self.usb_keyboard = true;
                Ok((format!("{{ rt::usb_hid_start({}); rt::Keyboard }}", l16(line)), Ty::Keyboard))
            }
            "mouse" => {
                self.usb_mouse = true;
                Ok((format!("{{ rt::usb_hid_start({}); rt::Mouse }}", l16(line)), Ty::Mouse))
            }
            other => Err(self.err(line, format!("mcu.usb has no '{}' (keyboard, mouse)", other))),
        }
    }

    fn hid_method(&mut self, cx: &mut Cx, ty: Ty, obj: String, m: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("{}.{}", ty.name(), m);
        self.note_block(cx, &what);
        match (ty, m) {
            (_, "ready") => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.ready()", obj), Ty::Bool))
            }
            (Ty::Keyboard, "type") => {
                self.args_n(line, &what, args, 1)?;
                let s = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                Ok((format!("{}.type_str(&{})", obj, s), Ty::Bool))
            }
            (Ty::Keyboard, "press" | "tap") => {
                self.args_n(line, &what, args, 1)?;
                let s = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                Ok((format!("{}.{}(&{})", obj, m, s), Ty::Bool))
            }
            (_, "release") => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.release()", obj), Ty::Bool))
            }
            (Ty::Mouse, "move") => {
                self.args_n(line, &what, args, 2)?;
                let x = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                let y = self.arg_of(cx, &what, &args[1], Ty::Int)?;
                Ok((format!("{}.move_by({}, {})", obj, x, y), Ty::Bool))
            }
            (Ty::Mouse, "click" | "press") => {
                self.args_n(line, &what, args, 1)?;
                let b = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                Ok((format!("{}.{}({})", obj, m, b), Ty::Bool))
            }
            (Ty::Mouse, "scroll") => {
                self.args_n(line, &what, args, 1)?;
                let n = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                Ok((format!("{}.scroll({})", obj, n), Ty::Bool))
            }
            (Ty::Keyboard, other) => Err(self.err(line, format!("keyboard has no method '{}' (type, press, tap, release, ready)", other))),
            (_, other) => Err(self.err(line, format!("mouse has no method '{}' (move, click, press, release, scroll, ready)", other))),
        }
    }

    /// `mcu.zigbee.xbee(unit, { tx, rx, baud, … })`: an XBee in API mode on a second UART.
    fn zigbee_call(&mut self, cx: &mut Cx, f: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        if f != "xbee" {
            return Err(self.err(line, format!("mcu.zigbee has no '{}' (xbee)", f)));
        }
        if args.len() > 2 {
            return Err(self.err(line, "mcu.zigbee.xbee(unit, { tx, rx, baud })"));
        }
        let (unit, opts_e) = match args.first() {
            None => (None, None),
            Some(Expr::Int(n)) if (0..=6).contains(n) => (Some(*n as u8), args.get(1)),
            Some(Expr::Map(_)) if args.len() == 1 => (None, args.first()),
            Some(_) => return Err(self.err(line, "mcu.zigbee.xbee(unit, { tx, rx, baud }): the unit is a number (a literal)")),
        };
        let port = self.uart_build(cx, unit, opts_e)?;
        self.features.zigbee = true;
        self.note_block(cx, "mcu.zigbee");
        Ok((format!("rt::Zigbee::new({})", port), Ty::Zigbee))
    }

    fn zigbee_method(&mut self, cx: &mut Cx, obj: String, m: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("zigbee.{}", m);
        self.note_block(cx, &what);
        let data = |s: &mut Self, cx: &mut Cx, e: &Expr| -> Result<String, String> {
            let (c, t) = s.expr(cx, e)?;
            match t {
                Ty::Bytes => Ok(c),
                Ty::Str => Ok(format!("rt::Bytes::of({}.as_bytes())", c)),
                t => Err(s.err(line, format!("{} takes bytes or a str, not {}", what, t.name()))),
            }
        };
        match m {
            "send" => {
                self.args_n(line, &what, args, 2)?;
                let to = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                let d = data(self, cx, &args[1])?;
                Ok((format!("{}.send(&{}, {})", obj, to, d), Ty::Bool))
            }
            "broadcast" | "reply" => {
                self.args_n(line, &what, args, 1)?;
                let d = data(self, cx, &args[0])?;
                Ok((format!("{}.{}({})", obj, m, d), Ty::Bool))
            }
            "receive" => {
                if args.len() > 1 {
                    return Err(self.err(line, "zigbee.receive(timeout): a packet's data, or no bytes after the wait (1 s by default)"));
                }
                let t = match args.first() {
                    Some(e) => {
                        let (c, ty) = self.expr(cx, e)?;
                        match ty {
                            Ty::Int | Ty::Dur => c,
                            t => return Err(self.err(line, format!("the timeout is a duration or ms, not {}", t.name()))),
                        }
                    }
                    None => "1000".to_string(),
                };
                Ok((format!("{}.receive({})", obj, t), Ty::Bytes))
            }
            "at" => {
                self.args_n(line, &what, args, 1)?;
                let c = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                Ok((format!("{}.at(&{})", obj, c), Ty::Bytes))
            }
            "setAt" => {
                self.args_n(line, &what, args, 2)?;
                let c = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                let v = data(self, cx, &args[1])?;
                Ok((format!("{{ let _ = {}.at_set(&{}, {}); {}.at_ok() }}", obj, c, v, obj), Ty::Bool))
            }
            "atOk" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.at_ok()", obj), Ty::Bool))
            }
            "address" | "from" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.{}()", obj, m), Ty::Str))
            }
            "rssi" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.rssi()", obj), Ty::Int))
            }
            other => Err(self.err(line, format!("zigbee has no method '{}' (send, broadcast, reply, receive, from, rssi, at, setAt, atOk, address)", other))),
        }
    }

    fn uart_method(&mut self, cx: &mut Cx, obj: String, m: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("uart.{}", m);
        match m {
            "print" | "write" => {
                self.note_block(cx, &what);
                Ok((self.staged_with(cx, "rt::uart_stage_begin()", m == "print", args, format!("{}.send({})", obj, m == "print"))?, Ty::Unit))
            }
            "read" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.read()", obj), Ty::Int))
            }
            "available" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.available()", obj), Ty::Bool))
            }
            "readBytes" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.read_bytes()", obj), Ty::Bytes))
            }
            "readLine" => {
                if args.len() > 1 {
                    return Err(self.err(line, "uart.readLine(timeout): the wait in ms (1000 by default); \"\" when nothing came"));
                }
                let t = match args.first() {
                    Some(e) => {
                        let (c, ty) = self.expr(cx, e)?;
                        match ty {
                            Ty::Int | Ty::Dur => c,
                            t => return Err(self.err(line, format!("the timeout is a duration or ms, not {}", t.name()))),
                        }
                    }
                    None => "1000".to_string(),
                };
                self.note_block(cx, &what);
                Ok((format!("{}.read_line({})", obj, t), Ty::Str))
            }
            "flush" => {
                self.args_n(line, &what, args, 0)?;
                self.note_block(cx, &what);
                Ok((format!("{}.flush()", obj), Ty::Unit))
            }
            "baud" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.baud()", obj), Ty::Int))
            }
            "onReceive" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, "uart.onReceive takes a handler and optionally { immediate: true }"));
                }
                // the ESP FIFOs are polled and the AVR software UART samples in read(): no interrupt there
                let polled = self.chip.family.is_esp() || self.chip.family == Family::Avr;
                let slot = self.handler_opts(cx, &args[0], args.get(1), !polled)?;
                Ok((format!("{}.on_receive({})", obj, slot), Ty::Unit))
            }
            other => Err(self.err(line, format!("uart has no method '{}' (print, write, read, readLine, readBytes, available, flush, baud, onReceive)", other))),
        }
    }

    fn timer_method(&mut self, cx: &mut Cx, obj: String, m: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("timer.{}", m);
        match m {
            "cancel" | "restart" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.{}()", obj, m), Ty::Unit))
            }
            "running" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.running()", obj), Ty::Bool))
            }
            "count" | "period" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.{}()", obj, m), Ty::Int))
            }
            "setPeriod" => {
                self.args_n(line, &what, args, 1)?;
                let (c, t) = self.expr(cx, &args[0])?;
                let us = match t {
                    Ty::Dur => format!("rt::mul({}, 1000, {})", c, l16(line)),
                    Ty::Int => c,
                    t => return Err(self.err(line, format!("a duration or microseconds, not {}", t.name()))),
                };
                Ok((format!("{}.set_period({})", obj, us), Ty::Unit))
            }
            other => Err(self.err(line, format!("timer has no method '{}' (cancel, restart, running, count, period, setPeriod)", other))),
        }
    }

    /// `mcu.task(f, { … })` and `fg f()`.
    fn task_new(&mut self, cx: &mut Cx, callee: &Expr, o: &HashMap<String, &Expr>) -> Result<(String, Ty), String> {
        let line = cx.line;
        let fi = match callee {
            fe if self.fn_ref(cx, fe).is_some() => self.fn_ref(cx, fe).unwrap(),
            _ => return Err(self.err(line, "a task is a top-level fn without parameters: mcu.task(work) or fg work()")),
        };
        if !self.funcs[fi].params.is_empty() {
            return Err(self.err(line, "a task's function takes no parameters"));
        }
        let default_stack = if self.chip.family == Family::Avr { 192 } else { 2048 };
        let stack = self.lit_int(line, o, "stack", default_stack)?;
        let (min, max) = if self.chip.family == Family::Avr { (96, 512) } else { (512, 16384) };
        if stack < 64 || stack > max {
            return Err(self.err(line, format!("stack: {}..{} bytes on the {}", min, max, self.chip.display_name())));
        }
        // a stack sized for a smaller chip (the Uno's 160) is raised to this chip's minimum
        let stack = stack.max(min);
        let prio = self.lit_int(line, o, "priority", 1)?;
        if !(0..=3).contains(&prio) {
            return Err(self.err(line, "priority: 0 (lowest) .. 3 (highest); the main program is 1"));
        }
        let name = match o.get("name") {
            Some(Expr::Str(n)) => n.as_str().to_string(),
            Some(_) => return Err(self.err(line, "name is a string literal")),
            None => self.funcs[fi].name.clone(),
        };
        if self.chip.family == Family::Avr && self.task_stacks.len() >= 3 {
            return Err(self.err(line, "the ATmega328P has 2 KB of RAM: at most 3 tasks"));
        }
        if self.task_stacks.len() >= 8 {
            return Err(self.err(line, "at most 8 tasks"));
        }
        self.compile_fn(fi)?;
        if let Some(cur) = cx.func {
            self.funcs[cur].calls.push(fi);
        } else {
            self.main_calls.push(fi);
        }
        self.task_stacks.push(stack as u32);
        self.features.tasks = true;
        Ok((format!("rt::task_new(f_{}, {}, {}, rt::Str::lit(crate::pstr!({}), {}))", self.funcs[fi].rust, stack, prio, byte_lit(&name), l16(line)), Ty::Task))
    }

    fn task_method(&mut self, cx: &mut Cx, obj: String, m: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("task.{}", m);
        self.args_n(line, &what, args, 0)?;
        match m {
            "stop" => Ok((format!("{}.stop()", obj), Ty::Unit)),
            "running" | "ok" => Ok((format!("{}.{}()", obj, m), Ty::Bool)),
            "name" => Ok((format!("{}.name()", obj), Ty::Str)),
            "cpu" => Ok((format!("{}.cpu()", obj), Ty::Int)),
            "stackUsed" | "stackSize" | "switches" => {
                let f = match m {
                    "stackUsed" => "stack_used",
                    "stackSize" => "stack_size",
                    _ => "switches",
                };
                Ok((format!("{}.{}()", obj, f), Ty::Int))
            }
            other => Err(self.err(line, format!("task has no method '{}' (stop, running, ok, name, stackUsed, stackSize, switches, cpu)", other))),
        }
    }

    fn chan_method(&mut self, cx: &mut Cx, ty: Ty, obj: String, m: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("channel.{}", m);
        let (elem, wrap, unwrap) = match ty {
            Ty::ChanInt => (Ty::Int, "rt::Val::I", "rt::val_int"),
            Ty::ChanStr => (Ty::Str, "rt::Val::S", "rt::val_str"),
            _ => (Ty::Bytes, "rt::Val::B", "rt::val_bytes"),
        };
        match m {
            "send" | "trySend" => {
                self.args_n(line, &what, args, 1)?;
                let v = self.arg_of(cx, &what, &args[0], elem)?;
                if m == "send" {
                    self.note_block(cx, "channel.send");
                    Ok((format!("{}.send({}({}))", obj, wrap, v), Ty::Unit))
                } else {
                    Ok((format!("{}.try_send({}({}))", obj, wrap, v), Ty::Bool))
                }
            }
            "receive" => {
                self.args_n(line, &what, args, 0)?;
                self.note_block(cx, "channel.receive");
                Ok((format!("{}({}.receive())", unwrap, obj), elem))
            }
            "tryReceive" => {
                // the value or the type's zero; check available() first
                self.args_n(line, &what, args, 0)?;
                let zero = match elem {
                    Ty::Int => "rt::Val::I(0)",
                    Ty::Str => "rt::Val::S(rt::Str::EMPTY)",
                    _ => "rt::Val::B(rt::Bytes::EMPTY)",
                };
                Ok((format!("{}({}.try_receive().unwrap_or({}))", unwrap, obj, zero), elem))
            }
            "available" | "full" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.{}()", obj, m), Ty::Bool))
            }
            "count" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.count()", obj), Ty::Int))
            }
            other => Err(self.err(line, format!("channel has no method '{}' (send, trySend, receive, tryReceive, available, full, count)", other))),
        }
    }

    fn atomic_method(&mut self, cx: &mut Cx, obj: String, m: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("atomic.{}", m);
        match m {
            "get" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.get()", obj), Ty::Int))
            }
            "set" => {
                self.args_n(line, &what, args, 1)?;
                let v = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                Ok((format!("{}.set({})", obj, v), Ty::Unit))
            }
            "add" | "sub" => {
                self.args_n(line, &what, args, 1)?;
                let v = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                Ok((format!("{}.add({}{})", obj, if m == "sub" { "-" } else { "" }, v), Ty::Int))
            }
            "increment" | "decrement" => {
                self.args_n(line, &what, args, 0)?;
                Ok((format!("{}.add({})", obj, if m == "increment" { 1 } else { -1 }), Ty::Int))
            }
            other => Err(self.err(line, format!("atomic has no method '{}' (get, set, add, sub, increment, decrement)", other))),
        }
    }

    fn mutex_method(&mut self, cx: &mut Cx, obj: String, m: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("mutex.{}", m);
        self.args_n(line, &what, args, 0)?;
        match m {
            "lock" => {
                self.note_block(cx, "mutex.lock");
                Ok((format!("{}.lock()", obj), Ty::Unit))
            }
            "unlock" => Ok((format!("{}.unlock()", obj), Ty::Unit)),
            "tryLock" => Ok((format!("{}.try_lock()", obj), Ty::Bool)),
            "locked" => Ok((format!("{}.locked()", obj), Ty::Bool)),
            other => Err(self.err(line, format!("mutex has no method '{}' (lock, tryLock, unlock, locked)", other))),
        }
    }

    // ---- internal flash: mcu.fs (files) and mcu.storage (keys) ---------------------

    fn fs_call(&mut self, cx: &mut Cx, ns: &str, f: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("mcu.{}.{}", ns, f);
        self.features.fs = true;
        self.note_block(cx, &what);
        let none = |c: &Self, ret: Ty, call: &str| -> Result<(String, Ty), String> {
            c.args_n(line, &what, args, 0)?;
            Ok((format!("rt::{}()", call), ret))
        };
        let one = |c: &mut Self, cx: &mut Cx, ret: Ty, call: &str, t: Ty| -> Result<(String, Ty), String> {
            c.args_n(line, &what, args, 1)?;
            let a = c.arg_of(cx, &what, &args[0], t)?;
            Ok((format!("rt::{}({})", call, a), ret))
        };
        match (ns, f) {
            ("storage", "set") => {
                if args.len() < 2 {
                    return Err(self.err(line, "mcu.storage.set(key, value…)"));
                }
                let k = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                Ok((self.fs_staged(cx, &args[1..], format!("rt::storage_set({})", k))?, Ty::Bool))
            }
            ("storage", "get") => one(self, cx, Ty::Str, "storage_get", Ty::Str),
            ("storage", "getInt") => {
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, "mcu.storage.getInt(key, default?)"));
                }
                let k = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                let d = match args.get(1) {
                    Some(e) => self.arg_of(cx, &what, e, Ty::Int)?,
                    None => "0".into(),
                };
                Ok((format!("rt::storage_get_int({}, {})", k, d), Ty::Int))
            }
            ("storage", "has") => one(self, cx, Ty::Bool, "storage_has", Ty::Str),
            ("storage", "remove") => one(self, cx, Ty::Bool, "storage_remove", Ty::Str),
            ("storage", "keys") => none(self, Ty::Int, "storage_count"),
            ("storage", "key") => one(self, cx, Ty::Str, "storage_key", Ty::Int),
            ("storage", "clear") => none(self, Ty::Unit, "storage_clear"),
            ("storage", "error") | ("fs", "error") => none(self, Ty::Str, "fs_error"),
            ("fs", "exists") => one(self, cx, Ty::Bool, "fs_exists", Ty::Str),
            ("fs", "size") => one(self, cx, Ty::Int, "fs_size", Ty::Str),
            ("fs", "write" | "writeLine") => {
                if args.is_empty() {
                    return Err(self.err(line, format!("mcu.fs.{}(path, ...data)", f)));
                }
                let p = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                let mut rest: Vec<Expr> = args[1..].to_vec();
                if f == "writeLine" {
                    rest.push(Expr::Str("\n".into()));
                }
                Ok((self.fs_staged(cx, &rest, format!("rt::fs_write({})", p))?, Ty::Bool))
            }
            ("fs", "append" | "appendLine") => {
                let (a, o) = self.split_opts(line, &what, args, &["max"])?;
                if a.is_empty() {
                    return Err(self.err(line, format!("mcu.fs.{}(path, ...data, {{ max }})", f)));
                }
                let p = self.arg_of(cx, &what, &a[0], Ty::Str)?;
                let max = self.int_option(cx, &what, &o, "max", 0)?;
                let mut rest: Vec<Expr> = a[1..].to_vec();
                if f == "appendLine" {
                    rest.push(Expr::Str("\n".into()));
                }
                Ok((self.fs_staged(cx, &rest, format!("rt::fs_append({}, {})", p, max))?, Ty::Bool))
            }
            ("fs", "readText") => one(self, cx, Ty::Str, "fs_read_text", Ty::Str),
            ("fs", "read") => {
                if args.is_empty() || args.len() > 3 {
                    return Err(self.err(line, "mcu.fs.read(path, from?, n?)"));
                }
                let p = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                let from = match args.get(1) {
                    Some(e) => self.arg_of(cx, &what, e, Ty::Int)?,
                    None => "0".into(),
                };
                let n = match args.get(2) {
                    Some(e) => self.arg_of(cx, &what, e, Ty::Int)?,
                    None => "0".into(),
                };
                Ok((format!("rt::fs_read({}, {}, {})", p, from, n), Ty::Bytes))
            }
            ("fs", "lines") => one(self, cx, Ty::Int, "fs_lines", Ty::Str),
            ("fs", "line") => {
                self.args_n(line, &what, args, 2)?;
                let p = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                let i = self.arg_of(cx, &what, &args[1], Ty::Int)?;
                Ok((format!("rt::fs_line({}, {})", p, i), Ty::Str))
            }
            ("fs", "remove") => one(self, cx, Ty::Bool, "fs_remove", Ty::Str),
            ("fs", "rename") => {
                self.args_n(line, &what, args, 2)?;
                let a = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                let b = self.arg_of(cx, &what, &args[1], Ty::Str)?;
                Ok((format!("rt::fs_rename({}, {})", a, b), Ty::Bool))
            }
            ("fs", "list") => {
                if args.len() > 1 {
                    return Err(self.err(line, "mcu.fs.list(prefix?)"));
                }
                let p = match args.first() {
                    Some(e) => self.arg_of(cx, &what, e, Ty::Str)?,
                    None => "rt::Str::EMPTY".into(),
                };
                Ok((format!("rt::fs_list({})", p), Ty::Int))
            }
            ("fs", "entry") => one(self, cx, Ty::Str, "fs_entry", Ty::Int),
            ("fs", "entrySize") => one(self, cx, Ty::Int, "fs_entry_size", Ty::Int),
            ("fs", "format") => none(self, Ty::Bool, "fs_format"),
            ("fs", "free") => none(self, Ty::Int, "fs_free"),
            ("fs", "total") => none(self, Ty::Int, "fs_total"),
            ("fs", "copyTo") => {
                // mcu.fs.copyTo(card, from, to): a flash file to the SD card, in chunks
                self.args_n(line, &what, args, 3)?;
                let card = self.arg_of(cx, &what, &args[0], Ty::Sd)?;
                let a = self.arg_of(cx, &what, &args[1], Ty::Str)?;
                let b = self.arg_of(cx, &what, &args[2], Ty::Str)?;
                Ok((format!("rt::fs_copy_to_sd({}, {}, {})", card, a, b), Ty::Bool))
            }
            _ => Err(self.err(
                line,
                format!(
                    "'mcu.{}' has no function '{}' ({})",
                    ns,
                    f,
                    if ns == "fs" {
                        "exists, size, write, writeLine, append, appendLine, readText, read, lines, line, remove, rename, list, entry, entrySize, format, free, total, copyTo, error"
                    } else {
                        "set, get, getInt, has, remove, keys, key, clear, error"
                    }
                ),
            )),
        }
    }

    /// The data of a flash write, printed into the fs staging buffer.
    fn fs_staged(&mut self, cx: &mut Cx, args: &[Expr], call: String) -> Result<String, String> {
        let mut parts = vec![];
        for a in args {
            match a {
                Expr::Str(_) | Expr::Template(_) => self.print_value(cx, a, &mut parts)?,
                e => {
                    let (c, t) = self.expr(cx, e)?;
                    parts.push(match t {
                        Ty::Int => format!("rt::print_int({})", c),
                        Ty::Bool => format!("rt::print_bool({})", c),
                        Ty::Dur => format!("rt::print_dur({})", c),
                        Ty::Str => format!("rt::print_str(&{})", c),
                        Ty::Bytes => format!("rt::emit_raw(&{})", c),
                        t => return Err(self.err(cx.line, format!("cannot store {}", t.name()))),
                    });
                }
            }
        }
        Ok(format!("{{ let __s = rt::fs_stage_begin(); {}; rt::sink_end(__s); {} }}", parts.join("; "), call))
    }

    // ---- microSD card: mcu.sd ---------------------------------------------------

    /// `mcu.sd({ sck, mosi, miso, cs, freq })`: the board's SPI pins and, on a board
    /// with a slot, its chip select.
    fn sd_new(&mut self, cx: &mut Cx, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        if self.chip.family == Family::Avr {
            return Err(self.err(line, "mcu.sd() needs more RAM than the ATmega328P has (the FAT driver alone takes about 1.5 KB of its 2 KB)"));
        }
        if args.len() > 1 {
            return Err(self.err(line, "mcu.sd takes optional { sck, mosi, miso, cs, freq }"));
        }
        let opts = self.options(line, "mcu.sd", args.first(), &["sck", "mosi", "miso", "cs", "freq"])?;
        let (dsck, dmosi, dmiso) = periph::default_spi(self.board);
        let sck = self.pin_option(cx, &opts, "sck", dsck)?;
        let mosi = self.pin_option(cx, &opts, "mosi", dmosi)?;
        let miso = self.pin_option(cx, &opts, "miso", dmiso)?;
        let cs = match opts.get("cs") {
            Some(e) => self.fixed_pin(cx, "option 'cs'", e)?,
            None if !self.board.sd_cs.is_empty() => self.resolve_user_pin(line, self.board.sd_cs)?,
            None => {
                let example = match self.chip.family {
                    Family::Rp2040 => "GP5",
                    Family::F1 | Family::F4 => "PB6",
                    _ => "GPIO7",
                };
                return Err(self.err(line, format!("the {} has no microSD slot of its own: give the card's chip select, e.g. mcu.sd({{ cs: \"{}\" }})", self.board.name, example)));
            }
        };
        let m = periph::spi(self.chip, sck, mosi, miso).map_err(|e| self.err(line, e))?;
        let freq = self.int_option(cx, "mcu.sd", &opts, "freq", 20_000_000)?;
        self.features.sd = true;
        self.note_block(cx, "mcu.sd");
        Ok((
            format!("rt::Sd::new({}, {}, ({}, {}), ({}, {}), ({}, {}), ({}, {}), {})", m.unit, m.af, sck.0, sck.1, mosi.0, mosi.1, miso.0, miso.1, cs.0, cs.1, freq),
            Ty::Sd,
        ))
    }

    /// The data of a write, printed into the staging buffer like `print`.
    fn sd_staged(&mut self, cx: &mut Cx, args: &[Expr], call: String) -> Result<String, String> {
        let mut parts = vec![];
        for a in args {
            match a {
                Expr::Str(_) | Expr::Template(_) => self.print_value(cx, a, &mut parts)?,
                e => {
                    let (c, t) = self.expr(cx, e)?;
                    parts.push(match t {
                        Ty::Int => format!("rt::print_int({})", c),
                        Ty::Bool => format!("rt::print_bool({})", c),
                        Ty::Dur => format!("rt::print_dur({})", c),
                        Ty::Str => format!("rt::print_str(&{})", c),
                        Ty::Bytes => format!("rt::emit_raw(&{})", c),
                        t => return Err(self.err(cx.line, format!("cannot write {}", t.name()))),
                    });
                }
            }
        }
        Ok(format!("{{ let __s = rt::sd_stage_begin(); {}; rt::sink_end(__s); {} }}", parts.join("; "), call))
    }

    fn sd_method(&mut self, cx: &mut Cx, obj: String, m: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("sd.{}", m);
        self.note_block(cx, &what);
        let none = |c: &Self, ret: Ty, f: &str| -> Result<(String, Ty), String> {
            c.args_n(line, &what, args, 0)?;
            Ok((format!("{}.{}()", obj, f), ret))
        };
        let one_str = |c: &mut Self, cx: &mut Cx, ret: Ty, f: &str| -> Result<(String, Ty), String> {
            c.args_n(line, &what, args, 1)?;
            let p = c.arg_of(cx, &what, &args[0], Ty::Str)?;
            Ok((format!("{}.{}({})", obj, f, p), ret))
        };
        match m {
            "mount" => none(self, Ty::Bool, "mount"),
            "unmount" => none(self, Ty::Unit, "unmount"),
            "mounted" => none(self, Ty::Bool, "mounted"),
            "size" | "free" => none(self, Ty::Int, m),
            "label" => none(self, Ty::Str, "label"),
            "type" => none(self, Ty::Str, "kind"),
            "error" => {
                self.args_n(line, &what, args, 0)?;
                Ok(("rt::sd_error()".into(), Ty::Str))
            }
            "list" => one_str(self, cx, Ty::Int, "list"),
            "entry" | "entrySize" | "entryIsDir" => {
                self.args_n(line, &what, args, 1)?;
                let i = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                let (f, t) = match m {
                    "entry" => ("entry", Ty::Str),
                    "entrySize" => ("entry_size", Ty::Int),
                    _ => ("entry_is_dir", Ty::Bool),
                };
                Ok((format!("{}.{}({})", obj, f, i), t))
            }
            "exists" => one_str(self, cx, Ty::Bool, "exists"),
            "isDir" => one_str(self, cx, Ty::Bool, "is_dir"),
            "fileSize" => one_str(self, cx, Ty::Int, "file_size"),
            "mkdir" => one_str(self, cx, Ty::Bool, "mkdir"),
            "remove" | "rmdir" => one_str(self, cx, Ty::Bool, "remove"),
            "readText" => one_str(self, cx, Ty::Str, "read_text"),
            "rename" => {
                self.args_n(line, &what, args, 2)?;
                let a = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                let b = self.arg_of(cx, &what, &args[1], Ty::Str)?;
                Ok((format!("{}.rename({}, {})", obj, a, b), Ty::Bool))
            }
            "open" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, "sd.open(path, \"r\" | \"w\" | \"a\")"));
                }
                let p = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                let mode = match args.get(1) {
                    Some(e) => self.arg_of(cx, &what, e, Ty::Str)?,
                    None => "rt::Str::lit(crate::pstr!(b\"r\"), 0)".into(),
                };
                Ok((format!("{}.open({}, {})", obj, p, mode), Ty::File))
            }
            "write" | "append" | "writeLine" | "appendLine" => {
                if args.is_empty() {
                    return Err(self.err(line, format!("sd.{}(path, ...data)", m)));
                }
                let p = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                let append = m.starts_with("append");
                let mut rest: Vec<Expr> = args[1..].to_vec();
                if m.ends_with("Line") {
                    rest.push(Expr::Str("\r\n".into()));
                }
                Ok((self.sd_staged(cx, &rest, format!("{}.write_all({}, {})", obj, p, append))?, Ty::Bool))
            }
            other => Err(self.err(
                line,
                format!("sd has no method '{}' (mount, unmount, mounted, size, free, label, type, error, list, entry, entrySize, entryIsDir, exists, isDir, fileSize, mkdir, remove, rename, readText, write, append, writeLine, appendLine, open)", other),
            )),
        }
    }

    fn file_method(&mut self, cx: &mut Cx, obj: String, m: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("file.{}", m);
        self.note_block(cx, &what);
        let none = |c: &Self, ret: Ty, f: &str| -> Result<(String, Ty), String> {
            c.args_n(line, &what, args, 0)?;
            Ok((format!("{}.{}()", obj, f), ret))
        };
        match m {
            "read" => {
                if args.len() > 1 {
                    return Err(self.err(line, "file.read(n?)"));
                }
                let n = match args.first() {
                    Some(e) => self.arg_of(cx, &what, e, Ty::Int)?,
                    None => "0".into(),
                };
                Ok((format!("{}.read({})", obj, n), Ty::Bytes))
            }
            "readLine" => none(self, Ty::Str, "read_line"),
            "write" | "writeLine" => Ok((self.sd_staged(cx, args, format!("{}.write({})", obj, m == "writeLine"))?, Ty::Bool)),
            "eof" => none(self, Ty::Bool, "eof"),
            "open" => none(self, Ty::Bool, "open"),
            "size" | "position" => none(self, Ty::Int, m),
            "seek" => {
                self.args_n(line, &what, args, 1)?;
                let p = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                Ok((format!("{}.seek({})", obj, p), Ty::Bool))
            }
            "close" => none(self, Ty::Unit, "close"),
            other => Err(self.err(line, format!("file has no method '{}' (read, readLine, write, writeLine, eof, size, position, seek, close, open)", other))),
        }
    }

    // ---- networking (ESP chips) ------------------------------------------------

    /// The printed arguments of a network call, staged for the runtime:
    /// literals, templates and values as `print` shows them, no separators.
    fn staged(&mut self, cx: &mut Cx, args: &[Expr], call: String) -> Result<String, String> {
        self.staged_with(cx, "rt::stage_begin()", false, args, call)
    }

    /// Prints `args` into a staging buffer (`begin` picks it; `spaced` puts a space
    /// between them as `print` does) and then runs `call`.
    fn staged_with(&mut self, cx: &mut Cx, begin: &str, spaced: bool, args: &[Expr], call: String) -> Result<String, String> {
        let mut parts = vec![];
        for (i, a) in args.iter().enumerate() {
            if spaced && i > 0 {
                parts.push("rt::emit(b' ')".into());
            }
            match a {
                Expr::Str(_) | Expr::Template(_) => self.print_value(cx, a, &mut parts)?,
                e => {
                    let (c, t) = self.expr(cx, e)?;
                    if t == Ty::Bytes {
                        // binary data goes out as it is, not as "[1, 2]"
                        parts.push(format!("rt::emit_raw(&{})", c));
                    } else {
                        parts.push(match t {
                            Ty::Int => format!("rt::print_int({})", c),
                            Ty::Bool => format!("rt::print_bool({})", c),
                            Ty::Dur => format!("rt::print_dur({})", c),
                            Ty::Str => format!("rt::print_str(&{})", c),
                            t => return Err(self.err(cx.line, format!("cannot send {}", t.name()))),
                        });
                    }
                }
            }
        }
        Ok(format!("{{ let __s = {}; {}; rt::sink_end(__s); {} }}", begin, parts.join("; "), call))
    }

    /// Splits a trailing `{ … }` options map off the arguments.
    fn split_opts<'e>(&self, line: u32, what: &str, args: &'e [Expr], allowed: &[&str]) -> Result<(&'e [Expr], HashMap<String, &'e Expr>), String> {
        match args.last() {
            Some(m @ Expr::Map(_)) => Ok((&args[..args.len() - 1], self.options(line, what, Some(m), allowed)?)),
            _ => Ok((args, HashMap::new())),
        }
    }

    fn dur_option(&mut self, cx: &mut Cx, what: &str, opts: &HashMap<String, &Expr>, key: &str, default_ms: i64) -> Result<String, String> {
        match opts.get(key) {
            Some(e) => {
                let (c, t) = self.expr(cx, e)?;
                if t != Ty::Dur && t != Ty::Int {
                    return Err(self.err(cx.line, format!("option '{}' of {} is a duration (e.g. 10s)", key, what)));
                }
                Ok(c)
            }
            None => Ok(default_ms.to_string()),
        }
    }

    fn str_option(&mut self, cx: &mut Cx, what: &str, opts: &HashMap<String, &Expr>, key: &str) -> Result<String, String> {
        match opts.get(key) {
            Some(e) => self.arg_of(cx, &format!("option '{}' of {}", key, what), e, Ty::Str),
            None => Ok("rt::Str::EMPTY".into()),
        }
    }

    /// `mcu.wifi.*`, `mcu.net.*`, `mcu.http.*`, `mcu.websocket.*`, `mcu.mqtt.*`, `mcu.espnow.*`.
    fn net_call(&mut self, cx: &mut Cx, ns: &str, f: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("mcu.{}.{}", ns, f);
        if !self.chip.family.is_esp() {
            return Err(self.err(line, format!("{}: networking needs a board with Wi-Fi (ESP32-C3, ESP32)", what)));
        }
        self.features.net = true;
        self.note_block(cx, &what);
        let s = |c: &mut Self, cx: &mut Cx, e: &Expr| c.arg_of(cx, &what, e, Ty::Str);
        let i = |c: &mut Self, cx: &mut Cx, e: &Expr| c.arg_of(cx, &what, e, Ty::Int);
        match (ns, f) {
            ("wifi", "connect") => {
                let (a, o) = self.split_opts(line, &what, args, &["timeout"])?;
                if a.len() != 2 && a.len() != 1 {
                    return Err(self.err(line, "mcu.wifi.connect(ssid, password, { timeout: 15s })"));
                }
                let ssid = s(self, cx, &a[0])?;
                let pass = match a.get(1) {
                    Some(e) => s(self, cx, e)?,
                    None => "rt::Str::EMPTY".into(),
                };
                let t = self.dur_option(cx, &what, &o, "timeout", 15_000)?;
                Ok((format!("rt::wifi_connect({}, {}, {})", ssid, pass, t), Ty::Bool))
            }
            ("wifi", "accessPoint") => {
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, "mcu.wifi.accessPoint(ssid, password) (8+ characters, or none for an open network)"));
                }
                let ssid = s(self, cx, &args[0])?;
                let pass = match args.get(1) {
                    Some(e) => s(self, cx, e)?,
                    None => "rt::Str::EMPTY".into(),
                };
                Ok((format!("rt::wifi_ap({}, {})", ssid, pass), Ty::Bool))
            }
            ("wifi", "connected" | "ip" | "mac" | "apMac" | "rssi" | "disconnect" | "scan" | "error") => {
                self.args_n(line, &what, args, 0)?;
                let ty = match f {
                    "connected" => Ty::Bool,
                    "ip" | "mac" | "apMac" | "error" => Ty::Str,
                    "disconnect" => Ty::Unit,
                    _ => Ty::Int,
                };
                Ok((format!("rt::wifi_{}()", if f == "apMac" { "ap_mac" } else { f }), ty))
            }
            ("wifi", "scanSsid" | "scanRssi") => {
                self.args_n(line, &what, args, 1)?;
                let k = i(self, cx, &args[0])?;
                let (fname, ty) = if f == "scanSsid" { ("wifi_scan_ssid", Ty::Str) } else { ("wifi_scan_rssi", Ty::Int) };
                Ok((format!("rt::{}({})", fname, k), ty))
            }
            ("net", "tcpConnect") => {
                let (a, o) = self.split_opts(line, &what, args, &["timeout"])?;
                self.args_n(line, &what, a, 2)?;
                let h = s(self, cx, &a[0])?;
                let p = i(self, cx, &a[1])?;
                let t = self.dur_option(cx, &what, &o, "timeout", 10_000)?;
                Ok((format!("rt::Tcp::connect({}, {}, {})", h, p, t), Ty::Tcp))
            }
            ("net", "tcpListen") => {
                self.args_n(line, &what, args, 2)?;
                let p = i(self, cx, &args[0])?;
                let slot = self.handler_param(cx, &args[1], Ty::Tcp, "net_take", "")?;
                Ok((format!("rt::tcp_listen({}, {})", p, slot), Ty::Unit))
            }
            ("net", "udpBind") => {
                if args.len() > 1 {
                    return Err(self.err(line, "mcu.net.udpBind(port) (0 or nothing: any port)"));
                }
                let p = match args.first() {
                    Some(e) => i(self, cx, e)?,
                    None => "0".into(),
                };
                Ok((format!("rt::Udp::bind({})", p), Ty::Udp))
            }
            ("net", "resolve") => {
                self.args_n(line, &what, args, 1)?;
                let h = s(self, cx, &args[0])?;
                Ok((format!("rt::resolve({})", h), Ty::Str))
            }
            ("http", "serve") => {
                self.args_n(line, &what, args, 2)?;
                let p = i(self, cx, &args[0])?;
                let slot = self.handler_param(cx, &args[1], Ty::Req, "net_take", "rt::http_done(rt::Req({h}));")?;
                Ok((format!("rt::http_serve({}, {})", p, slot), Ty::Unit))
            }
            ("http", "get") => {
                let (a, o) = self.split_opts(line, &what, args, &["timeout"])?;
                self.args_n(line, &what, a, 1)?;
                let u = s(self, cx, &a[0])?;
                let t = self.dur_option(cx, &what, &o, "timeout", 10_000)?;
                Ok((format!("{{ rt::sink_end(rt::stage_begin()); rt::http_request({}, false, rt::Str::EMPTY, {}) }}", u, t), Ty::Resp))
            }
            ("http", "post") => {
                let (a, o) = self.split_opts(line, &what, args, &["timeout", "type"])?;
                if a.is_empty() {
                    return Err(self.err(line, "mcu.http.post(url, ...body, { type, timeout })"));
                }
                let u = s(self, cx, &a[0])?;
                let t = self.dur_option(cx, &what, &o, "timeout", 10_000)?;
                let ct = self.str_option(cx, &what, &o, "type")?;
                let call = format!("rt::http_request({}, true, {}, {})", u, ct, t);
                Ok((self.staged(cx, &a[1..], call)?, Ty::Resp))
            }
            ("websocket", "listen") => {
                self.args_n(line, &what, args, 2)?;
                let p = i(self, cx, &args[0])?;
                let slot = self.handler_param(cx, &args[1], Ty::Ws, "net_take", "")?;
                Ok((format!("rt::WsServer::listen({}, {})", p, slot), Ty::WsServer))
            }
            ("websocket", "connect") => {
                let (a, o) = self.split_opts(line, &what, args, &["timeout"])?;
                self.args_n(line, &what, a, 1)?;
                let u = s(self, cx, &a[0])?;
                let t = self.dur_option(cx, &what, &o, "timeout", 10_000)?;
                Ok((format!("rt::Ws::connect({}, {})", u, t), Ty::Ws))
            }
            ("mqtt", "connect") => {
                let (a, o) = self.split_opts(line, &what, args, &["clientId", "username", "password", "keepAlive", "timeout"])?;
                self.args_n(line, &what, a, 1)?;
                let u = s(self, cx, &a[0])?;
                let id = self.str_option(cx, &what, &o, "clientId")?;
                let user = self.str_option(cx, &what, &o, "username")?;
                let pass = self.str_option(cx, &what, &o, "password")?;
                let keep = match o.get("keepAlive") {
                    Some(e) => {
                        let (c, t) = self.expr(cx, e)?;
                        if t == Ty::Dur { format!("({}) / 1000", c) } else { c }
                    }
                    None => "60".into(),
                };
                let t = self.dur_option(cx, &what, &o, "timeout", 10_000)?;
                Ok((format!("rt::Mqtt::connect({}, {}, {}, {}, {}, {})", u, id, user, pass, keep, t), Ty::Mqtt))
            }
            ("espnow", "start") => {
                let (a, o) = self.split_opts(line, &what, args, &["channel"])?;
                self.args_n(line, &what, a, 0)?;
                let ch = self.int_option(cx, &what, &o, "channel", 0)?;
                Ok((format!("rt::EspNow::start({})", ch), Ty::EspNow))
            }
            _ => Err(self.err(line, format!("'mcu.{}' has no function '{}' (see the README's networking section)", ns, f))),
        }
    }

    fn net_method(&mut self, cx: &mut Cx, ty: Ty, obj: String, m: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("{}.{}", ty.name(), m);
        self.note_block(cx, &what);
        let none = |c: &Self, ret: Ty, f: &str| -> Result<(String, Ty), String> {
            c.args_n(line, &what, args, 0)?;
            Ok((format!("{}.{}()", obj, f), ret))
        };
        match (ty, m) {
            // TCP
            (Ty::Tcp, "write" | "writeLine") => Ok((self.staged(cx, args, format!("{}.write({})", obj, m == "writeLine"))?, Ty::Bool)),
            (Ty::Tcp, "read") => none(self, Ty::Bytes, "read"),
            (Ty::Tcp, "readLine") => {
                let (a, o) = self.split_opts(line, &what, args, &["timeout"])?;
                self.args_n(line, &what, a, 0)?;
                let t = self.dur_option(cx, &what, &o, "timeout", 5_000)?;
                Ok((format!("{}.read_line({})", obj, t), Ty::Str))
            }
            (Ty::Tcp, "available") => none(self, Ty::Bool, "available"),
            (Ty::Tcp, "open") => none(self, Ty::Bool, "open"),
            (Ty::Tcp, "close") => none(self, Ty::Unit, "close"),
            (Ty::Tcp, "peer") => none(self, Ty::Str, "peer"),
            (Ty::Tcp, "onData") => {
                self.args_n(line, &what, args, 1)?;
                let slot = self.handler(cx, &args[0])?;
                Ok((format!("{}.on_data({})", obj, slot), Ty::Unit))
            }
            // UDP
            (Ty::Udp, "sendTo") => {
                if args.len() < 2 {
                    return Err(self.err(line, "udp.sendTo(host, port, ...data)"));
                }
                let h = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                let p = self.arg_of(cx, &what, &args[1], Ty::Int)?;
                Ok((self.staged(cx, &args[2..], format!("{}.send_to({}, {})", obj, h, p))?, Ty::Bool))
            }
            (Ty::Udp, "read") => none(self, Ty::Bytes, "read"),
            (Ty::Udp, "available") => none(self, Ty::Bool, "available"),
            (Ty::Udp, "from") => none(self, Ty::Str, "from"),
            (Ty::Udp, "fromPort") => none(self, Ty::Int, "from_port"),
            (Ty::Udp, "onReceive") => {
                self.args_n(line, &what, args, 1)?;
                let slot = self.handler(cx, &args[0])?;
                Ok((format!("{}.on_receive({})", obj, slot), Ty::Unit))
            }
            // HTTP request (server side)
            (Ty::Req, "method" | "path" | "body") => none(self, Ty::Str, m),
            (Ty::Req, "query" | "header" | "form") => {
                self.args_n(line, &what, args, 1)?;
                let k = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                Ok((format!("{}.{}({})", obj, m, k), Ty::Str))
            }
            (Ty::Req, "send" | "text" | "json" | "html") => {
                let (a, o) = self.split_opts(line, &what, args, &["status", "type"])?;
                let status = self.int_option(cx, &what, &o, "status", 200)?;
                let ctype = match (o.get("type"), m) {
                    (Some(Expr::Str(t)), _) => format!("crate::pstr!({})", byte_lit(t.as_str())),
                    (Some(_), _) => return Err(self.err(line, "type is a string literal, e.g. \"image/svg+xml\"")),
                    (None, "text") => "crate::pstr!(b\"text/plain; charset=utf-8\")".into(),
                    (None, "json") => "crate::pstr!(b\"application/json\")".into(),
                    (None, _) => "crate::pstr!(b\"text/html; charset=utf-8\")".into(),
                };
                Ok((self.staged(cx, a, format!("{}.respond({}, {})", obj, status, ctype))?, Ty::Unit))
            }
            // HTTP response (client side)
            (Ty::Resp, "status") => none(self, Ty::Int, "status"),
            (Ty::Resp, "ok") => none(self, Ty::Bool, "ok"),
            (Ty::Resp, "text") => none(self, Ty::Str, "text"),
            (Ty::Resp, "body") => none(self, Ty::Bytes, "body"),
            // WebSocket
            (Ty::WsServer, "send") => Ok((self.staged(cx, args, format!("{}.send()", obj))?, Ty::Int)),
            (Ty::WsServer, "clients") => none(self, Ty::Int, "clients"),
            (Ty::Ws, "send") => Ok((self.staged(cx, args, format!("{}.send()", obj))?, Ty::Bool)),
            (Ty::Ws, "text") => none(self, Ty::Str, "text"),
            (Ty::Ws, "data") => none(self, Ty::Bytes, "data"),
            (Ty::Ws, "open") => none(self, Ty::Bool, "open"),
            (Ty::Ws, "close") => none(self, Ty::Unit, "close"),
            (Ty::Ws, "onMessage") => {
                self.args_n(line, &what, args, 1)?;
                let slot = self.handler_param(cx, &args[0], Ty::Ws, "net_take", "")?;
                Ok((format!("{}.on_message({})", obj, slot), Ty::Unit))
            }
            // MQTT
            (Ty::Mqtt, "publish") => {
                let (a, o) = self.split_opts(line, &what, args, &["retain"])?;
                if a.is_empty() {
                    return Err(self.err(line, "mqtt.publish(topic, ...payload, { retain })"));
                }
                let t = self.arg_of(cx, &what, &a[0], Ty::Str)?;
                let retain = self.lit_bool(line, &o, "retain", false)?;
                Ok((self.staged(cx, &a[1..], format!("{}.publish({}, {})", obj, t, retain))?, Ty::Bool))
            }
            (Ty::Mqtt, "subscribe") => {
                self.args_n(line, &what, args, 2)?;
                let f = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                let slot = self.handler_param(cx, &args[1], Ty::Mqtt, "net_take", "")?;
                Ok((format!("{}.subscribe({}, {})", obj, f, slot), Ty::Bool))
            }
            (Ty::Mqtt, "connected") => none(self, Ty::Bool, "connected"),
            (Ty::Mqtt, "topic" | "text") => none(self, Ty::Str, m),
            (Ty::Mqtt, "data") => none(self, Ty::Bytes, "data"),
            (Ty::Mqtt, "close") => none(self, Ty::Unit, "close"),
            // ESP-NOW
            (Ty::EspNow, "addPeer" | "removePeer") => {
                self.args_n(line, &what, args, 1)?;
                let mac = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                Ok((format!("{}.{}({})", obj, if m == "addPeer" { "add_peer" } else { "remove_peer" }, mac), Ty::Bool))
            }
            (Ty::EspNow, "send") => {
                if args.is_empty() {
                    return Err(self.err(line, "espnow.send(mac, ...data)"));
                }
                let mac = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                Ok((self.staged(cx, &args[1..], format!("{}.send({})", obj, mac))?, Ty::Bool))
            }
            (Ty::EspNow, "broadcast") => Ok((self.staged(cx, args, format!("{}.broadcast()", obj))?, Ty::Bool)),
            (Ty::EspNow, "onReceive") => {
                self.args_n(line, &what, args, 1)?;
                let slot = self.handler_param(cx, &args[0], Ty::EspNow, "espnow_take", "")?;
                Ok((format!("{}.on_receive({})", obj, slot), Ty::Unit))
            }
            (Ty::EspNow, "from" | "text") => none(self, Ty::Str, m),
            (Ty::EspNow, "data") => none(self, Ty::Bytes, "data"),
            (Ty::EspNow, "rssi") => none(self, Ty::Int, "rssi"),
            _ => Err(self.err(line, format!("{} has no method '{}' (see the README's networking section)", ty.name(), m))),
        }
    }


    fn str_call(&mut self, cx: &mut Cx, obj: String, method: &str, args: &[Expr]) -> Result<(String, Ty), String> {
        let line = cx.line;
        let what = format!("str.{}", method);
        match method {
            "len" | "isEmpty" | "trim" | "toUpperCase" | "toLowerCase" | "bytes" | "code" => {
                self.args_n(line, &what, args, 0)?;
                Ok(match method {
                    "len" => (format!("{}.len()", obj), Ty::Int),
                    // the code of the first character ("A".code() == 65)
                    "code" => (format!("{}.code({})", obj, l16(line)), Ty::Int),
                    "isEmpty" => (format!("({}.len() == 0)", obj), Ty::Bool),
                    "trim" => (format!("{}.trim()", obj), Ty::Str),
                    "toUpperCase" => (format!("{}.upper()", obj), Ty::Str),
                    "toLowerCase" => (format!("{}.lower()", obj), Ty::Str),
                    _ => (format!("{}.bytes()", obj), Ty::Bytes),
                })
            }
            "startsWith" | "endsWith" | "contains" | "indexOf" => {
                self.args_n(line, &what, args, 1)?;
                let o = self.arg_of(cx, &what, &args[0], Ty::Str)?;
                let f = match method {
                    "startsWith" => "starts_with",
                    "endsWith" => "ends_with",
                    "contains" => "contains",
                    _ => "index_of",
                };
                Ok((format!("{}.{}(&{})", obj, f, o), if method == "indexOf" { Ty::Int } else { Ty::Bool }))
            }
            "slice" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(self.err(line, "str.slice takes a start and an optional end"));
                }
                let a = self.arg_of(cx, &what, &args[0], Ty::Int)?;
                let b = match args.get(1) {
                    Some(e) => self.arg_of(cx, &what, e, Ty::Int)?,
                    None => "i32::MAX".into(),
                };
                Ok((format!("{}.slice({}, {})", obj, a, b), Ty::Str))
            }
            other => Err(self.err(
                line,
                format!("str has no method '{}' (len, isEmpty, startsWith, endsWith, contains, indexOf, slice, trim, toUpperCase, toLowerCase, bytes; int(s) parses)", other),
            )),
        }
    }

    /// `[1, 2, 3]` → bytes (each value is checked to be 0..255).
    fn bytes_literal(&mut self, cx: &mut Cx, items: &[Expr]) -> Result<(String, Ty), String> {
        let max = sizes(self.chip, &self.board.opts).0 as usize;
        if items.len() > max {
            return Err(self.err(cx.line, format!("a bytes value holds at most {} bytes here (got {}; raise it with --bytes N, up to 255)", max, items.len())));
        }
        if items.is_empty() {
            return Ok(("rt::Bytes::EMPTY".into(), Ty::Bytes));
        }
        let mut parts = vec![];
        for it in items {
            match it {
                Expr::Int(n) if (0..=255).contains(n) => parts.push(format!("{}u8", n)),
                Expr::Int(n) => return Err(self.err(cx.line, format!("{} is not a byte (0..255)", n))),
                e => {
                    let (c, t) = self.expr(cx, e)?;
                    if t != Ty::Int {
                        return Err(self.err(
                            cx.line,
                            format!("a list on the microcontroller is bytes: its items are ints 0..255, not {}", t.name()),
                        ));
                    }
                    parts.push(format!("rt::byte({}, {})", c, l16(cx.line)));
                }
            }
        }
        Ok((format!("rt::Bytes::of(&[{}])", parts.join(", ")), Ty::Bytes))
    }

    /// `print(a, b, …)`: the values separated by spaces, then CR LF (Fogu's
    /// print ends with a newline; the CR is for serial terminals).
    fn print(&mut self, cx: &mut Cx, args: &[Expr], newline: bool) -> Result<(String, Ty), String> {
        let mut parts: Vec<String> = vec![];
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                parts.push("rt::emit(b' ')".into());
            }
            self.print_value(cx, a, &mut parts)?;
        }
        if newline {
            parts.push("rt::newline()".into());
        }
        Ok((format!("{{ rt::out_lock(); {}; rt::out_unlock(); }}", parts.join("; ")), Ty::Unit))
    }

    fn print_value(&mut self, cx: &mut Cx, e: &Expr, parts: &mut Vec<String>) -> Result<(), String> {
        match e {
            Expr::Str(s) => {
                // in flash on the AVR (read with lpm), like every constant string of the runtime
                match s.as_str().len() {
                    0 => {}
                    1 if s.as_str().is_ascii() => parts.push(format!("rt::emit({})", s.as_str().as_bytes()[0])),
                    _ => parts.push(format!("rt::print_p(crate::pstr!({}))", byte_lit(s.as_str()))),
                }
            }
            Expr::Template(items) => {
                for it in items {
                    self.print_value(cx, it, parts)?;
                }
            }
            e => {
                let (c, t) = self.expr(cx, e)?;
                parts.push(match t {
                    Ty::Int => format!("rt::print_int({})", c),
                    Ty::Bool => format!("rt::print_bool({})", c),
                    Ty::Dur => format!("rt::print_dur({})", c),
                    Ty::Bytes => format!("rt::print_bytes({})", c),
                    Ty::Str => format!("rt::print_str(&{})", c),
                    t => return Err(self.err(cx.line, format!("cannot print {}", t.name()))),
                });
            }
        }
        Ok(())
    }
}

/// `src/board.rs` of the firmware crate: chip family, clock and console.
pub fn board_rs(chip: &Chip, board: &Board) -> String {
    let (tp, tn) = chips::resolve_pin(chip, board.tx).unwrap();
    let (rp, rn) = chips::resolve_pin(chip, board.rx).unwrap();
    let head = format!(
        "// Generated by fogu-mcu: board {}, chip {}.\n\
         pub const CLOCK_HZ: u32 = {};\n\
         pub const BAUD: u32 = 115_200;\n\
         pub const TX: (u8, u8) = ({tp}, {tn});\n\
         pub const RX: (u8, u8) = ({rp}, {rn});\n\
         /// print goes to the chip's own USB (RP2040 CDC, ESP32-C3 USB-Serial-JTAG) instead of the UART.\n\
         pub const USB_CONSOLE: bool = {usb};\n",
        board.name,
        chip.display_name(),
        chip.clock_for(&board.opts),
        usb = board.console == Console::Usb,
    );
    let o = &board.opts;
    let (bytes_n, txq, rxq) = sizes(chip, o);
    let str_n = text_size(chip, o);
    let fs = fs_geometry(chip);
    let head = format!(
        "{head}/// Capacity of a `bytes` value (--bytes) and of a `str` (--text).\n\
         pub const BYTES_N: usize = {bytes_n};\n\
         pub const STR_N: usize = {str_n};\n\
         /// Console transmit and receive queues (--tx-queue, --rx-queue).\n\
         pub const TXN: usize = {txq};\n\
         pub const RXN: usize = {rxq};\n\
         /// The flash store (mcu.fs / mcu.storage): base address (an EEPROM address on the AVR,\n\
         /// a flash offset on the ESP chips), the size of each of its two units, the largest file.\n\
         pub const FS_BASE: u32 = 0x{:X};\n\
         pub const FS_UNIT: u32 = {};\n\
         pub const FS_MAX: usize = {};\n\
         /// STM32F4: the flash sectors of the two units.\n\
         pub const FS_SECTORS: (u32, u32) = ({}, {});\n",
        fs.0, fs.1, fs.2, fs.3 .0, fs.3 .1
    );
    match chip.family {
        Family::F1 | Family::F4 => {
            let f4 = chip.family == Family::F4;
            let usart = match (f4, board.usart) {
                (_, 2) => 0x4000_4400u32,
                (true, _) => 0x4001_1000,
                (false, _) => 0x4001_3800,
            };
            format!(
                "{head}pub const F4: bool = {f4};\n\
                 pub const USART_NUM: u8 = {un};\n\
                 pub const USART: u32 = 0x{usart:08X};\n\
                 /// USART1 = IRQ 37, USART2 = IRQ 38 (F1 and F4).\n\
                 pub const USART_IRQ: u16 = {irq};\n\
                 pub const AF: u32 = 7;\n\
                 /// External clock: Hz (0 = none, run from HSI) and bypass (a clock signal, not a crystal).\n\
                 pub const HSE_HZ: u32 = {hse};\n\
                 pub const HSE_BYPASS: bool = {byp};\n",
                hse = board.hse.0,
                byp = board.hse.1,
                un = board.usart,
                irq = if board.usart == 2 { 38 } else { 37 },
            )
        }
        Family::Esp32c3 | Family::Esp32 => {
            let (gpio, input_only) = if chip.family == Family::Esp32 { (0x3FF4_4000u32, 34) } else { (0x6000_4000, 255) };
            format!(
                "{head}/// GPIO register block.\n\
                 pub const GPIO: u32 = 0x{gpio:08X};\n\
                 /// First input-only GPIO (255: none).\n\
                 pub const INPUT_ONLY_FROM: u8 = {input_only};\n"
            )
        }
        Family::Rp2040 => {
            let pll = if chip.clock_for(o) == 12_000_000 { (0, 0, 0) } else { chips::rp2040_pll(chip.clock_for(o) / 1_000_000).unwrap_or((125, 6, 2)) };
            let b2 = chips::BOOT2.iter().find(|b| b.0 == o.boot2).map(|b| b.1).unwrap_or("BOOT_LOADER_W25Q080");
            format!(
                "{head}/// PLL_SYS (FBDIV, POSTDIV1, POSTDIV2); FBDIV 0 = no PLL, the core runs from the 12 MHz crystal.\n\
                 pub const PLL_SYS: (u32, u32, u32) = ({}, {}, {});\n\
                 /// Second-stage bootloader for the board's flash chip (--boot2 {}).\n\
                 pub const BOOT2: [u8; 256] = rp2040_boot2::{b2};\n",
                pll.0, pll.1, pll.2, o.boot2
            )
        }
        Family::Avr => head,
    }
}

/// Where the flash store lives on each chip: (base, unit size, largest file,
/// STM32F4 sectors). Two units at the end of the flash (the program is at the
/// start); ESP chips: a flash offset below the 4 MB mark; AVR: the EEPROM.
pub fn fs_geometry(chip: &Chip) -> (u32, u32, u32, (u32, u32)) {
    match chip.family {
        Family::Esp32c3 | Family::Esp32 => (0x3F_0000, 32 * 1024, 4096, (0, 0)),
        Family::Rp2040 => (0x1F_0000, 32 * 1024, 4096, (0, 0)),
        // sectors 4 (64 KB at 0x08010000) and 5 (128 KB at 0x08020000; its first 64 KB used)
        Family::F4 => (0x0801_0000, 64 * 1024, 4096, (4, 5)),
        // the last 4 KB: two units of two 1 KB pages
        Family::F1 => (chips::FLASH_BASE + chip.flash_kb * 1024 - 4096, 2048, 1024, (0, 0)),
        Family::Avr => (0, 512, 128, (0, 0)),
    }
}

/// `bytes` capacity, console transmit and receive queue sizes for these options.
pub fn sizes(chip: &Chip, o: &chips::Opts) -> (u32, u32, u32) {
    let avr = chip.family == Family::Avr;
    let pick = |v: u32, d: u32| if v == 0 { d } else { v };
    (pick(o.bytes, if avr { 32 } else { 64 }), pick(o.tx_queue, if avr { 64 } else { 256 }), pick(o.rx_queue, if avr { 32 } else { 128 }))
}

/// Capacity of a `str` (--text): 64 by default, 32 on the AVR.
pub fn text_size(chip: &Chip, o: &chips::Opts) -> u32 {
    if o.text != 0 {
        o.text
    } else if chip.family == Family::Avr {
        32
    } else {
        64
    }
}

/// Checks the size options: `bytes` 1..255, queues powers of two (16..256 on
/// the AVR, whose 8-bit indices are read without a lock; 16..16384 elsewhere).
pub fn check_sizes(chip: &Chip, o: &chips::Opts) -> Result<(), String> {
    let (b, t, r) = sizes(chip, o);
    if !(1..=255).contains(&b) {
        return Err(format!("--bytes must be 1..255 (got {})", b));
    }
    if !(1..=255).contains(&text_size(chip, o)) {
        return Err(format!("--text must be 1..255 (got {})", o.text));
    }
    let max = if chip.family == Family::Avr { 256 } else { 16384 };
    for (what, v) in [("--tx-queue", t), ("--rx-queue", r)] {
        if !v.is_power_of_two() || !(16..=max).contains(&v) {
            return Err(format!("{} must be a power of two, 16..{} on the {} (got {})", what, max, chip.display_name(), v));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comp(src: &str) -> Result<String, String> {
        let board = chips::board("nucleo-f401re").unwrap();
        let chip = chips::chip(board.chip).unwrap();
        compile(src, "t.fg", chip, board).map(|o| o.main_rs)
    }

    #[test]
    fn blink() {
        let rs = comp(
            "import mcu from \"mcu\"\nconst led = mcu.pin(\"PA5\").output()\nlet n = 0\nloop {\n  led.toggle()\n  n += 1\n  print(`tick ${n}`)\n  mcu.delay(500ms)\n}\n",
        )
        .unwrap();
        assert!(rs.contains("g_led = rt::Pin::at(0, 5).output();"), "{}", rs);
        assert!(rs.contains("loop {"));
        assert!(rs.contains("g_n = rt::add(g_n, 1, 6);"), "{}", rs);
        assert!(rs.contains("rt::print_p(crate::pstr!(b\"tick \")); rt::print_int(g_n); rt::newline();"), "{}", rs);
        assert!(rs.contains("rt::delay_ms(500);"));
        assert!(rs.contains("    rt::poll();"), "loops poll the event handlers");
        assert!(rs.contains("pub const NHANDLERS: usize = 0;"));
    }

    #[test]
    fn bit_operators_and_sized_numbers() {
        let rs = comp(
            "let f = 1 | 4\nf &= ~1\nf ^= 2\nlet s = f << 3\ns >>= 1\nlet b: uint8 = 200\nfn mix(a: uint8, v: int): int16 { return int16(uint8(a ^ v) * 3) }\nprint(mix(b, s), f & 4 != 0, uint16(70000), byte(300), int8(200))\n",
        )
        .unwrap();
        assert!(rs.contains("g_f = (1i32 | 4i32);") || rs.contains("(1 | 4)"), "{}", rs);
        assert!(rs.contains("(g_f & (!1"), "{}", rs);
        assert!(rs.contains("rt::shl(g_f, 3"), "{}", rs);
        assert!(rs.contains("rt::shr(g_s, 1"), "{}", rs);
        // an annotation is a range, checked where the value is bound — unless the
        // compiler knows the value fits: a literal, a sized global, a conversion
        assert!(rs.contains("static mut g_b: u8 = 0;") && rs.contains("g_b = (200) as u8;"), "{}", rs);
        assert!(rs.contains("f_mix((g_b as i32), g_s)"), "{}", rs);
        assert!(!rs.contains("rt::range("), "{}", rs);
        let checked = comp("import mcu from \"mcu\"\nfn half(a: uint8, v: int): int16 { return a * v }\nprint(half(mcu.millis(), 3))\n").unwrap();
        assert!(checked.contains("f_half(rt::range(rt::millis(), 0, 255, 3), 3)"), "{}", checked);
        assert!(checked.contains("return rt::range(rt::mul(v_a, v_v, 2), -32768, 32767, 2);"), "{}", checked);
        assert!(rs.contains("as u8 as i32)"), "{}", rs);
        assert!(rs.contains("as u16 as i32)"), "{}", rs);
        assert!(rs.contains("as i8 as i32)"), "{}", rs);
        // 64-bit and float types do not exist on a microcontroller
        let e = comp("let x: int64 = 1\n").unwrap_err();
        assert!(e.contains("needs 64 bits"), "{}", e);
        let e = comp("print(float32(1))\n").unwrap_err();
        assert!(e.contains("floats are not supported"), "{}", e);
        let e = comp("let x = 1 & true\n").unwrap_err();
        assert!(e.contains("cannot apply '&' to int and bool"), "{}", e);
    }

    #[test]
    fn sized_globals_are_stored_in_their_size() {
        let src = "import mcu from \"mcu\"\n\
            let a: uint8 = 5\nlet b: int8 = -3\nlet c: uint16 = 1000\nlet d: int16 = -1000\nlet e: uint32 = 7\nlet f: int32 = 9\nlet g = 1\nlet h: byte = 1\n\
            const k: uint8 = 200\n\
            fn low(): uint8 { return mcu.millis() & 0xFF }\n\
            a = mcu.millis()\n\
            a = 77\n\
            a = h\n\
            c = a\n\
            a = c\n\
            a += 1\n\
            b -= g\n\
            a = low()\n\
            a = uint8(g)\n\
            d = int8(g)\n\
            a = g & 0x0F\n\
            e = g\n\
            f = g\n\
            a = k\n\
            print(a + b, c, d, e, f, g, h)\n";
        let rs = comp(src).unwrap();
        // the RAM of a global is the size of its type
        for decl in ["g_a: u8 = 0;", "g_b: i8 = 0;", "g_c: u16 = 0;", "g_d: i16 = 0;", "g_e: u32 = 0;", "g_f: i32 = 0;", "g_g: i32 = 0;", "g_h: u8 = 0;", "g_k: u8 = 0;"] {
            assert!(rs.contains(&format!("static mut {}", decl)), "{}: {}", decl, rs);
        }
        // a literal in range needs no check
        assert!(rs.contains("g_a = (5) as u8;") && rs.contains("g_b = (-3) as i8;"), "{}", rs);
        assert!(rs.contains("g_a = (77) as u8;"), "{}", rs);
        // a value the compiler knows nothing about is checked, then narrowed
        assert!(rs.contains("g_a = (rt::range(rt::millis(), 0, 255, 12)) as u8;"), "{}", rs);
        // the same or a narrower sized type: no check; a wider one: checked
        assert!(rs.contains("g_a = ((g_h as i32)) as u8;"), "{}", rs);
        assert!(rs.contains("g_c = ((g_a as i32)) as u16;"), "{}", rs);
        assert!(rs.contains("g_a = (rt::range((g_c as i32), 0, 255, 16)) as u8;"), "{}", rs);
        // compound assignments: the arithmetic is on i32, the result is checked
        assert!(rs.contains("g_a = (rt::range(rt::add((g_a as i32), 1, 17), 0, 255, 17)) as u8;"), "{}", rs);
        assert!(rs.contains("g_b = (rt::range(rt::sub((g_b as i32), g_g, 18), -128, 127, 18)) as i8;"), "{}", rs);
        // a sized result, a conversion, a mask: known to fit
        assert!(rs.contains("g_a = (f_low()) as u8;"), "{}", rs);
        assert!(rs.contains("return (rt::millis() & 255);"), "{}", rs);
        assert!(rs.contains("g_a = (((g_g) as u8 as i32)) as u8;"), "{}", rs);
        assert!(rs.contains("g_d = (((g_g) as i8 as i32)) as i16;"), "{}", rs);
        assert!(rs.contains("g_a = ((g_g & 15)) as u8;"), "{}", rs);
        // uint32 holds 0..2147483647: a plain int is checked; int32 is an int
        assert!(rs.contains("g_e = (rt::range(g_g, 0, 2147483647, 23)) as u32;"), "{}", rs);
        assert!(rs.contains("g_f = g_g;"), "{}", rs);
        assert!(rs.contains("g_a = ((g_k as i32)) as u8;"), "{}", rs);
        // reads widen to the i32 the arithmetic uses
        assert!(rs.contains("rt::add((g_a as i32), (g_b as i32), 26)"), "{}", rs);
        assert!(rs.contains("rt::print_int((g_c as i32))"), "{}", rs);
        // locals stay i32, and a write to one is not checked (as before)
        let rs = comp("import mcu from \"mcu\"\nfn f(): int {\n    let x: uint8 = 5\n    x = mcu.millis()\n    const y: uint8 = mcu.millis() & 0xFF\n    let z: uint8 = y\n    return x + z\n}\nprint(f())\n").unwrap();
        assert!(rs.contains("let mut v_x: i32 = 5;") && rs.contains("v_x = rt::millis();"), "{}", rs);
        assert!(rs.contains("let mut v_z: i32 = v_y;"), "a local constant keeps its range: {}", rs);
        // a write that does not fit stops the program at its line (E_RANGE)
        let rs = comp("let n: uint8 = 250\nn = 300\nn += 10\nprint(n)\n").unwrap();
        assert!(rs.contains("g_n = (rt::range(300, 0, 255, 2)) as u8;"), "{}", rs);
        assert!(rs.contains("g_n = (rt::range(rt::add((g_n as i32), 10, 3), 0, 255, 3)) as u8;"), "{}", rs);
        // other types and wrong values are refused as before
        let e = comp("let n: uint8 = 1\nn = true\n").unwrap_err();
        assert!(e.contains("cannot assign bool to 'n' (int)"), "{}", e);
    }

    #[test]
    fn short_names_of_the_sized_types() {
        let rs = comp("let a: u8 = 5\nlet b: i8 = 1\nlet c: u16 = 2\nlet d: i16 = 3\nlet e: u32 = 4\nlet f: i32 = 6\nfn g(v: u8, w: i16): u16 { return u16(v + w) }\nprint(g(a, d), u8(300), i8(200), i16(70000), u32(5), i32(6), b, c, e, f)\n").unwrap();
        for decl in ["g_a: u8 = 0;", "g_b: i8 = 0;", "g_c: u16 = 0;", "g_d: i16 = 0;", "g_e: u32 = 0;", "g_f: i32 = 0;"] {
            assert!(rs.contains(&format!("static mut {}", decl)), "{}: {}", decl, rs);
        }
        assert!(rs.contains("f_g((g_a as i32), (g_d as i32))"), "{}", rs);
        assert!(rs.contains("((300) as u8 as i32)") && rs.contains("((200) as i8 as i32)") && rs.contains("((70000) as i16 as i32)"), "{}", rs);
        assert!(rs.contains("rt::range(5, 0, i32::MAX,"), "{}", rs);
        // the same program with the long names is the same firmware
        let long = comp("let a: uint8 = 5\nlet b: int8 = 1\nlet c: uint16 = 2\nlet d: int16 = 3\nlet e: uint32 = 4\nlet f: int32 = 6\nfn g(v: uint8, w: int16): uint16 { return uint16(v + w) }\nprint(g(a, d), uint8(300), int8(200), int16(70000), uint32(5), int32(6), b, c, e, f)\n").unwrap();
        let code = |s: &str| s.lines().filter(|l| !l.contains("SOURCE") && !l.trim_start().starts_with("//")).take_while(|l| !l.contains("pub fn source_of")).collect::<Vec<_>>().join("\n");
        assert_eq!(code(&rs), code(&long));
        // 64 bits and floats stay refused
        for (src, why) in [("let x: i64 = 1\n", "needs 64 bits"), ("let x: u64 = 1\n", "needs 64 bits"), ("let x: f32 = 1\n", "float"), ("let x: f64 = 1\n", "float"), ("print(u64(1))\n", "needs 64 bits")] {
            let e = comp(src).unwrap_err();
            assert!(e.contains(why), "{}: {}", src, e);
        }
        // a function may still be called u16 (mcu/drivers/bits has one)
        let rs = comp("fn u16(hi: int, lo: int): int { return hi << 8 | lo }\nprint(u16(1, 2))\n").unwrap();
        assert!(rs.contains("f_u16(1, 2)"), "{}", rs);
    }

    #[test]
    fn sized_constant_of_a_module_takes_no_ram() {
        let m = "export const ADDR: uint8 = 0x76\nconst REG: u8 = 0xD0\nexport const BAD: uint8 = 300\nlet last: uint8 = 0\nexport fn id(): int {\n    last = ADDR\n    last = REG\n    return last + ADDR + REG\n}\n";
        let rs = comp_mods("import k from \"./k.fg\"\nlet a: uint8 = k.ADDR\nprint(k.id(), a)\n", &[("k", m)]).unwrap();
        // compile-time constants: no static, used as literals, known to fit
        assert!(!rs.contains("ADDR") && !rs.contains("REG"), "{}", rs);
        assert!(rs.contains("static mut g_1k_last: u8 = 0;"), "{}", rs);
        assert!(rs.contains("g_1k_last = (118) as u8;") && rs.contains("g_1k_last = (208) as u8;"), "{}", rs);
        assert!(rs.contains("g_a = (118) as u8;"), "{}", rs);
        // a value outside the type is, as before, a variable whose declaration stops the program
        assert!(rs.contains("static mut g_1k_BAD: u8 = 0;") && rs.contains("g_1k_BAD = (rt::range(300, 0, 255,"), "{}", rs);
    }

    #[test]
    fn char_type() {
        let rs = comp("let c: char = \"A\"\nfn up(ch: char): char { return char(ch.code() & ~32) }\nprint(up(c), char(66), c.code(), char(\"z\"))\n").unwrap();
        assert!(rs.contains("rt::one_char("), "a char annotation checks the length: {}", rs);
        assert!(rs.contains("rt::Str::of_code("), "{}", rs);
        assert!(rs.contains(".code("), "{}", rs);
        let e = comp("let c: char = 5\n").unwrap_err();
        assert!(e.contains("declared str but the value is int"), "{}", e);
        let e = comp("print(char(true))\n").unwrap_err();
        assert!(e.contains("char() takes an int"), "{}", e);
    }

    #[test]
    fn pin_gestures() {
        let src = "import mcu from \"mcu\"\nconst b = mcu.button()\nlet n = 0\nb.onClick(() => { n += 1 })\nb.onDblClick(() => { n += 2 }, { window: 300ms })\nb.onChange(() => { n += 4 }, { interrupt: false, debounce: 5ms })\nloop { mcu.delay(10ms) }\n";
        let rs = comp(src).unwrap();
        assert!(rs.contains("pub const NGESTURES: usize = 3;"), "{}", rs);
        assert!(rs.contains(".input(1), 2, 0, true, 20, 400)"), "click: interrupt, 20 ms debounce: {}", rs);
        assert!(rs.contains(".input(1), 3, 1, true, 20, 300)"), "double click with its window: {}", rs);
        assert!(rs.contains("rt::on_gesture(g_b, 1, 2, false, 5, 400)"), "change, sampled: {}", rs);
        // an immediate handler runs inside the interrupt: it needs one
        let e = comp("import mcu from \"mcu\"\nmcu.button().onClick(() => {}, { interrupt: false, immediate: true })\n").unwrap_err();
        assert!(e.contains("needs interrupt: true"), "{}", e);
        let e = comp("import mcu from \"mcu\"\nmcu.button().onClick(() => {}, { window: 1s })\n").unwrap_err();
        assert!(e.contains("pin.onDblClick"), "{}", e);
        // a program without gestures has an empty table
        assert!(comp("print(1)\n").unwrap().contains("pub const NGESTURES: usize = 0;"));
    }

    #[test]
    fn functions_and_inference() {
        let rs = comp(
            "fn add(a, b) { return a + b }\nfn even(n: int): bool { return n % 2 == 0 }\nfn fact(n: int): int { if n <= 1 { return 1 } return n * fact(n - 1) }\nfor i in 0..3 { print(add(i, 1), even(i), fact(i)) }\n",
        )
        .unwrap();
        assert!(rs.contains("fn f_add(mut v_a: i32, mut v_b: i32) -> i32 {"));
        assert!(rs.contains("fn f_even(mut v_n: i32) -> bool {"));
        assert!(rs.contains("for v_i in (0)..(3) {"));
    }

    #[test]
    fn line_map_points_at_fogu_lines() {
        let rs = comp("let x = 1\n\nlet y = x / 0\n").unwrap();
        let lines: Vec<&str> = rs.lines().collect();
        let idx = lines.iter().position(|l| l.contains("g_y = rt::div(g_x, 0, 3);")).unwrap();
        let map_line = lines.iter().find(|l| l.starts_with("static LINE_MAP")).unwrap();
        let inner = &map_line[map_line.find('[').unwrap() + 1..];
        let inner = &inner[inner.find('[').unwrap() + 1..inner.rfind(']').unwrap()];
        let map: Vec<u32> = inner.split(',').map(|s| s.parse().unwrap()).collect();
        assert_eq!(map[idx], 3);
    }

    #[test]
    fn rtos_calls() {
        let (c, b) = (chips::chip("rp2040").unwrap(), chips::board("pico").unwrap());
        let rs = compile(
            "import mcu from \"mcu\"\nfn work() {\n    let next = mcu.millis()\n    while true {\n        next += 10\n        mcu.delayUntil(next)\n    }\n}\nconst t = mcu.task(work, { stack: 160 })\nprint(t.cpu(), mcu.cpuMain())\n",
            "t.fg",
            c,
            b,
        )
        .unwrap()
        .main_rs;
        assert!(rs.contains("rt::delay_until(") && rs.contains("g_t.cpu()") && rs.contains("rt::cpu_main()"), "{}", rs);
        assert!(rs.contains("TASK_POOL: usize = 512"), "{}", rs); // 160 is raised to the RP2040's minimum
    }

    #[test]
    fn interrupt_calls() {
        let (c, b) = (chips::chip("f401re").unwrap(), chips::board("nucleo-f401re").unwrap());
        let out = compile(
            "import mcu from \"mcu\"\nconst p = mcu.pin(\"PA0\").inputPullUp()\nconst q = mcu.isrQueue(8)\nlet n = 0\nfn h() {\n    n += 1\n    q.trySend(n)\n}\np.onInterrupt(\"falling\", h, { immediate: true, priority: 1 })\np.off()\np.on()\nprint(p.pulseCount(), mcu.handled(h), mcu.missed(h), mcu.inInterrupt())\nmcu.critical(() => { n = 0 })\nmcu.interrupts(false)\nmcu.interrupts(true)\np.detachInterrupt()\n",
            "t.fg",
            c,
            b,
        )
        .unwrap();
        let rs = out.main_rs;
        assert!(rs.contains("rt::on_edge(g_p, 2, 0, false); rt::pin_irq_priority(g_p, 1);") && rs.contains("rt::pin_irq_enable(g_p, false)") && rs.contains("rt::pin_irq_detach(g_p)"), "{}", rs);
        assert!(rs.contains("rt::pulse_count(g_p)") && rs.contains("rt::handler_counts(0).0") && rs.contains("rt::handler_counts(0).1") && rs.contains("rt::critical_run(f_critical1)") && rs.contains("rt::interrupts_set(false)"), "{}", rs);
        // two pins on one EXTI line, a level mode on the STM32, a wait inside mcu.critical
        let e = compile("import mcu from \"mcu\"\nfn h() { }\nmcu.pin(\"PA5\").onInterrupt(\"rising\", h)\nmcu.pin(\"PB5\").onInterrupt(\"rising\", h)\n", "t.fg", c, b).err().unwrap();
        assert!(e.contains("EXTI line 5"), "{}", e);
        let e = compile("import mcu from \"mcu\"\nfn h() { }\nmcu.pin(\"PA5\").onInterrupt(\"low\", h)\n", "t.fg", c, b).err().unwrap();
        assert!(e.contains("edges only"), "{}", e);
        let e = compile("import mcu from \"mcu\"\nmcu.critical(() => { mcu.delay(1ms) })\n", "t.fg", c, b).err().unwrap();
        assert!(e.contains("immediate handler"), "{}", e);
    }

    #[test]
    fn zigbee_calls() {
        let (c, b) = (chips::chip("rp2040").unwrap(), chips::board("pico").unwrap());
        let out = compile(
            "import mcu from \"mcu\"\nconst x = mcu.zigbee.xbee({ baud: 9600 })\nconst v = x.at(\"VR\")\nx.send(\"0013A20040A1B2C3\", \"hi\")\nx.broadcast([1, 2])\nconst p = x.receive(500ms)\nprint(x.from(), x.address(), x.setAt(\"NI\", \"node\"))\n",
            "t.fg",
            c,
            b,
        )
        .unwrap();
        assert!(out.features.zigbee);
        let rs = out.main_rs;
        assert!(rs.contains("rt::Zigbee::new(rt::UartPort::new(0, 1, (0, 8), (0, 9), 9600, 0, 1, None, 0, 2))"), "{}", rs);
        assert!(rs.contains("g_x.send(&") && rs.contains("g_x.broadcast(") && rs.contains("g_x.receive(500)") && rs.contains("g_x.at_set(&"), "{}", rs);
    }

    #[test]
    fn ble_calls() {
        let (c, b) = (chips::chip("esp32c3").unwrap(), chips::board("esp32c3-supermini").unwrap());
        let out = compile(
            "import mcu from \"mcu\"\nmcu.ble.advertise({ name: \"x\", data: [1, 2], interval: 50ms })\nconst n = mcu.ble.scan(2s)\nprint(mcu.ble.deviceName(0), mcu.ble.deviceRssi(0), mcu.ble.address())\nmcu.ble.stop()\n",
            "t.fg",
            c,
            b,
        )
        .unwrap();
        assert!(out.features.ble && !out.features.net);
        let rs = out.main_rs;
        assert!(rs.contains("rt::ble_advertise(&") && rs.contains(", 50, false)") && rs.contains("rt::ble_scan(2000)") && rs.contains("HEAP_SIZE: usize = 65536"), "{}", rs);
        let e = compile("import mcu from \"mcu\"\nmcu.ble.stop()\n", "t.fg", chips::chip("rp2040").unwrap(), chips::board("pico").unwrap()).err().unwrap();
        assert!(e.contains("ESP32"), "{}", e);
    }

    #[test]
    fn lora_calls() {
        let (c, b) = (chips::chip("esp32c3").unwrap(), chips::board("esp32c3-supermini").unwrap());
        let out = compile(
            "import mcu from \"mcu\"\nconst radio = mcu.lora({ cs: \"GPIO7\", reset: \"GPIO10\", dio0: \"GPIO3\", freq: 868000000, sf: 9, bw: 250000, cr: 6, power: 14 })\nradio.send(\"hi\")\nconst p = radio.receive(2s)\nprint(radio.rssi(), radio.snr(), radio.version())\n",
            "t.fg",
            c,
            b,
        )
        .unwrap();
        assert!(out.features.lora);
        let rs = out.main_rs;
        assert!(rs.contains(".with_cs(rt::Pin::at(0, 7)), rt::Pin::at(0, 10), rt::Pin::at(0, 3), 868000000, 9, 8, 2, 14, 18, true, 2)"), "{}", rs);
        assert!(rs.contains("g_radio.send(rt::Bytes::of(") && rs.contains("g_radio.receive(2000)"), "{}", rs);
        let e = compile("import mcu from \"mcu\"\nconst r = mcu.lora({ cs: \"GPIO7\", bw: 100000 })\n", "t.fg", c, b).err().unwrap();
        assert!(e.contains("bandwidth"), "{}", e);
    }

    #[test]
    fn rfid_calls() {
        let (c, b) = (chips::chip("esp32c3").unwrap(), chips::board("esp32c3-supermini").unwrap());
        let out = compile(
            "import mcu from \"mcu\"\nconst r = mcu.rfid.mfrc522({ cs: \"GPIO7\", reset: \"GPIO10\" })\nconst uid = r.scan()\nconst blk = r.readBlock(4)\nprint(r.version(), r.writeBlock(5, blk, [1, 2, 3, 4, 5, 6]))\nr.halt()\nconst p = mcu.rfid.pn532({ address: 0x24 })\n",
            "t.fg",
            c,
            b,
        )
        .unwrap();
        assert!(out.features.rfid);
        let rs = out.main_rs;
        assert!(rs.contains("rt::Rfid::mfrc522(rt::Spi::new(0, 0, (0, 4), (0, 6), (0, 5), 4000000, 0, 2).with_cs(rt::Pin::at(0, 7)), rt::Pin::at(0, 10))"), "{}", rs);
        assert!(rs.contains("g_r.read_block(4, rt::Bytes::EMPTY)") && rs.contains("g_r.write_block(5, g_blk, ") && rs.contains("rt::Rfid::pn532(rt::I2c::new("), "{}", rs);
        let e = compile("import mcu from \"mcu\"\nconst r = mcu.rfid.mfrc522()\n", "t.fg", c, b).err().unwrap();
        assert!(e.contains("chip select"), "{}", e);
    }

    #[test]
    fn usb_hid_calls() {
        let (c, b) = (chips::chip("rp2040").unwrap(), chips::board("pico").unwrap());
        let out = compile(
            "import mcu from \"mcu\"\nconst kb = mcu.usb.keyboard()\nconst m = mcu.usb.mouse()\nkb.type(\"hi\")\nkb.tap(\"enter\")\nm.move(10, -5)\nm.click(1)\nprint(kb.ready())\n",
            "t.fg",
            c,
            b,
        )
        .unwrap();
        assert!(out.features.usb);
        let rs = out.main_rs;
        assert!(rs.contains("USB_HID: bool = true") && rs.contains("USB_KEYBOARD: bool = true") && rs.contains("USB_MOUSE: bool = true"), "{}", rs);
        assert!(rs.contains("g_kb.type_str(&") && rs.contains("g_m.move_by(10, -5)") && rs.contains("g_m.click(1)"), "{}", rs);
        let mut uart = b.clone();
        uart.console = chips::Console::Uart;
        let e = compile("import mcu from \"mcu\"\nconst kb = mcu.usb.keyboard()\n", "t.fg", c, &uart).err().unwrap();
        assert!(e.contains("--console uart"), "{}", e);
        let (f1, bp) = (chips::chip("f103c8").unwrap(), chips::board("bluepill").unwrap());
        let e = compile("import mcu from \"mcu\"\nconst kb = mcu.usb.keyboard()\n", "t.fg", f1, bp).err().unwrap();
        assert!(e.contains("STM32F4"), "{}", e);
        let rs = compile("import mcu from \"mcu\"\nconst m = mcu.usb.mouse()\nm.scroll(1)\n", "t.fg", chips::chip("f401cc").unwrap(), chips::board("blackpill-f401").unwrap()).unwrap().main_rs;
        assert!(rs.contains("USB_KEYBOARD: bool = false") && rs.contains("rt::usb_hid_start("), "{}", rs);
    }

    #[test]
    fn power_calls() {
        let (c, b) = (chips::chip("atmega328p").unwrap(), chips::board("uno").unwrap());
        let rs = compile(
            "import mcu from \"mcu\"\nconst r = mcu.resetReason()\nconst wd = mcu.watchdog(2s)\nwd.feed()\nprint(wd.timeout())\nmcu.deepSleep(10s, { wake: \"D2\" })\nmcu.deepSleep(500)\nmcu.reset()\n",
            "t.fg",
            c,
            b,
        )
        .unwrap()
        .main_rs;
        assert!(rs.contains("rt::reset_reason()") && rs.contains("rt::Watchdog::new(2000, 3)") && rs.contains("g_wd.feed()"), "{}", rs);
        assert!(rs.contains("rt::sleep_deep(10000, rt::Pin::at(3, 2))") && rs.contains("rt::sleep_deep(500, rt::Pin::NONE)") && rs.contains("rt::reset_now()"), "{}", rs);
        let (c3, sb) = (chips::chip("esp32c3").unwrap(), chips::board("esp32c3-supermini").unwrap());
        let e = compile("import mcu from \"mcu\"\nmcu.deepSleep(1s, { wake: \"GPIO7\" })\n", "t.fg", c3, sb).err().unwrap();
        assert!(e.contains("GPIO0..GPIO5"), "{}", e);
        let e = compile("import mcu from \"mcu\"\nconst w = mcu.watchdog(\"x\")\n", "t.fg", c3, sb).err().unwrap();
        assert!(e.contains("duration"), "{}", e);
    }

    #[test]
    fn spi_devices() {
        let (c, b) = (chips::chip("rp2040").unwrap(), chips::board("pico").unwrap());
        let rs = compile(
            "import mcu from \"mcu\"\nconst s = mcu.spi({ freq: 8000000, mode: 3, bitOrder: \"lsb\", cs: \"GP5\" })\nconst id = s.writeRead([0x9F], 3, 0xFF)\nconst r = s.read(4)\ns.select()\nconst x = s.transferByte(1)\ns.deselect()\nprint(s.freq(), s.mode(), id == r)\n",
            "t.fg",
            c,
            b,
        )
        .unwrap()
        .main_rs;
        assert!(rs.contains("rt::Spi::new(0, 1, (0, 18), (0, 19), (0, 16), 8000000, 3, 2).with_cs(rt::Pin::at(0, 5)).with_lsb(true)"), "{}", rs);
        assert!(rs.contains("g_s.write_read(") && rs.contains(", 3, 255, 3)"), "{}", rs);
        assert!(rs.contains("g_s.read_fill(4, 0, 4)"), "{}", rs);
        assert!(rs.contains("__s.select(5)") && rs.contains("__s.deselect(7)"), "{}", rs);
        assert!(rs.contains("(g_id == g_r)"), "{}", rs);
        let e = compile("import mcu from \"mcu\"\nconst s = mcu.spi({ cs: \"GP18\" })\n", "t.fg", c, b).err().unwrap();
        assert!(e.contains("cs is a pin of its own"), "{}", e);
        let e = compile("import mcu from \"mcu\"\nconst s = mcu.spi({ mode: 4 })\n", "t.fg", c, b).err().unwrap();
        assert!(e.contains("mode: 0..3"), "{}", e);
    }

    #[test]
    fn uart_calls() {
        let (c, b) = (chips::chip("rp2040").unwrap(), chips::board("pico").unwrap());
        let rs = compile(
            "import mcu from \"mcu\"\nconst p = mcu.uart({ baud: 19200, parity: \"even\", de: \"GP10\", turnaround: 50 })\np.print(\"hi\", 1)\nconst l = p.readLine(200ms)\nconst b = p.readBytes()\np.onReceive(() => { }, { immediate: true })\nconst crc = mcu.crc16([1, 3])\n",
            "t.fg",
            c,
            b,
        )
        .unwrap();
        assert!(rs.main_rs.contains("rt::UartPort::new(0, 1, (0, 8), (0, 9), 19200, 1, 1, Some(rt::Pin::at(0, 10)), 50, 2)"), "{}", rs.main_rs);
        assert!(rs.main_rs.contains("rt::uart_stage_begin(); rt::print_p(crate::pstr!(b\"hi\")); rt::emit(b' '); rt::print_int(1); rt::sink_end(__s); g_p.send(true) }"), "{}", rs.main_rs);
        assert!(rs.main_rs.contains("g_p.read_line(200)"));
        assert!(rs.main_rs.contains("rt::crc16_modbus("));
        assert!(rs.features.uart);
        // the console's unit, a wrong pin pair, a third port, parity on the AVR
        let mut bu = b.clone();
        bu.console = chips::Console::Uart;
        let e = compile("import mcu from \"mcu\"\nconst p = mcu.uart(0, { tx: \"GP12\", rx: \"GP13\" })\n", "t.fg", c, &bu).err().unwrap();
        assert!(e.contains("no UART 0"), "{}", e);
        assert!(compile("import mcu from \"mcu\"\nconst p = mcu.uart(0, { tx: \"GP12\", rx: \"GP13\" })\n", "t.fg", c, b).is_ok());
        let e = compile("import mcu from \"mcu\"\nconst p = mcu.uart(1, { tx: \"GP0\", rx: \"GP9\" })\n", "t.fg", c, b).err().unwrap();
        assert!(e.contains("not a pin pair of UART 1"), "{}", e);
        let (ca, ba) = (chips::chip("atmega328p").unwrap(), chips::board("uno").unwrap());
        let e = compile("import mcu from \"mcu\"\nconst p = mcu.uart({ parity: \"odd\" })\n", "t.fg", ca, ba).err().unwrap();
        assert!(e.contains("8N1"), "{}", e);
        let e = compile("import mcu from \"mcu\"\nconst p = mcu.uart({ baud: 19200 })\n", "t.fg", ca, ba).err().unwrap();
        assert!(e.contains("300..9600"), "{}", e);
        let e = compile("import mcu from \"mcu\"\nconst p = mcu.uart()\np.onReceive(() => { }, { immediate: true })\n", "t.fg", ca, ba).err().unwrap();
        assert!(e.contains("immediate"), "{}", e);
    }

    #[test]
    fn errors_have_lines() {
        let e = comp("let x = 1\nlet y = 2.5\n").unwrap_err();
        assert!(e.starts_with("t.fg:2: floats"), "{}", e);
        let e = comp("let s = \"hi\"\nlet n = s + 1\n").unwrap_err();
        assert!(e.contains("t.fg:2:") && e.contains("cannot apply '+' to str and int"), "{}", e);
        let e = comp("let x = 1\nif x { print(1) }\n").unwrap_err();
        assert!(e.contains("t.fg:2:") && e.contains("must be a bool"), "{}", e);
        let e = comp("import mcu from \"mcu\"\nmcu.delay(5)\n").unwrap_err();
        assert!(e.contains("needs duration, got int"), "{}", e);
        let e = comp("import mcu from \"mcu\"\nconst p = mcu.pin(\"PA2\").output()\n").unwrap_err();
        assert!(e.contains("serial console TX"), "{}", e);
        let e = comp("const x = 1\nx = 2\n").unwrap_err();
        assert!(e.contains("constant"), "{}", e);
        let e = comp("fn f(n) { if n > 0 { return f(n - 1) } return 0 }\nprint(f(3))\n").unwrap_err();
        assert!(e.contains("return type annotation"), "{}", e);
        let e = comp("import os from \"fogu:os\"\n").unwrap_err();
        assert!(e.contains("t.fg:1: only `import mcu"), "{}", e);
        let e = comp("const l = [1, 256]\n").unwrap_err();
        assert!(e.contains("not a byte"), "{}", e);
        let e = comp("const l = [true]\n").unwrap_err();
        assert!(e.contains("ints 0..255"), "{}", e);
        let e = comp("const m = { a: 1 }\n").unwrap_err();
        assert!(e.contains("maps"), "{}", e);
        let e = comp("print(len(3))\n").unwrap_err();
        assert!(e.contains("len needs bytes"), "{}", e);
        let e = comp("let x = 1 +\n").unwrap_err();
        assert!(e.starts_with("t.fg:"), "{}", e);
    }

    #[test]
    fn members_import_and_serial() {
        let rs = comp(
            "import { delay, serial, led } from \"mcu\"\nconst l = led().output()\nwhile true { if serial.available() { const c = serial.read()\n serial.write(\"got \", c) }\n delay(1s) }\n",
        )
        .unwrap();
        assert!(rs.contains("rt::available()") && rs.contains("rt::getc()") && rs.contains("rt::delay_ms(1000)"));
    }

    fn comp_for(board: &str, src: &str) -> Result<String, String> {
        let board = chips::board(board).unwrap();
        let chip = chips::chip(board.chip).unwrap();
        compile(src, "t.fg", chip, board).map(|o| o.main_rs)
    }

    #[test]
    fn other_boards() {
        let blink = "import mcu from \"mcu\"\nconst led = mcu.led().output()\nloop { led.toggle()\n mcu.delay(500ms) }\n";
        let rs = comp_for("pico", blink).unwrap();
        assert!(rs.contains("rt::Pin::at(0, 25).output()") && rs.contains("#[cortex_m_rt::entry]"));
        let rs = comp_for("uno", blink).unwrap();
        assert!(rs.contains("rt::Pin::at(1, 5).output()"), "{}", rs);
        assert!(rs.contains("#![feature(abi_avr_interrupt, asm_experimental_arch)]"));
        assert!(rs.contains("pub extern \"C\" fn main() -> ! {"));
        assert!(rs.contains("#[link_section = \".progmem.data\"]\nstatic LINE_MAP"));
        let rs = comp_for("esp32c3-devkitm", blink).unwrap();
        assert!(rs.contains("rt::Pin::at(0, 8).output()") && rs.contains("#[esp_hal::main]"));
        assert!(comp_for("esp32-devkitc", blink).unwrap().contains("rt::Pin::at(0, 2)"));

        let e = comp_for("uno", "import mcu from \"mcu\"\nconst p = mcu.pin(\"D1\").output()\n").unwrap_err();
        assert!(e.contains("serial console TX"), "{}", e);
        let e = comp_for("uno", "import mcu from \"mcu\"\nconst b = mcu.pin(\"D3\").inputPullDown()\n").unwrap_err();
        assert!(e.contains("no pull-down"), "{}", e);
        let e = comp_for("pico", "import mcu from \"mcu\"\nconst p = mcu.pin(\"PA5\").output()\n").unwrap_err();
        assert!(e.starts_with("t.fg:2:") && e.contains("GP15"), "{}", e);
        let e = comp_for("esp32c3-devkitm", "import mcu from \"mcu\"\nconst p = mcu.pin(\"GPIO20\").output()\n").unwrap_err();
        assert!(e.contains("console RX"), "{}", e);
        assert!(comp_for("pico", "import mcu from \"mcu\"\nconst p = mcu.pin(\"GP2\").inputPullDown()\n").is_ok());
    }

    #[test]
    fn peripherals() {
        let rs = comp(
            "import mcu from \"mcu\"\nconst led = mcu.led()\nconst p = mcu.pwm(led, { freq: 2000 })\np.duty(50)\nconst t = mcu.adc(\"temp\")\nconst a = mcu.adc(mcu.pin(\"PA0\"))\nprint(a.read(), a.millivolts(), mcu.temperature())\nconst i = mcu.i2c()\nconst b = i.writeRead(0x3C, [0, 1], 2)\nprint(b[0], len(b), i.probe(80))\nconst s = mcu.spi({ freq: 4000000, mode: 3 })\nprint(s.transfer([1, 2]))\n",
        )
        .unwrap();
        assert!(rs.contains("rt::Pwm::new(0, 5, 2, 1, 1, 2000, 3)"), "{}", rs);
        assert!(rs.contains("rt::Adc::new(18, 255, 0)") && rs.contains("rt::Adc::new(0, 0, 0)"), "{}", rs);
        assert!(rs.contains("rt::I2c::new(1, (1, 9), 4, (1, 8), 4, 100000, 8)"), "{}", rs);
        assert!(rs.contains("rt::Bytes::of(&[0u8, 1u8])") && rs.contains("g_b.get(0, 10)"), "{}", rs);
        assert!(rs.contains("rt::Spi::new(1, 5, (0, 5), (0, 7), (0, 6), 4000000, 3, 11)"), "{}", rs);
        let e = comp("import mcu from \"mcu\"\nconst p = mcu.pwm(\"PA4\")\n").unwrap_err();
        assert!(e.contains("no timer output") && e.contains("PA5"), "{}", e);
        let e = comp("import mcu from \"mcu\"\nconst p = mcu.pwm(\"PA5\")\np.duty(0.5)\n").unwrap_err();
        assert!(e.contains("pwm.duty(50)"), "{}", e);
        let e = comp("import mcu from \"mcu\"\nconst a = mcu.adc(\"PA8\")\n").unwrap_err();
        assert!(e.contains("not an analog input"), "{}", e);
        let e = comp("import mcu from \"mcu\"\nconst i = mcu.i2c({ sda: \"PB8\", scl: \"PB9\" })\n").unwrap_err();
        assert!(e.contains("not an I2C pin pair"), "{}", e);
        let e = comp("import mcu from \"mcu\"\nconst i = mcu.i2c({ speed: 1 })\n").unwrap_err();
        assert!(e.contains("no option 'speed'"), "{}", e);
        let e = comp("import mcu from \"mcu\"\nlet p = mcu.led()\nconst w = mcu.pwm(p)\n").unwrap_err();
        assert!(e.contains("known at compile time"), "{}", e);
    }

    #[test]
    fn handlers_and_bytes() {
        let rs = comp(
            "import mcu from \"mcu\"\nlet n = 0\nfn tick() { n += 1 }\nmcu.every(1s, tick)\nmcu.button().onPress(() => { n = 0 })\nmcu.pin(\"PA0\").onEdge(\"both\", tick)\nlet b = [1, 2]\nb[0] = 7\nb.push(n)\nfor x in b { print(x) }\nmcu.poll()\n",
        )
        .unwrap();
        assert!(rs.contains("rt::every(1000, 0);"), "{}", rs);
        assert!(rs.contains("rt::on_edge(rt::Pin::at(2, 13).input(1), 2, 1, true);"), "{}", rs);
        assert!(rs.contains("rt::on_edge(rt::Pin::at(0, 0), 3, 2, false);"), "{}", rs);
        assert!(rs.contains("if bits & (1 << 0) != 0 { let _ = f_tick(); }"), "{}", rs);
        assert!(rs.contains("if bits & (1 << 1) != 0 { let _ = f_handler1(); }"), "{}", rs);
        assert!(rs.contains("fn f_handler1()"), "{}", rs);
        assert!(rs.contains("pub const NHANDLERS: usize = 3;"));
        assert!(rs.contains("g_b.set(0, 7, 8);") && rs.contains("g_b.push(g_n, 9);"), "{}", rs);
        assert!(rs.contains(".as_slice().iter().map(|&v| v as i32)"), "{}", rs);
        let e = comp("import mcu from \"mcu\"\nfn h(x) { }\nmcu.every(1s, h)\n").unwrap_err();
        assert!(e.contains("no parameters"), "{}", e);
        let e = comp("import mcu from \"mcu\"\nmcu.led().onEdge(\"up\", () => { })\n").unwrap_err();
        assert!(e.contains("unknown edge"), "{}", e);
        let e = comp("const b = [1]\nb[0] = 2\n").unwrap_err();
        assert!(e.contains("constant"), "{}", e);
    }

    #[test]
    fn strings_and_consoles() {
        assert_eq!(byte_lit("a\"b\\c\u{e9}"), "b\"a\\\"b\\\\c\\xC3\\xA9\"");
        let rs = comp_for("uno", "print(\"hello\", \"x\")\n").unwrap();
        assert!(rs.contains("rt::print_p(crate::pstr!(b\"hello\")); rt::emit(b' '); rt::emit(120);"), "{}", rs);
        assert!(rs.contains("link_section = \".progmem.data\")]\nstatic SOURCE: [u8; 4] = *b\"t.fg\";"), "{}", rs);
        // the C3 SuperMini's console is its USB: GPIO20/21 are free, GPIO18/19 are not
        assert!(comp_for("esp32c3-supermini", "import mcu from \"mcu\"\nconst p = mcu.pin(\"GPIO21\").output()\n").is_ok());
        let e = comp_for("esp32c3-supermini", "import mcu from \"mcu\"\nconst p = mcu.pin(\"GPIO19\").output()\n").unwrap_err();
        assert!(e.contains("USB console"), "{}", e);
        // the Pico's console is USB by default: GP0 is free
        assert!(comp_for("pico", "import mcu from \"mcu\"\nconst p = mcu.pin(\"GP0\").output()\n").is_ok());
        let b = chips::board("pico").unwrap();
        assert!(board_rs(chips::chip(b.chip).unwrap(), b).contains("USB_CONSOLE: bool = true"));
    }

    #[test]
    fn strings() {
        let rs = comp("let s = \"ab\"\nlet n = 3\nlet t = `${s}-${n}`\nconst u: str = s + t\nif u.startsWith(\"ab\") && u != s { print(u, len(u), int(\" 42 \"), str(n)) }\nfn f(x: str): str { return x.trim() }\nprint(f(\" y \"), u.slice(1, 3), u.indexOf(\"-\"), [104, 105].text())\n").unwrap();
        assert!(rs.contains("static mut g_s: rt::Str = rt::Str::EMPTY;"), "{}", rs);
        assert!(rs.contains("g_s = rt::Str::lit(crate::pstr!(b\"ab\"), 1);"), "{}", rs);
        assert!(rs.contains("{ rt::out_lock(); let __s = rt::str_begin(3); rt::print_str(&g_s); rt::emit(45); rt::print_int(g_n); let __r = rt::str_end(__s); rt::out_unlock(); __r }"), "{}", rs);
        assert!(rs.contains("rt::Str::concat(g_s, g_t, 4)") && rs.contains("(g_u != g_s)") && rs.contains(".to_int(5)"), "{}", rs);
        assert!(rs.contains("fn f_f(mut v_x: rt::Str) -> rt::Str {"), "{}", rs);
        let rs = comp("import mcu from \"mcu\"\nconst l = mcu.serial.readLine()\nprint(l.toUpperCase())\n").unwrap();
        assert!(rs.contains("rt::read_line()") && rs.contains(".upper()"), "{}", rs);
        // the capacity is checked for literal bytes values; --text sets STR_N
        let mut b = *chips::board("nucleo-f401re").unwrap();
        b.opts.text = 100;
        assert!(board_rs(chips::chip(b.chip).unwrap(), &b).contains("STR_N: usize = 100"));
    }

    #[test]
    fn immediate_handlers_and_serial_events() {
        let src = "import mcu from \"mcu\"\nlet n = 0\nfn bump() { n += 1 }\nfn slow() { mcu.delay(1ms) }\nmcu.pin(\"PA0\").onEdge(\"falling\", () => { bump() }, { immediate: true })\nmcu.serial.onReceive(() => { print(mcu.serial.readBytes()) })\n";
        let rs = comp(src).unwrap();
        assert!(rs.contains("pub const IMMEDIATE: u32 = 0x1;") && rs.contains("rt::on_receive(1)") && rs.contains("rt::rx_bytes()"), "{}", rs);
        // a wait in (a function called by) an immediate handler is refused, with its line
        let e = comp(&format!("{}mcu.button().onPress(() => {{ bump(); slow() }}, {{ immediate: true }})\n", src)).unwrap_err();
        assert!(e.contains("t.fg:4:") && e.contains("mcu.delay cannot be used in an immediate handler") && e.contains("in 'slow'"), "{}", e);
        let e = comp("import mcu from \"mcu\"\nmcu.every(1s, () => { }, { immediate: true })\n").unwrap_err();
        assert!(e.contains("takes 2 argument"), "{}", e);
        // the ESP console is polled: onReceive cannot be immediate there
        let e = comp_for("esp32c3-devkitm", "import mcu from \"mcu\"\nmcu.serial.onReceive(() => { }, { immediate: true })\n").unwrap_err();
        assert!(e.contains("only pin events"), "{}", e);
        // temperature calibration
        let rs = comp("import mcu from \"mcu\"\nprint(mcu.temperature({ offset: -3, gain: 1020 }))\n").unwrap();
        assert!(rs.contains("rt::add(rt::div(rt::mul(rt::temperature(), 1020, 2), 1000, 2), -3, 2)"), "{}", rs);
    }

    #[test]
    fn build_options_in_board_rs() {
        let rp = chips::chip("rp2040").unwrap();
        let mut b = *chips::board("pico").unwrap();
        b.opts.clock_mhz = 12;
        b.opts.boot2 = "generic_03h";
        let rs = board_rs(rp, &b);
        assert!(rs.contains("PLL_SYS: (u32, u32, u32) = (0, 0, 0)") && rs.contains("rp2040_boot2::BOOT_LOADER_GENERIC_03H"), "{}", rs);
        b.opts.clock_mhz = 48;
        assert!(board_rs(rp, &b).contains("CLOCK_HZ: u32 = 48000000"));
        assert_eq!(chips::rp2040_pll(125), Some((125, 4, 3)));
        assert_eq!(chips::rp2040_pll(48), Some((120, 6, 5)));
        assert!(chips::rp2040_pll(134).is_none());
        let f4 = chips::chip("f401re").unwrap();
        assert!(f4.check_clock(16).is_ok() && f4.check_clock(50).is_ok() && f4.check_clock(90).is_err() && f4.check_clock(20).is_err());
        let f1 = chips::chip("f103c8").unwrap();
        assert!(f1.check_clock(8).is_ok() && f1.check_clock(72).is_ok() && f1.check_clock(36).is_ok() && f1.check_clock(70).is_err());
        assert!(chips::chip("atmega328p").unwrap().check_clock(8).is_err());
        let avr = chips::chip("atmega328p").unwrap();
        let mut o = chips::Opts::DEFAULT;
        assert_eq!(sizes(avr, &o), (32, 64, 32));
        o.tx_queue = 512;
        assert!(check_sizes(avr, &o).is_err());
        o.tx_queue = 100;
        assert!(check_sizes(f4, &o).is_err());
        o.tx_queue = 1024;
        assert!(check_sizes(f4, &o).is_ok());
    }

    #[test]
    fn display_and_touch() {
        let src = "import mcu from \"mcu\"\nconst d = mcu.display({ rotation: 1 })\nconst t = mcu.touch()\nd.fill(mcu.rgb(255, 0, 0))\nd.text(1, 2, `n=${d.width()}`, 65535, { size: 2 })\nt.onTouch(() => { d.pixel(t.x(), t.y(), 0) })\n";
        let rs = comp_for("esp32-2432s028", src).unwrap();
        assert!(rs.contains("pub type DisplayModel = mipidsi::models::ILI9341Rgb565;"), "{}", rs);
        assert!(rs.contains("pub const DISPLAY_PINS: (u8, u8, u8, u8, u8, u8) = (14, 13, 12, 15, 2, 21);"), "{}", rs);
        assert!(rs.contains("pub const TOUCH_PINS: (u8, u8, u8, u8, u8) = (25, 32, 39, 33, 36);"), "{}", rs);
        assert!(rs.contains("rt::Display::new(1, 2)") && rs.contains("rt::Touch::new(300, 3800, 250, 3750)") && rs.contains("rt::touch_poll();"), "{}", rs);
        let rs = comp_for("esp32-2432s028-2usb", "import mcu from \"mcu\"\nconst d = mcu.display()\n").unwrap();
        assert!(rs.contains("mipidsi::models::ST7789"), "{}", rs);
        // another ESP board: the pins must be given; other chips: refused
        let e = comp_for("esp32-devkitc", "import mcu from \"mcu\"\nconst d = mcu.display()\n").unwrap_err();
        assert!(e.contains("has no display of its own"), "{}", e);
        let e = comp_for("pico", "import mcu from \"mcu\"\nconst d = mcu.display()\n").unwrap_err();
        assert!(e.contains("ESP32"), "{}", e);
    }

    #[test]
    fn widgets() {
        let src = "import mcu from \"mcu\"\nconst d = mcu.display()\nconst t = mcu.touch()\nconst row = mcu.ui.panel({ x: 0, y: 30, w: 320, h: 50, dir: \"row\" })\nconst b = mcu.ui.button({ in: row, text: \"Go\", onClick: () => { print(1) } })\nconst s = mcu.ui.slider({ min: 0, max: 10, onChange: (v) => { b.setText(\"v=\", v) } })\nconst sw = mcu.ui.toggle({ text: \"On\", onChange: (on: bool) => { print(on) } })\nconst f = mcu.ui.input({ numeric: true, onSubmit: (txt) => { print(int(txt)) } })\nconst sel = mcu.ui.select({ items: \"A|B\" })\nconst dl = mcu.ui.dialog({ text: \"Sure?\", ok: \"Yes\", cancel: \"No\", onClose: (ok) => { print(ok) } })\nmcu.ui.show(0)\n";
        let rs = comp_for("esp32-2432s028", src).unwrap();
        assert!(rs.contains("pub const UI: bool = true;"), "{}", rs);
        assert!(rs.contains("rt::ui_new(rt::WOpts { kind: 13, x: 0, y: 30, w: 320, h: 50, column: false") || rs.contains("rt::ui_new(rt::WOpts { kind: 13, x: 0, y: 30, w: 320, h: 50, ..rt::WOpts::DEF })"), "{}", rs);
        assert!(rs.contains("parent: (g_row).0") && rs.contains("__w.on_click(0);"), "{}", rs);
        assert!(rs.contains("while let Some(h) = rt::ui_take_change(1) { let _ = f_handler2(rt::Widget(h).value()); }"), "{}", rs);
        assert!(rs.contains("f_handler3(rt::Widget(h).checked())") && rs.contains("f_handler4(rt::Widget(h).text())"), "{}", rs);
        assert!(rs.contains("items: b\"A|B\"") && rs.contains("ok: b\"Yes\"") && rs.contains("numeric: true"), "{}", rs);
        assert!(rs.contains("rt::ui_take_change(4)") && rs.contains("f_handler5(rt::Widget(h).checked())"), "{}", rs);
        // a program without widgets does not link them; widgets need the display and the touch first
        let rs = comp_for("esp32-2432s028", "import mcu from \"mcu\"\nconst d = mcu.display()\n").unwrap();
        assert!(rs.contains("pub const UI: bool = false;"), "{}", rs);
        let e = comp_for("esp32-2432s028", "import mcu from \"mcu\"\nconst d = mcu.display()\nconst b = mcu.ui.button({ text: \"x\" })\n").unwrap_err();
        assert!(e.contains("mcu.touch()"), "{}", e);
        let e = comp_for("esp32-2432s028", "import mcu from \"mcu\"\nconst d = mcu.display()\nconst t = mcu.touch()\nconst b = mcu.ui.knob({})\n").unwrap_err();
        assert!(e.contains("mcu.ui has no 'knob'"), "{}", e);
    }

    #[test]
    fn cores() {
        let src = "import mcu from \"mcu\"\nconst c = mcu.channel(8, \"str\")\nconst n = mcu.atomic(0)\nconst m = mcu.mutex()\nfn work() { c.send(\"hi\"); n.increment() }\nprint(mcu.spawn(work, { core: 1 }), mcu.cores(), mcu.coreId())\nprint(c.receive(), n.get())\nm.lock()\nm.unlock()\n";
        let rs = comp_for("esp32-2432s028", src).unwrap();
        assert!(rs.contains("rt::spawn_core1(f_work)") && rs.contains("pub const MULTICORE: bool = true;") && rs.contains("rt::Chan::new(8)"), "{}", rs);
        assert!(rs.contains("g_c.send(rt::Val::S(rt::Str::lit(crate::pstr!(b\"hi\"), 5)))") && rs.contains("rt::val_str(g_c.receive())") && rs.contains("g_n.add(1)"), "{}", rs);
        // single-core chips: spawn builds (returns false at run time) and cores() is 1
        let rs = comp_for("esp32c3-devkitm", src).unwrap();
        assert!(rs.contains("rt::print_int(1); rt::emit(b' '); rt::print_int((rt::core_id_hw() as i32))"), "{}", rs);
        // a plain global changed on core 1 and used by the main program is refused
        let e = comp_for("esp32-2432s028", "import mcu from \"mcu\"\nlet total = 0\nfn work() { total += 1 }\nmcu.spawn(work)\nprint(total)\n").unwrap_err();
        assert!(e.contains("'total' is changed by the second core"), "{}", e);
        // the display belongs to the main core
        let e = comp_for("esp32-2432s028", "import mcu from \"mcu\"\nconst d = mcu.display()\nfn work() { d.fill(0) }\nmcu.spawn(work)\n").unwrap_err();
        assert!(e.contains("display.fill is used on the second core"), "{}", e);
    }

    #[test]
    fn timers() {
        let rs = comp("import mcu from \"mcu\"\nlet n = 0\nconst t = mcu.timer(1ms, () => { n += 1 }, { immediate: true })\nconst s = mcu.timer(500, () => { print(n) }, { oneShot: true })\nt.cancel()\nprint(t.count(), s.running(), mcu.elapsed(0))\nmcu.delayMicros(10)\n").unwrap();
        assert!(rs.contains("rt::timer_new(rt::mul(1, 1000, 3), false, 0)") && rs.contains("rt::timer_new(500, true, 1)"), "{}", rs);
        assert!(rs.contains("pub const IMMEDIATE: u32 = 0x1;") && rs.contains("g_t.cancel()") && rs.contains("rt::delay_us(10)"), "{}", rs);
        // the alarm shares Timer1 with the Uno's D9/D10 PWM, TIM2 with the Blue Pill's PA0..PA3
        let e = comp_for("uno", "import mcu from \"mcu\"\nconst p = mcu.pwm(\"D9\")\nconst t = mcu.timer(1ms, () => { })\n").unwrap_err();
        assert!(e.contains("Timer1 (D9, D10)"), "{}", e);
        assert!(comp_for("uno", "import mcu from \"mcu\"\nconst p = mcu.pwm(\"D3\")\nconst t = mcu.timer(1ms, () => { })\n").is_ok());
        let e = comp_for("bluepill", "import mcu from \"mcu\"\nconst p = mcu.pwm(\"PA1\")\nconst t = mcu.timer(1ms, () => { })\n").unwrap_err();
        assert!(e.contains("TIM2"), "{}", e);
        // a timer handler that waits cannot be immediate
        let e = comp("import mcu from \"mcu\"\nconst t = mcu.timer(1ms, () => { mcu.delay(1ms) }, { immediate: true })\n").unwrap_err();
        assert!(e.contains("immediate handler"), "{}", e);
    }

    #[test]
    fn analog() {
        let rs = comp_for("esp32-2432s028", "import mcu from \"mcu\"\nconst a = mcu.analog(\"analog0\", { samples: 8, resolution: 10 })\na.onChange((v) => { print(v) }, { delta: 50, every: 100ms })\na.onAbove(900, () => { print(1) })\nprint(a.read(), a.millivolts(), a.bits())\n").unwrap();
        // the CYD's analog0 is the light sensor on GPIO34 (ADC1 channel 6)
        assert!(rs.contains("rt::Analog::new(rt::Adc::new(6, 0, 34), 8, 10, true)"), "{}", rs); // the LDR: the 1 V range
        assert!(rs.contains("g_a.on_change(0, 50, 100)") && rs.contains("g_a.on_above(900, 1, 50)"), "{}", rs);
        assert!(rs.contains("while let Some(h) = rt::analog_take(0) { let _ = f_handler1(rt::analog_value(h)); }"), "{}", rs);
        let rs = comp_for("uno", "import mcu from \"mcu\"\nconst a = mcu.analog(\"A0\", { reference: \"internal\" })\nprint(a.read())\n").unwrap();
        assert!(rs.contains("rt::Analog::new(rt::Adc::new(0, 2, 0), 1, 0, true)"), "{}", rs);
        let e = comp_for("pico", "import mcu from \"mcu\"\nconst a = mcu.analog(\"GP26\", { reference: \"internal\" })\n").unwrap_err();
        assert!(e.contains("fixed 3.3 V"), "{}", e);
        let e = comp_for("pico", "import mcu from \"mcu\"\nconst a = mcu.analog(\"analog9\")\n").unwrap_err();
        assert!(e.contains("analog inputs"), "{}", e);
    }

    #[test]
    fn sd_card() {
        let src = "import mcu from \"mcu\"\nconst card = mcu.sd()\nif card.mount() { print(card.size(), card.free(), card.label(), card.list(\"/\"), card.entry(0)) }\ncard.appendLine(\"/fogu/log.txt\", \"n=\", 1)\nconst f = card.open(\"/a.txt\", \"r\")\nwhile !f.eof() { print(f.readLine()) }\nf.close()\nprint(card.error(), card.rename(\"/a.txt\", \"/b.txt\"))\n";
        let rs = comp_for("esp32-2432s028", src).unwrap();
        // the CYD's slot: VSPI pins and CS GPIO5 (SPI2 through the GPIO matrix)
        assert!(rs.contains("rt::Sd::new(0, 0, (0, 18), (0, 23), (0, 19), (0, 5), 20000000)"), "{}", rs);
        assert!(rs.contains("rt::sd_stage_begin(); rt::print_p(crate::pstr!(b\"n=\")); rt::print_int(1); rt::print_p(crate::pstr!(b\"\\x0D\\x0A\")); rt::sink_end(__s); g_card.write_all(rt::Str::lit(crate::pstr!(b\"/fogu/log.txt\"), 4), true) }"), "{}", rs);
        assert!(rs.contains(".open(rt::Str::lit(crate::pstr!(b\"/a.txt\"), 5), rt::Str::lit(crate::pstr!(b\"r\"), 5))") && rs.contains("rt::sd_error()"), "{}", rs);
        // other boards need the chip select; the Uno has no RAM for it
        let e = comp_for("pico", "import mcu from \"mcu\"\nconst c = mcu.sd()\n").unwrap_err();
        assert!(e.contains("give the card's chip select"), "{}", e);
        let rs = comp_for("pico", "import mcu from \"mcu\"\nconst c = mcu.sd({ cs: \"GP5\" })\n").unwrap();
        assert!(rs.contains("rt::Sd::new(0, 1, (0, 18), (0, 19), (0, 16), (0, 5), 20000000)"), "{}", rs);
        let e = comp_for("uno", "import mcu from \"mcu\"\nconst c = mcu.sd({ cs: \"D4\" })\n").unwrap_err();
        assert!(e.contains("more RAM than the ATmega328P"), "{}", e);
    }

    #[test]
    fn networking() {
        let src = "import mcu from \"mcu\"\nconst ok = mcu.wifi.connect(\"net\", \"pw\", { timeout: 5s })\nmcu.http.serve(80, (req) => { if req.path() == \"/\" { req.html(\"<b>\", 1, \"</b>\") } else { req.text(\"no\", { status: 404 }) } })\nconst m = mcu.mqtt.connect(\"mqtt://h:1883\")\nm.subscribe(\"a/#\", (msg) => { print(msg.topic(), msg.text()) })\nm.publish(\"a/b\", \"x=\", 2, { retain: true })\nconst now = mcu.espnow.start()\nnow.onReceive((x) => { print(x.from()) })\nconst ws = mcu.websocket.listen(81, (c) => { c.send(\"echo \", c.text()) })\nconst u = mcu.net.udpBind(5000)\nu.onReceive(() => { print(u.read()) })\n";
        let rs = comp_for("esp32c3-devkitm", src).unwrap();
        assert!(rs.contains("rt::wifi_connect(rt::Str::lit(crate::pstr!(b\"net\"), 2), rt::Str::lit(crate::pstr!(b\"pw\"), 2), 5000)"), "{}", rs);
        assert!(rs.contains("fn f_handler1(mut v_req: rt::Req)"), "{}", rs);
        assert!(rs.contains("while let Some(h) = rt::net_take(0) { let _ = f_handler1(rt::Req(h)); rt::http_done(rt::Req(h)); }"), "{}", rs);
        assert!(rs.contains("rt::stage_begin(); rt::print_p(crate::pstr!(b\"<b>\")); rt::print_int(1);"), "{}", rs);
        assert!(rs.contains(".respond(404, crate::pstr!(b\"text/plain; charset=utf-8\"))"), "{}", rs);
        assert!(rs.contains(".publish(rt::Str::lit(crate::pstr!(b\"a/b\"), 6), true)") && rs.contains("rt::espnow_take(2)"), "{}", rs);
        assert!(rs.contains("rt::net_poll();"), "{}", rs);
        // network calls are not allowed in immediate handlers, nor off the ESP chips
        let e = comp_for("esp32c3-devkitm", "import mcu from \"mcu\"\nfn f() { print(mcu.wifi.connected()) }\nmcu.button().onPress(f, { immediate: true })\n").unwrap_err();
        assert!(e.contains("mcu.wifi.connected cannot be used in an immediate handler"), "{}", e);
        let e = comp_for("uno", "import mcu from \"mcu\"\nprint(mcu.wifi.connected())\n").unwrap_err();
        assert!(e.contains("needs a board with Wi-Fi"), "{}", e);
        let e = comp_for("esp32c3-devkitm", "import mcu from \"mcu\"\nmcu.http.serve(80, (a, b) => { })\n").unwrap_err();
        assert!(e.contains("one parameter"), "{}", e);
    }

    /// Compiles `src` with modules given in memory: (import path, source).
    fn comp_mods(src: &str, mods: &[(&str, &str)]) -> Result<String, String> {
        let board = chips::board("nucleo-f401re").unwrap();
        let chip = chips::chip(board.chip).unwrap();
        let loader = |path: &str, _from: &str| -> Result<ModuleSource, String> {
            let p = path.trim_start_matches("./").trim_end_matches(".fg");
            match mods.iter().find(|(n, _)| *n == p) {
                Some((n, text)) => Ok(ModuleSource { key: format!("{}.fg", n), name: format!("{}.fg", n), text: text.to_string() }),
                None => Err(format!("no module \"{}\"", path)),
            }
        };
        compile_with(src, "t.fg", "t.fg", chip, board, &loader).map(|o| o.main_rs)
    }

    #[test]
    fn modules_are_imported_with_their_own_names() {
        let sensor = "import mcu from \"mcu\"\nexport const ADDRESS = 0x40\nconst REG = 0x10 | 1\nlet bus: i2c = nil\nexport let last = 0\nfn scale(x: int): int { return x * 2 + REG }\nexport fn begin(b: i2c): bool {\n  bus = b\n  return bus.probe(ADDRESS)\n}\nexport fn read(): int {\n  last = scale(bus.writeRead(ADDRESS, [REG], 1)[0])\n  return last\n}\n";
        let rs = comp_mods(
            "import mcu from \"mcu\"\nimport sensor from \"./sensor.fg\"\nconst bus = mcu.i2c()\nlet last = 5\nfn read(): int { return 7 }\nprint(sensor.begin(bus), sensor.read(), sensor.last, sensor.ADDRESS, read(), last)\n",
            &[("sensor", sensor)],
        )
        .unwrap();
        // the module's functions and variables carry its prefix; the program's keep theirs
        assert!(rs.contains("fn f_1sensor_begin(mut v_b: rt::I2c) -> bool {") && rs.contains("fn f_1sensor_read() -> i32 {") && rs.contains("fn f_read() -> i32 {"), "{}", rs);
        assert!(rs.contains("static mut g_1sensor_bus: rt::I2c = rt::I2c::NONE;") && rs.contains("static mut g_1sensor_last: i32 = 0;") && rs.contains("static mut g_last: i32 = 0;"), "{}", rs);
        // a module's literal constants are compile-time constants: no variable
        assert!(!rs.contains("ADDRESS") && !rs.contains("REG"), "{}", rs);
        assert!(rs.contains("g_1sensor_bus.write(64, rt::Bytes::EMPTY") && rs.contains("rt::byte(17,"), "{}", rs);
        assert!(rs.contains("rt::print_bool(f_1sensor_begin(g_bus)); rt::emit(b' '); rt::print_int(f_1sensor_read()); rt::emit(b' '); rt::print_int(g_1sensor_last); rt::emit(b' '); rt::print_int(64); rt::emit(b' '); rt::print_int(f_read()); rt::emit(b' '); rt::print_int(g_last);"), "{}", rs);
        // the module's top-level code runs before the program's
        let init = rs.find("g_1sensor_last = 0;").unwrap();
        assert!(init < rs.find("g_bus = rt::I2c::new(").unwrap(), "{}", rs);
        // run-time errors name the module's file: its lines follow the program's 7
        assert!(rs.contains("if line > 7 { return (crate::pstr!(b\"sensor.fg\"), line - 7); }"), "{}", rs);
        assert!(rs.contains("rt::mul(v_x, 2, 13)"), "line 6 of the module is line 13 of the program: {}", rs);
        // import { f, N as M }: the names themselves
        let rs = comp_mods("import { read as sample, ADDRESS } from \"./sensor\"\nprint(sample(), ADDRESS)\n", &[("sensor", sensor)]).unwrap();
        assert!(rs.contains("rt::print_int(f_1sensor_read()); rt::emit(b' '); rt::print_int(64);"), "{}", rs);
        // a function of a module as an event handler
        let rs = comp_mods("import mcu from \"mcu\"\nimport m from \"./m\"\nmcu.every(1s, m.tick)\n", &[("m", "export let n = 0\nexport fn tick() { n += 1 }\n")]).unwrap();
        assert!(rs.contains("if bits & (1 << 0) != 0 { let _ = f_1m_tick(); }"), "{}", rs);
    }

    #[test]
    fn two_modules_cannot_clash() {
        // both declare read(), a variable `value` and a private helper(); the program has its own too
        let a = "export let value = 1\nfn helper(): int { return 10 }\nexport fn read(): int { return helper() + value }\n";
        let b = "export let value = 2\nfn helper(): int { return 20 }\nexport fn read(): int { return helper() + value }\n";
        let rs = comp_mods(
            "import a from \"./a\"\nimport b from \"./b\"\nlet value = 3\nfn helper(): int { return 30 }\nfn read(): int { return helper() + value }\nprint(a.read(), b.read(), read(), a.value, b.value)\n",
            &[("a", a), ("b", b)],
        )
        .unwrap();
        for name in ["fn f_1a_read()", "fn f_2b_read()", "fn f_read()", "fn f_1a_helper()", "fn f_2b_helper()", "fn f_helper()", "static mut g_1a_value", "static mut g_2b_value", "static mut g_value"] {
            assert_eq!(rs.matches(name).count(), 1, "{}: {}", name, rs);
        }
        assert!(rs.contains("return rt::add(f_2b_helper(), g_2b_value, "), "{}", rs);
        // a program name that looks like a mangled one is still another Rust name
        let rs = comp_mods("import a from \"./a\"\nfn a_read(): int { return 1 }\nprint(a.read(), a_read())\n", &[("a", a)]).unwrap();
        assert!(rs.contains("fn f_1a_read()") && rs.contains("fn f_a_read()"), "{}", rs);
        // the same alias twice, a name taken by the program
        let e = comp_mods("import a from \"./a\"\nimport a from \"./b\"\n", &[("a", a), ("b", b)]).unwrap_err();
        assert!(e.contains("t.fg:2:") && e.contains("already the name of an imported module"), "{}", e);
        let e = comp_mods("import { read } from \"./a\"\nimport { read } from \"./b\"\n", &[("a", a), ("b", b)]).unwrap_err();
        assert!(e.contains("t.fg:2:") && e.contains("'read' is already declared here"), "{}", e);
        let e = comp_mods("fn read(): int { return 1 }\nimport { read } from \"./a\"\n", &[("a", a)]).unwrap_err();
        assert!(e.contains("'read' is already declared here"), "{}", e);
        let rs = comp_mods("import { read as readA } from \"./a\"\nimport { read as readB } from \"./b\"\nprint(readA(), readB())\n", &[("a", a), ("b", b)]).unwrap();
        assert!(rs.contains("rt::print_int(f_1a_read()); rt::emit(b' '); rt::print_int(f_2b_read());"), "{}", rs);
    }

    #[test]
    fn an_unused_module_adds_no_code_to_main() {
        let m = "import mcu from \"mcu\"\nexport const N = 4\nconst FONT = mcu.table([1, 2, 3])\nexport fn f(x: int): int { return x + N + FONT[0] }\n";
        let with = comp_mods("import m from \"./m\"\nprint(1)\n", &[("m", m)]).unwrap();
        let without = comp("print(1)\n").unwrap();
        let body = |rs: &str| {
            let a = rs.find("rt::init();").unwrap();
            rs[a..rs.find("rt::finish()").unwrap()].replace(", 2)", ", 1)")
        };
        // nothing of the module runs: no globals, no start-up code (its function is a private
        // Rust fn nobody calls, which rustc drops: see the README for the measured sizes)
        assert_eq!(body(&with), body(&without).replace("print_int(1)", "print_int(1)"), "{}", with);
        assert!(!with.contains("static mut g_1m"), "{}", with);
        // its unused function is checked (see module_errors_…) but not written out
        assert!(!with.contains("f_1m_f") && !with.contains("TABLE_0.get"), "{}", with);
        // a function used only through another module function, a handler or a task is kept
        let m2 = "import mcu from \"mcu\"
fn inner(): int { return 1 }
export fn outer(): int { return inner() }
export fn tick() { }
export fn work() { }
export fn never() { }
";
        let rs = comp_mods("import mcu from \"mcu\"
import m from \"./m\"
print(m.outer())
mcu.every(1s, m.tick)
mcu.task(m.work)
", &[("m", m2)]).unwrap();
        assert!(rs.contains("fn f_1m_inner()") && rs.contains("fn f_1m_outer()") && rs.contains("fn f_1m_tick()") && rs.contains("fn f_1m_work()") && !rs.contains("f_1m_never"), "{}", rs);
    }

    #[test]
    fn module_errors_name_the_module_file_and_line() {
        // an unsupported construct in a function nobody calls
        let e = comp_mods("import m from \"./m\"\nprint(1)\n", &[("m", "export fn ok(): int { return 1 }\n\nfn unused(): int {\n  let x = 1.5\n  return 2\n}\n")]).unwrap_err();
        assert!(e.starts_with("m.fg:4: floats are not supported"), "{}", e);
        let e = comp_mods("import m from \"./m\"\n", &[("m", "export const a = 1\nconst m = { a: 1 }\n")]).unwrap_err();
        assert!(e.starts_with("m.fg:2: maps are not supported"), "{}", e);
        let e = comp_mods("import m from \"./m\"\n", &[("m", "struct P { x = 0 }\n")]).unwrap_err();
        assert!(e.starts_with("m.fg:1: structs are not supported"), "{}", e);
        let e = comp_mods("import m from \"./m\"\n", &[("m", "export struct P { x = 0 }\n")]).unwrap_err();
        assert!(e.starts_with("m.fg:1: a module exports functions, constants and variables"), "{}", e);
        // a syntax error in the module
        let e = comp_mods("import m from \"./m\"\n", &[("m", "export fn f() {\n  let x = 1 +\n}\n")]).unwrap_err();
        assert!(e.starts_with("m.fg:"), "{}", e);
        // errors after the import are still the program's
        let e = comp_mods("import m from \"./m\"\nlet y = 2.5\n", &[("m", "export fn f(): int { return 1 }\n")]).unwrap_err();
        assert!(e.starts_with("t.fg:2: floats"), "{}", e);
        // private and missing names, a variable called, a module's variable assigned from outside
        let m = "export let n = 0\nfn hidden(): int { return 1 }\nexport fn f(): int { return hidden() }\n";
        let e = comp_mods("import m from \"./m\"\nprint(m.hidden())\n", &[("m", m)]).unwrap_err();
        assert!(e.contains("t.fg:2: 'hidden' is private to the module m.fg"), "{}", e);
        let e = comp_mods("import m from \"./m\"\nprint(m.nope())\n", &[("m", m)]).unwrap_err();
        assert!(e.contains("the module m.fg has no function 'nope' (exported: f, n)"), "{}", e);
        let e = comp_mods("import m from \"./m\"\nprint(m.n())\n", &[("m", m)]).unwrap_err();
        assert!(e.contains("'m.n' is a variable, not a function"), "{}", e);
        let e = comp_mods("import m from \"./m\"\nm.n = 3\n", &[("m", m)]).unwrap_err();
        assert!(e.contains("only the module's own functions change its variables"), "{}", e);
        let e = comp_mods("import { n } from \"./m\"\n", &[("m", m)]).unwrap_err();
        assert!(e.contains("'n' is a variable of the module"), "{}", e);
        let e = comp_mods("import m from \"./nope\"\n", &[("m", m)]).unwrap_err();
        assert!(e.starts_with("t.fg:1: no module"), "{}", e);
        // export in the program itself, nil outside a handle declaration
        let e = comp("export fn f() { }\n").unwrap_err();
        assert!(e.contains("export belongs at the top level of a module"), "{}", e);
        let e = comp("let n: int = nil\n").unwrap_err();
        assert!(e.contains("nil is only the initial value of a peripheral handle"), "{}", e);
        let e = comp("let n = nil\n").unwrap_err();
        assert!(e.contains("nil is only the initial value of a peripheral handle"), "{}", e);
    }

    #[test]
    fn a_module_imports_another() {
        let bits = "export fn s16(hi: int, lo: int): int { return int16(hi << 8 | lo) }\nexport const MASK = 0xFF\n";
        let dev = "import bits from \"./bits\"\nimport mcu from \"mcu\"\nexport const WIDE = bits.MASK << 4\nexport fn value(b: bytes): int { return bits.s16(b[0], b[1]) & WIDE }\n";
        let rs = comp_mods("import dev from \"./dev\"\nimport bits from \"./bits\"\nprint(dev.value([1, 2]), bits.s16(3, 4), dev.WIDE)\n", &[("dev", dev), ("bits", bits)]).unwrap();
        // bits is loaded once (by dev, first), and both dev and the program call the same function
        assert_eq!(rs.matches("fn f_2bits_s16(").count(), 1, "{}", rs);
        assert!(rs.contains("fn f_1dev_value(mut v_b: rt::Bytes) -> i32 {") && rs.contains("(f_2bits_s16(v_b.get(0, "), "{}", rs);
        assert!(rs.contains("rt::print_int(f_2bits_s16(3, 4)); rt::emit(b' '); rt::print_int(4080);"), "a constant built from another module's constant: {}", rs);
        // the program does not see what a module imported
        let e = comp_mods("import dev from \"./dev\"\nprint(bits.s16(1, 2))\n", &[("dev", dev), ("bits", bits)]).unwrap_err();
        assert!(e.contains("t.fg:2: unknown name 'bits'"), "{}", e);
        // an error in the inner module names it
        let e = comp_mods("import dev from \"./dev\"\n", &[("dev", dev), ("bits", "export fn s16(hi: int, lo: int): int {\n  return nil\n}\n")]).unwrap_err();
        assert!(e.starts_with("bits.fg:2: nil"), "{}", e);
        // cycles
        let e = comp_mods("import a from \"./a\"\n", &[("a", "import b from \"./b\"\n"), ("b", "\nimport a from \"./a\"\n")]).unwrap_err();
        assert!(e.starts_with("b.fg:2: import cycle: a.fg"), "{}", e);
        let e = comp_mods("import a from \"./a\"\n", &[("a", "import a from \"./a\"\n")]).unwrap_err();
        assert!(e.contains("import cycle"), "{}", e);
    }

    #[test]
    fn tables_and_unset_handles() {
        let rs = comp("import mcu from \"mcu\"\nconst T = mcu.table([1, 2, 0xFF])\nlet bus: i2c = nil\nfn f(i: int): int { return T[i] + T.len() + len(T) + T.slice(1, 2)[0] }\nprint(f(1))\n").unwrap();
        assert!(rs.contains("static TABLE_0: [u8; 3] = [1,2,255];") && rs.contains("link_section = \".progmem.data\")]\nstatic TABLE_0"), "{}", rs);
        assert!(rs.contains("rt::Table::of(&TABLE_0).get(v_i, 4)") && rs.contains("rt::Table::of(&TABLE_0).slice(1, 2, 4).get(0, 4)"), "{}", rs);
        assert!(!rs.contains("g_T"), "a const table is no variable: {}", rs);
        assert!(rs.contains("static mut g_bus: rt::I2c = rt::I2c::NONE;") && rs.contains("g_bus = rt::I2c::NONE;"), "{}", rs);
        let e = comp("import mcu from \"mcu\"\nconst T = mcu.table([1, 256])\n").unwrap_err();
        assert!(e.contains("256 is not a byte"), "{}", e);
        let e = comp("import mcu from \"mcu\"\nlet n = 1\nconst T = mcu.table([n])\n").unwrap_err();
        assert!(e.contains("constant bytes"), "{}", e);
        let e = comp("import mcu from \"mcu\"\nconst T = mcu.table([1])\nT[0] = 2\n").unwrap_err();
        assert!(e.contains("not bytes"), "{}", e);
    }

    #[test]
    fn library_drivers_are_found_and_built_in() {
        // every file of drivers/ is also built into the tool, and each one compiles for every chip family
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../drivers");
        let mut names: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).filter(|n| n.ends_with(".fg")).collect();
        names.sort();
        assert!(!names.is_empty());
        for n in &names {
            let key = format!("mcu/drivers/{}", n);
            let on_disk = std::fs::read_to_string(dir.join(n)).unwrap();
            let built_in = EMBEDDED.iter().find(|(k, _)| *k == key).unwrap_or_else(|| panic!("{} is not in EMBEDDED", key)).1;
            assert_eq!(built_in, on_disk, "{}", key);
            let stem = n.trim_end_matches(".fg");
            for b in ["nucleo-f401re", "bluepill", "pico", "uno", "esp32c3-devkitm", "esp32-devkitc"] {
                let src = format!("import {} from \"mcu/drivers/{}\"\nprint(1)\n", stem, stem);
                if let Err(e) = comp_for(b, &src) {
                    panic!("{} for {}: {}", key, b, e);
                }
            }
        }
        assert_eq!(EMBEDDED.len(), names.len(), "EMBEDDED lists a driver that is not in drivers/");
        let e = comp("import x from \"mcu/drivers/nope\"\n").unwrap_err();
        assert!(e.contains("t.fg:1: the mcu library has no module \"mcu/drivers/nope\""), "{}", e);
        let e = comp("import x from \"./local\"\n").unwrap_err();
        assert!(e.contains("a relative import needs the program's folder"), "{}", e);
        assert_eq!(normalize("a/b/../c/./d.fg"), "a/c/d.fg");
        assert_eq!(normalize("./x/../../y.fg"), "./../y.fg");
    }

    #[test]
    fn board_files() {
        let b = chips::board("uno").unwrap();
        let rs = board_rs(chips::chip(b.chip).unwrap(), b);
        assert!(rs.contains("CLOCK_HZ: u32 = 16000000") && rs.contains("TX: (u8, u8) = (3, 1)"));
        let b = chips::board("esp32-devkitc").unwrap();
        let rs = board_rs(chips::chip(b.chip).unwrap(), b);
        assert!(rs.contains("GPIO: u32 = 0x3FF44000") && rs.contains("INPUT_ONLY_FROM: u8 = 34"));
        let b = chips::board("nucleo-f401re").unwrap();
        let rs = board_rs(chips::chip(b.chip).unwrap(), b);
        assert!(rs.contains("F4: bool = true") && rs.contains("USART: u32 = 0x40004400") && rs.contains("AF: u32 = 7"));
        assert!(rs.contains("CLOCK_HZ: u32 = 84000000") && rs.contains("HSE_HZ: u32 = 8000000") && rs.contains("HSE_BYPASS: bool = true"));
        assert!(rs.contains("USART_IRQ: u16 = 38"));
        let b = chips::board("blackpill-f411").unwrap();
        assert!(board_rs(chips::chip(b.chip).unwrap(), b).contains("CLOCK_HZ: u32 = 100000000"));
    }
}
