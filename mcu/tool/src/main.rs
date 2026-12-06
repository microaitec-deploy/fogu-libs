//! fogu-mcu: write microcontroller firmware in Fogu (STM32, Raspberry Pi
//! Pico, Arduino Uno/Nano, ESP32-C3/ESP32), build it and flash it.

mod an3155;
mod chips;
mod compiler;
mod esp;
mod firmware;
mod image;
mod mbed;
mod msd;
mod periph;
mod stk500;
mod uf2;

use chips::{Board, Chip, FlashMethod};
use image::Image;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const USAGE: &str = "\
fogu-mcu — microcontroller firmware in Fogu (STM32, Raspberry Pi Pico, Arduino Uno/Nano, ESP32-C3, ESP32)

USAGE:
  fogu-mcu ports                                  list serial ports and boot drives
  fogu-mcu boards [--platform mbed|arduino|pico|esp|stm32]
                                                  list board profiles and chips
  fogu-mcu toolchain [board|chip|all]             what each board needs to build, and whether it is installed
  fogu-mcu toolchain install <board|chip|all>     install it (rustup target / nightly + rust-src / espup)
  fogu-mcu build <app.fg> [--board B] [--chip C] [--console usb|uart] [build options] [-o out] [-v]
                                                  compile (STM32/AVR: .hex .bin; Pico: .uf2; ESP: .bin) + .elf
  fogu-mcu rust <app.fg> [--board B]              print the generated Rust
  fogu-mcu mbed <app.fg> [--board B] [-o dir] [--print]
                                                  write an Mbed OS 6 project (C++: main.cpp, fogu_mbed.h,
                                                  CMakeLists.txt, mbed_app.json) for a board of the mbed
                                                  platform; build it with mbed-tools / Mbed Studio
  fogu-mcu inspect <file.hex|.bin|.uf2|.elf> [--board B]
                                                  segments, size, vector table / image check
  fogu-mcu flash <file|app.fg> [--board B] [--port COM5] [--drive E:] [--baud N] [--no-verify]
        --port: when missing, the one USB serial port that looks like the board is used
        NUCLEO: ST-Link drive [--fill] (or --port COM5 [--go] [--mass-erase]: STM32 serial bootloader)
                                                  --fill: an image above 0x08000000 is padded with 0xFF (erases below it)
        Blue/Black Pill: --port COM5 [--go] [--unprotect]   STM32 serial bootloader (AN3155);
                                                  --unprotect: remove read/write protection first (erases the chip)
        pico: [--drive E:]                        copy the .uf2 to the RPI-RP2 drive
        uno, nano, nano-old: [--port COM5]        Arduino bootloader (STK500v1), verified
        ESP boards: [--port COM5]                 ESP ROM bootloader, 460800 baud (115200 as the fallback), verified
  fogu-mcu detect [--board B] [--port COM5]       ask the board's bootloader for the chip
  fogu-mcu monitor [--port COM3] [--seconds N] [--board B] [--send TEXT [--send-after S]]
                                                  print what the board sends (115200 8N1)
  fogu-mcu run <app.fg|file> [--board B] [--port COM3] [--drive E:]
        [--flash-port COM5] [--seconds N] [--send TEXT]   build + flash + monitor (Ctrl+C stops);
                                                  --send types TEXT (\\n = newline) after --send-after S (1 s)

Boards: nucleo-f401re (default), nucleo-f411re, nucleo-f446re, nucleo-f103rb (the mbed platform),
        bluepill, blackpill-f401, blackpill-f411,
        pico, uno, nano, nano-old, esp32c3-devkitm, esp32c3-supermini, esp32-devkitc.
--console usb|uart: where print goes on the Pico and the ESP32-C3 boards (the Pico and
        the C3 SuperMini default to usb: the chip's own USB port).
Build options (build, rust, run, flash app.fg):
  --clock MHz        core clock: STM32F4 16 (HSI, no PLL) or 25..84/100; STM32F1 8 (HSI),
                     16..64 step 4, 72; RP2040 12 (crystal, no PLL) or 13..133. Default: the PLL maximum
  --boot2 NAME       RP2040 flash chip: w25q080 (Pico, default), generic_03h, is25lp080,
                     w25x10cl, at25sf128a, gd25q64cs
  --bytes N          capacity of a bytes value, 1..255 (default 64; 32 on the AVR)
  --text N           capacity of a str value, 1..255 (default 64; 32 on the AVR)
  --tx-queue N       console transmit queue, power of two (default 256; 64 on the AVR, at most 256)
  --rx-queue N       console receive queue, power of two (default 128; 32 on the AVR, at most 256)
";

struct Args {
    pos: Vec<String>,
    opts: HashMap<String, String>,
    flags: Vec<String>,
}

const FLAGS: &[&str] = &["go", "mass-erase", "fill", "unprotect", "v", "verbose", "no-verify", "help", "h", "print"];

fn parse_args(raw: &[String]) -> Result<Args, String> {
    let mut a = Args { pos: vec![], opts: HashMap::new(), flags: vec![] };
    let mut i = 0;
    while i < raw.len() {
        let s = &raw[i];
        if let Some(k) = s.strip_prefix("--").or_else(|| s.strip_prefix('-').filter(|k| k.len() == 1)) {
            let (k, inline) = match k.split_once('=') {
                Some((k, v)) => (k.to_string(), Some(v.to_string())),
                None => (k.to_string(), None),
            };
            if FLAGS.contains(&k.as_str()) {
                a.flags.push(k);
            } else if let Some(v) = inline {
                a.opts.insert(k, v);
            } else {
                i += 1;
                let v = raw.get(i).ok_or_else(|| format!("--{} needs a value", k))?;
                a.opts.insert(k, v.clone());
            }
        } else {
            a.pos.push(s.clone());
        }
        i += 1;
    }
    Ok(a)
}

impl Args {
    fn opt(&self, k: &str) -> Option<&str> {
        self.opts.get(k).map(|s| s.as_str())
    }
    fn flag(&self, k: &str) -> bool {
        self.flags.iter().any(|f| f == k)
    }
    fn file(&self, what: &str) -> Result<PathBuf, String> {
        self.pos.get(1).map(PathBuf::from).ok_or_else(|| format!("missing {}\n\n{}", what, USAGE))
    }
    fn seconds(&self) -> Result<Option<f64>, String> {
        self.opt("seconds").map(|s| s.parse::<f64>().map_err(|_| "--seconds needs a number".to_string())).transpose()
    }
}

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let code = match run(&raw) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {}", e);
            1
        }
    };
    std::process::exit(code);
}

fn run(raw: &[String]) -> Result<(), String> {
    let a = parse_args(raw)?;
    if a.flag("help") || a.flag("h") || a.pos.is_empty() {
        print!("{}", USAGE);
        return Ok(());
    }
    match a.pos[0].as_str() {
        "ports" => cmd_ports(),
        "boards" => cmd_boards(&a),
        "toolchain" | "toolchains" => cmd_toolchain(&a),
        "build" => cmd_build(&a).map(|_| ()),
        "rust" => cmd_rust(&a),
        "mbed" => cmd_mbed(&a),
        "inspect" => cmd_inspect(&a),
        "detect" => cmd_detect(&a),
        "flash" => cmd_flash(&a),
        "monitor" => {
            let (_, board) = target(&a)?;
            let port = console_port(&a, board)?;
            monitor(&port, a.seconds()?, None, board, send_opt(&a)?)
        }
        "run" => cmd_run(&a),
        "help" => {
            print!("{}", USAGE);
            Ok(())
        }
        other => Err(format!("unknown command '{}'\n\n{}", other, USAGE)),
    }
}

// ---- board / chip selection -------------------------------------------------

fn target(a: &Args) -> Result<(&'static Chip, &'static Board), String> {
    let chip_arg = a.opt("chip");
    let board = match (a.opt("board"), chip_arg) {
        (Some(b), _) => chips::board(b).ok_or_else(|| format!("unknown board '{}' (see: fogu mcu boards)", b))?,
        (None, Some(c)) => {
            let chip = chips::chip(c).ok_or_else(|| format!("unknown chip '{}' (see: fogu mcu boards)", c))?;
            chips::BOARDS
                .iter()
                .find(|b| b.chip == chip.name)
                .or_else(|| chips::BOARDS.iter().find(|b| chips::chip(b.chip).unwrap().family == chip.family))
                .unwrap()
        }
        (None, None) => chips::board(chips::DEFAULT_BOARD).unwrap(),
    };
    let chip = match chip_arg {
        Some(c) => chips::chip(c).ok_or_else(|| format!("unknown chip '{}' (see: fogu mcu boards)", c))?,
        None => chips::chip(board.chip).unwrap(),
    };
    let board_family = chips::chip(board.chip).unwrap().family;
    if board_family != chip.family && !(board_family.is_stm32() && chip.family.is_stm32()) {
        return Err(format!("the {} is not a chip of the {} board", chip.display_name(), board.name));
    }
    let opts = build_opts(a, chip)?;
    let board: &'static Board = if opts != board.opts {
        let mut b = *board;
        b.opts = opts;
        Box::leak(Box::new(b))
    } else {
        board
    };
    if let Some(c) = a.opt("console") {
        let console = chips::Console::parse(c).ok_or_else(|| format!("--console is usb or uart (got '{}')", c))?;
        if console != board.console {
            if console == chips::Console::Usb && !board.usb_console_possible() {
                return Err(format!(
                    "the {} has no USB console in this runtime (only the Pico and the ESP32-C3 boards): its console is the UART",
                    board.name
                ));
            }
            let mut b = *board;
            b.console = console;
            return Ok((chip, Box::leak(Box::new(b))));
        }
    }
    Ok((chip, board))
}

/// `--clock`, `--boot2`, `--bytes`, `--tx-queue`, `--rx-queue`.
fn build_opts(a: &Args, chip: &Chip) -> Result<chips::Opts, String> {
    let mut o = chips::Opts::DEFAULT;
    let num = |k: &str| -> Result<u32, String> {
        match a.opt(k) {
            Some(v) => v.trim_end_matches("MHz").trim_end_matches("mhz").parse::<u32>().map_err(|_| format!("--{} needs a number (got '{}')", k, v)),
            None => Ok(0),
        }
    };
    o.clock_mhz = num("clock")?;
    if o.clock_mhz != 0 {
        chip.check_clock(o.clock_mhz)?;
    }
    if let Some(b) = a.opt("boot2") {
        if chip.family != chips::Family::Rp2040 {
            return Err("--boot2 is for the RP2040 (Pico and other RP2040 boards)".into());
        }
        let b = b.to_ascii_lowercase();
        let found = chips::BOOT2.iter().find(|x| x.0 == b).ok_or_else(|| {
            format!(
                "unknown --boot2 '{}'; one of:\n{}",
                b,
                chips::BOOT2.iter().map(|x| format!("  {:<12} {}", x.0, x.2)).collect::<Vec<_>>().join("\n")
            )
        })?;
        o.boot2 = found.0;
    }
    o.bytes = num("bytes")?;
    o.text = num("text")?;
    o.tx_queue = num("tx-queue")?;
    o.rx_queue = num("rx-queue")?;
    compiler::check_sizes(chip, &o)?;
    Ok(o)
}

/// The chips named by a board, a chip or "all" (each chip family once).
fn chips_of(what: &str) -> Result<Vec<&'static Chip>, String> {
    let mut out: Vec<&'static Chip> = Vec::new();
    let mut add = |c: &'static Chip| {
        if !out.iter().any(|o| o.target() == c.target() && o.toolchain() == c.toolchain()) {
            out.push(c);
        }
    };
    if what == "all" {
        chips::CHIPS.iter().for_each(&mut add);
    } else if let Some(b) = chips::board(what) {
        add(chips::chip(b.chip).ok_or("unknown chip")?);
    } else if let Some(c) = chips::chip(what) {
        add(c);
    } else {
        return Err(format!("unknown board or chip '{}' (see: fogu mcu boards)", what));
    }
    Ok(out)
}

/// `toolchain [board|chip|all]`: what each needs and whether it is installed;
/// `toolchain install <board|chip|all>`: installs what is missing.
fn cmd_toolchain(a: &Args) -> Result<(), String> {
    let install = a.pos.get(1).map(|s| s.as_str()) == Some("install");
    let what = a.pos.get(if install { 2 } else { 1 }).map(|s| s.as_str()).or(a.opt("board")).unwrap_or(if install { "" } else { "all" });
    if what.is_empty() {
        return Err("which one? fogu mcu toolchain install <board|chip|all>   (see: fogu mcu boards)".into());
    }
    let chips = chips_of(what)?;
    let boards_of = |c: &Chip| -> String {
        let names: Vec<&str> = chips::BOARDS
            .iter()
            .filter(|b| chips::chip(b.chip).is_some_and(|x| x.target() == c.target()))
            .map(|b| b.name)
            .collect();
        names.join(", ")
    };
    let mut failed = 0;
    for c in chips {
        let needs = match c.toolchain() {
            Some(t) => format!("target {} (toolchain {})", c.target(), t),
            None => format!("target {}", c.target()),
        };
        if install {
            println!("{}: {}", boards_of(c), needs);
            match firmware::install_toolchain(c) {
                Ok(()) => println!("  ready"),
                Err(e) => {
                    failed += 1;
                    println!("  failed: {}", e);
                }
            }
            continue;
        }
        match firmware::toolchain_status(c) {
            Ok(()) => println!("  ready     {:<52} {}", needs, boards_of(c)),
            Err(e) => {
                println!("  missing   {:<52} {}", needs, boards_of(c));
                println!("            {}", e);
                println!("            install: fogu mcu toolchain install {}", c.name);
            }
        }
    }
    if failed > 0 {
        return Err(format!("{} toolchain(s) could not be installed", failed));
    }
    Ok(())
}

fn cmd_boards(a: &Args) -> Result<(), String> {
    let platform = a.opt("platform");
    if let Some(p) = platform {
        if !chips::PLATFORMS.iter().any(|(n, _)| *n == p) {
            let names: Vec<&str> = chips::PLATFORMS.iter().map(|(n, _)| *n).collect();
            return Err(format!("unknown platform '{}' ({})", p, names.join(", ")));
        }
    }
    println!("Platforms:");
    for (name, what) in chips::PLATFORMS {
        if platform.is_none_or(|p| p == *name) {
            let n = chips::BOARDS.iter().filter(|b| b.platform() == *name).count();
            println!("  {:<8} {} board(s) — {}", name, n, what);
        }
    }
    println!("Boards:");
    for b in chips::BOARDS {
        if platform.is_some_and(|p| p != b.platform()) {
            continue;
        }
        let chip = chips::chip(b.chip).unwrap();
        let console = if b.console == chips::Console::Usb {
            "USB (--console uart)".to_string()
        } else if b.usart > 0 {
            format!("USART{} {}/{}", b.usart, b.tx, b.rx)
        } else {
            format!("UART {}/{}", b.tx, b.rx)
        };
        let led = format!("{}{}", b.led, if b.led_active_low { " (low)" } else { "" });
        println!(
            "  {:<16} {:<11} LED {:<11} button {:<6} console {:<19} flash: {}",
            b.name,
            chip.display_name(),
            led,
            if b.button.is_empty() { "-" } else { b.button },
            console,
            b.flash.describe()
        );
        println!("                   {}", b.note);
    }
    println!("Chips:");
    for c in chips::CHIPS {
        println!(
            "  {:<10} {:<8} {:>5} KB flash, {:>3} KB RAM, {:<28} {} MHz ({}){}",
            c.name,
            format!("{:?}", c.family),
            c.flash_kb,
            c.ram_kb,
            c.target(),
            c.clock_hz() / 1_000_000,
            c.clock_note(),
            c.toolchain().map(|t| format!(", toolchain {}", t)).unwrap_or_default()
        );
    }
    Ok(())
}

// ---- build ------------------------------------------------------------------

fn cmd_rust(a: &Args) -> Result<(), String> {
    let src = a.file("a .fg file")?;
    let (chip, board) = target(a)?;
    let text = std::fs::read_to_string(&src).map_err(|e| format!("{}: {}", src.display(), e))?;
    let name = src.file_name().unwrap().to_string_lossy().to_string();
    let out = compiler::compile_at(&text, &name, Some(src.parent().unwrap_or(Path::new(""))), chip, board)?;
    print!("{}", out.main_rs);
    Ok(())
}

/// `mbed app.fg [--board B] [-o dir] [--print]`: an Mbed OS 6 project (C++)
/// for a board of the mbed platform, to be built with Mbed's own tools.
fn cmd_mbed(a: &Args) -> Result<(), String> {
    let src = a.file("a .fg file")?;
    let (_, board) = target(a)?;
    let text = std::fs::read_to_string(&src).map_err(|e| format!("{}: {}", src.display(), e))?;
    let name = src.file_name().unwrap().to_string_lossy().to_string();
    let project = mbed::compile(&text, &name, board)?;
    if a.flag("print") {
        print!("{}", project.main_cpp);
        return Ok(());
    }
    let dir = a.opt("o").or(a.opt("out")).map(PathBuf::from).unwrap_or_else(|| {
        let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "app".into());
        src.with_file_name(format!("{}-mbed", stem))
    });
    let files = mbed::write_project(&dir, &project, &name)?;
    println!(
        "wrote the Mbed OS project {} for {} ({}): {} handler(s), {} watched pin(s)",
        dir.display(),
        board.name,
        project.target,
        project.handlers,
        project.gestures
    );
    println!("  files: {}", files.join(", "));
    println!("  build: cd {} && mbed-tools deploy && mbed-tools compile -m {} -t GCC_ARM --flash --sterm", dir.display(), project.target);
    println!("  (this tool does not compile it: Mbed OS needs the Arm GNU toolchain; `fogu mcu build` needs neither)");
    Ok(())
}

fn cmd_build(a: &Args) -> Result<PathBuf, String> {
    let src = a.file("a .fg file")?;
    let (chip, board) = target(a)?;
    let out = a.opt("o").or(a.opt("out")).map(PathBuf::from).unwrap_or_else(|| src.with_extension(""));
    build_to(&src, &out, chip, board, a.flag("v") || a.flag("verbose"))?;
    Ok(out.with_extension("hex"))
}

fn build_to(src: &Path, out: &Path, chip: &Chip, board: &Board, verbose: bool) -> Result<firmware::Built, String> {
    eprintln!("compiling {} for {} ({}, {})…", src.display(), board.name, chip.display_name(), chip.target());
    let t = Instant::now();
    let b = firmware::build(src, out, chip, board, verbose)?;
    let (flash_total, what) = if chip.family.is_esp() {
        (1024 * 1024, "of the 1 MB app partition".to_string())
    } else {
        (chip.flash_kb as usize * 1024, format!("of {} KB", chip.flash_kb))
    };
    println!(
        "built {} in {:.1}s: {} bytes of flash ({:.1}% {}), {} bytes of static RAM{}",
        b.files[0].display(),
        t.elapsed().as_secs_f64(),
        b.program_size,
        b.program_size as f64 * 100.0 / flash_total as f64,
        what,
        b.ram_used,
        if chip.family.is_esp() {
            format!(
                " (+ bootloader and partition table: {} bytes written in all)\n  code and data: {} bytes; the rest of the app image is the 64 KB alignment of its flash segments",
                b.image.size(),
                b.code_size
            )
        } else {
            String::new()
        }
    );
    println!("  {}", b.summary);
    println!("  files: {}", b.files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", "));
    Ok(b)
}

fn load_image(path: &Path, a: &Args) -> Result<Image, String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let (chip, board) = target(a)?;
    match ext.as_str() {
        "hex" | "ihex" => {
            let t = std::fs::read_to_string(path).map_err(|e| format!("{}: {}", path.display(), e))?;
            image::parse_hex(&t).map_err(|e| format!("{}: {}", path.display(), e))
        }
        "bin" => {
            let addr = match a.opt("address") {
                Some(s) => u32::from_str_radix(s.trim_start_matches("0x"), 16).map_err(|_| "--address: hex number")?,
                None => chip.flash_base(),
            };
            let d = std::fs::read(path).map_err(|e| format!("{}: {}", path.display(), e))?;
            Ok(Image::from_bin(addr, d))
        }
        "uf2" => {
            let d = std::fs::read(path).map_err(|e| format!("{}: {}", path.display(), e))?;
            uf2::to_image(&d).map_err(|e| format!("{}: {}", path.display(), e))
        }
        "elf" | "" => {
            let d = std::fs::read(path).map_err(|e| format!("{}: {}", path.display(), e))?;
            if chip.family.is_esp() {
                Ok(esp::image_from_elf(&d, chip)?.0)
            } else {
                image::from_elf(&d)
            }
        }
        "fg" => Ok(build_to(path, &path.with_extension(""), chip, board, false)?.image),
        other => Err(format!("unknown file type '.{}' (use .fg, .hex, .bin, .uf2 or .elf)", other)),
    }
}

fn cmd_inspect(a: &Args) -> Result<(), String> {
    let path = a.file("a .hex/.bin/.uf2/.elf file")?;
    let (chip, board) = target(a)?;
    let img = load_image(&path, a)?;
    println!("{}: {} bytes in {} segment(s)", path.display(), img.size(), img.segments.len());
    for s in &img.segments {
        println!("  0x{:08X}..0x{:08X}  {} bytes", s.addr, s.addr as u64 + s.data.len() as u64, s.data.len());
    }
    if let Some(e) = img.entry {
        println!("  entry point 0x{:08X}", e);
    }
    match firmware::check(&img, chip, Some(board)) {
        Ok(summary) => println!("  OK for the {}: {}", chip.display_name(), summary),
        Err(e) => println!("  check FAILED for the {}: {}", chip.display_name(), e),
    }
    // round trip through our own HEX writer and reader
    let back = image::parse_hex(&image::to_hex(&img))?;
    println!("  Intel HEX round trip: {}", if back.segments == img.segments { "identical" } else { "DIFFERENT" });
    Ok(())
}

// ---- serial ports -------------------------------------------------------------

fn usb_kind(vid: u16) -> &'static str {
    match vid {
        0x0483 => "ST-Link virtual COM port (NUCLEO)",
        0x1A86 => "CH340 USB-serial",
        0x10C4 => "CP210x USB-serial",
        0x0403 => "FTDI USB-serial",
        0x067B => "PL2303 USB-serial",
        0x2341 | 0x2A03 => "Arduino",
        0x303A => "Espressif USB (ESP32-C3/S3 USB-Serial-JTAG)",
        0x2E8A => "Raspberry Pi (Pico: Fogu USB console, Debug Probe)",
        _ => "USB serial",
    }
}

fn cmd_ports() -> Result<(), String> {
    let ports = serialport::available_ports().map_err(|e| e.to_string())?;
    if ports.is_empty() {
        println!("no serial ports found");
    }
    for p in ports {
        match p.port_type {
            serialport::SerialPortType::UsbPort(u) => println!(
                "{:<14} {} [{:04X}:{:04X}]{}{}",
                p.port_name,
                usb_kind(u.vid),
                u.vid,
                u.pid,
                u.manufacturer.map(|m| format!(" {}", m)).unwrap_or_default(),
                u.product.map(|m| format!(" — {}", m)).unwrap_or_default()
            ),
            serialport::SerialPortType::PciPort => println!("{:<14} PCI serial", p.port_name),
            serialport::SerialPortType::BluetoothPort => println!("{:<14} Bluetooth serial", p.port_name),
            serialport::SerialPortType::Unknown => println!("{:<14} serial port", p.port_name),
        }
    }
    for (root, label) in msd::find() {
        println!("ST-Link drive  {} ({})", root.display(), label);
    }
    for (root, model) in uf2::find() {
        println!("RPI-RP2 drive  {} ({}, ready for a .uf2)", root.display(), model);
    }
    Ok(())
}

/// The console port: `--port`, else (NUCLEO) the only ST-Link VCP, else the
/// only USB serial port, else the only port.
fn console_port(a: &Args, board: &Board) -> Result<String, String> {
    if let Some(p) = a.opt("port") {
        return Ok(p.to_string());
    }
    let ports = serialport::available_ports().map_err(|e| e.to_string())?;
    let st: Vec<_> = ports
        .iter()
        .filter(|p| matches!(&p.port_type, serialport::SerialPortType::UsbPort(u) if u.vid == 0x0483))
        .collect();
    if st.len() == 1 && board.flash == FlashMethod::MassStorage {
        return Ok(st[0].port_name.clone());
    }
    if board.flash == FlashMethod::Uf2Drive && board.console == chips::Console::Usb {
        if let [p] = pico_ports().as_slice() {
            return Ok(p.clone());
        }
    }
    let usb: Vec<_> = ports.iter().filter(|p| matches!(p.port_type, serialport::SerialPortType::UsbPort(_))).collect();
    if usb.len() == 1 {
        return Ok(usb[0].port_name.clone());
    }
    if ports.len() == 1 {
        return Ok(ports[0].port_name.clone());
    }
    Err(format!(
        "pick the serial port with --port (found: {})",
        if ports.is_empty() { "none".into() } else { ports.iter().map(|p| p.port_name.clone()).collect::<Vec<_>>().join(", ") }
    ))
}

/// USB serial ports as (name, vid, pid).
fn usb_ports() -> Vec<(String, u16, u16)> {
    serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| match p.port_type {
            serialport::SerialPortType::UsbPort(u) => Some((p.port_name, u.vid, u.pid)),
            _ => None,
        })
        .collect()
}

/// The port to flash a board through: `--port`, else the one USB serial port
/// that looks like this board's USB bridge (an Arduino or a CH340 / FTDI /
/// CP210x adapter for the Uno; the C3's USB-Serial-JTAG or such an adapter for
/// the ESP boards; an adapter for the STM32 serial bootloader). Two candidates,
/// or none: an error that lists the ports.
fn flash_port(a: &Args, board: &Board) -> Result<String, String> {
    if let Some(p) = a.opt("port") {
        return Ok(p.to_string());
    }
    const ADAPTERS: &[u16] = &[0x1A86, 0x10C4, 0x0403, 0x067B];
    let fits = |vid: u16| match board.flash {
        FlashMethod::Stk500 { .. } => matches!(vid, 0x2341 | 0x2A03) || ADAPTERS.contains(&vid),
        FlashMethod::EspRom => vid == 0x303A || ADAPTERS.contains(&vid),
        _ => ADAPTERS.contains(&vid),
    };
    let ports = usb_ports();
    let found: Vec<_> = ports.iter().filter(|(_, vid, _)| fits(*vid)).collect();
    match found.as_slice() {
        [(name, vid, _)] => {
            eprintln!("using {} ({})", name, usb_kind(*vid));
            Ok(name.clone())
        }
        [] => Err(format!(
            "no USB serial port looks like the {}: plug it in, or pass --port (ports: {})",
            board.name,
            if ports.is_empty() { "none".to_string() } else { ports.iter().map(|(n, v, _)| format!("{} = {}", n, usb_kind(*v))).collect::<Vec<_>>().join(", ") }
        )),
        many => Err(format!(
            "several ports could be the {}: pass --port ({})",
            board.name,
            many.iter().map(|(n, v, _)| format!("{} = {}", n, usb_kind(*v))).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// Opens a serial port, trying again for about 3 s when another program holds
/// it (a serial monitor that is just closing), with a clear message after that.
fn open_retry(b: serialport::SerialPortBuilder, port: &str) -> Result<Box<dyn serialport::SerialPort>, String> {
    let mut last = String::new();
    for attempt in 0..6 {
        match b.clone().open() {
            Ok(p) => return Ok(p),
            Err(e) => {
                last = e.to_string();
                // a port that is listed but cannot be opened is held by another
                // program (the OS message depends on the language: not matched)
                let listed = serialport::available_ports().map(|v| v.iter().any(|p| p.port_name.eq_ignore_ascii_case(port))).unwrap_or(false);
                if !listed {
                    break;
                }
                if attempt == 0 {
                    eprintln!("{} is in use (another program? a monitor?): waiting for it…", port);
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
    Err(format!("cannot open {}: {} — close the program using it (a serial monitor, the Arduino IDE) or pass another --port", port, last))
}

fn open_bootloader(port: &str, a: &Args) -> Result<an3155::Bootloader<Box<dyn serialport::SerialPort>>, String> {
    let baud: u32 = a.opt("baud").unwrap_or("115200").parse().map_err(|_| "--baud: number")?;
    let b = serialport::new(port, baud)
        .data_bits(serialport::DataBits::Eight)
        .parity(serialport::Parity::Even)
        .stop_bits(serialport::StopBits::One)
        .flow_control(serialport::FlowControl::None)
        .timeout(Duration::from_millis(20));
    let p = open_retry(b, port)?;
    let _ = p.clear(serialport::ClearBuffer::All);
    Ok(an3155::Bootloader::new(p))
}

const BOOT_HELP: &str = "\
To enter the STM32 serial bootloader: set BOOT0 = 1 (jumper/pin to 3.3 V), press RESET,
then run the command again. Afterwards put BOOT0 = 0 and press RESET to run the program.
(The bootloader listens on USART1 PA9/PA10; on a NUCLEO the ST-Link virtual COM port is
on USART2 PA2/PA3, which the bootloader does not use: flash a NUCLEO through its drive.)";

struct Connected {
    bl: an3155::Bootloader<Box<dyn serialport::SerialPort>>,
    info: an3155::BootInfo,
    pid: u16,
}

fn connect(port: &str, a: &Args) -> Result<Connected, String> {
    let mut bl = open_bootloader(port, a)?;
    eprintln!("connecting to the STM32 bootloader on {} (8E1)…", port);
    // three attempts of one second: never loop forever on a board that is not listening
    bl.sync(3, Duration::from_secs(1)).map_err(|e| format!("{}\n\n{}", e, BOOT_HELP))?;
    let info = bl.get().map_err(|e| e.to_string())?;
    let pid = bl.get_id().map_err(|e| e.to_string())?;
    Ok(Connected { bl, info, pid })
}

fn cmd_detect(a: &Args) -> Result<(), String> {
    let (chip, board) = target(a)?;
    match board.flash {
        FlashMethod::Uf2Drive => {
            let found = uf2::find();
            if found.is_empty() {
                return Err(uf2::resolve(a.opt("drive")).unwrap_err());
            }
            for (root, model) in found {
                println!("RPI-RP2 drive {} ({})", root.display(), model);
                if let Ok(t) = std::fs::read_to_string(root.join("INFO_UF2.TXT")) {
                    for l in t.lines() {
                        println!("  {}", l);
                    }
                }
            }
            Ok(())
        }
        FlashMethod::Stk500 { .. } => {
            let port = flash_port(a, board)?;
            let (mut p, _) = avr_connect(&port, board, a)?;
            let sig = p.signature().map_err(|e| e.to_string())?;
            let (major, minor) = p.version().map_err(|e| e.to_string())?;
            println!("bootloader version {}.{}", major, minor);
            println!(
                "signature {:02X} {:02X} {:02X}: {}",
                sig[0],
                sig[1],
                sig[2],
                if sig == stk500::SIG_ATMEGA328P { "ATmega328P" } else { "not an ATmega328P" }
            );
            let _ = p.leave();
            Ok(())
        }
        FlashMethod::EspRom => {
            let port = flash_port(a, board)?;
            esp::detect(&port, chip)
        }
        FlashMethod::MassStorage | FlashMethod::SerialBootloader => {
            let port = flash_port(a, board)?;
            let mut c = connect(&port, a)?;
            let id = chips::chip_id(c.pid);
            println!("bootloader version {}", c.info.version_str());
            println!(
                "commands: {}",
                c.info.commands.iter().map(|x| format!("0x{:02X}", x)).collect::<Vec<_>>().join(" ")
            );
            println!("chip ID 0x{:03X}: {}", c.pid, id.map(|i| i.name).unwrap_or("unknown (not in the table)"));
            if let Some(reg) = id.and_then(|i| i.flash_size_reg) {
                match c.bl.read_memory(reg, 2) {
                    Ok(b) => println!("flash size: {} KB", u16::from_le_bytes([b[0], b[1]])),
                    Err(e) => println!("flash size: unknown ({})", e),
                }
            }
            Ok(())
        }
    }
}

// ---- flashing -----------------------------------------------------------------

fn cmd_flash(a: &Args) -> Result<(), String> {
    let path = a.file("a .hex/.bin/.uf2/.elf/.fg file")?;
    let (chip, board) = target(a)?;
    let img = load_image(&path, a)?;
    match board.flash {
        FlashMethod::Uf2Drive => flash_uf2(&path, &img, chip, a),
        FlashMethod::Stk500 { .. } => {
            let port = flash_port(a, board)?;
            flash_avr(&port, &img, chip, board, a).map(|_| ())
        }
        FlashMethod::EspRom => {
            let port = flash_port(a, board)?;
            esp_flash(&port, &img, chip, a)
        }
        FlashMethod::MassStorage | FlashMethod::SerialBootloader => {
            let serial = a.opt("port").is_some() || a.opt("method") == Some("serial") || (board.flash == FlashMethod::SerialBootloader && a.opt("drive").is_none());
            if serial {
                let port = flash_port(a, board)?;
                flash_serial(&port, &img, a, a.flag("go"))
            } else {
                flash_msd(&path, &img, chip, a)
            }
        }
    }
}

fn flash_msd(path: &Path, img: &Image, chip: &Chip, a: &Args) -> Result<(), String> {
    // the drive takes a raw .bin and writes it from 0x08000000 (this ST-Link
    // firmware ignores .hex files): convert whatever was given
    let filled;
    let img = match img.start().filter(|&s| s != chips::FLASH_BASE) {
        Some(start) if start > chips::FLASH_BASE && a.flag("fill") => {
            // --fill: pad from the start of flash with 0xFF, which ERASES what
            // was below `start` (e.g. a bootloader): the drive cannot skip it
            eprintln!(
                "--fill: padding 0x{:08X}..0x{:08X} with 0xFF ({} bytes): what was there is erased",
                chips::FLASH_BASE,
                start,
                start - chips::FLASH_BASE
            );
            let mut bin = vec![0xFF; (start - chips::FLASH_BASE) as usize];
            bin.extend(img.to_bin());
            filled = Image::from_bin(chips::FLASH_BASE, bin);
            &filled
        }
        Some(start) => {
            return Err(format!(
                "{} starts at 0x{:08X}, but the ST-Link drive always writes from 0x{:08X}.\n\
                 Flash it through the STM32 serial bootloader (--port), which writes only the image's own pages,\n\
                 or add --fill to pad the gap with 0xFF (this ERASES 0x{:08X}..0x{:08X}, e.g. a bootloader there).",
                path.display(),
                start,
                chips::FLASH_BASE,
                chips::FLASH_BASE,
                start
            ));
        }
        None => img,
    };
    let start = img.start().unwrap_or(chips::FLASH_BASE);
    if start == chips::FLASH_BASE && img.word(chips::FLASH_BASE).is_some_and(|w| w == 0xFFFF_FFFF) {
        // padded image: the vector table is elsewhere, only check the size
        if img.end().unwrap_or(0) > chips::FLASH_BASE + chip.flash_kb * 1024 {
            return Err(format!("the image does not fit in {} KB of flash", chip.flash_kb));
        }
    } else {
        firmware::check(img, chip, None)?;
    }
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if ext != "bin" && ext != "fg" {
        eprintln!("converting {} to a raw .bin from 0x{:08X} for the ST-Link drive", path.display(), chips::FLASH_BASE);
    }
    let drive = msd::resolve(a.opt("drive"))?;
    let name = path.with_extension("bin").file_name().unwrap().to_string_lossy().to_uppercase();
    let bin = img.to_bin();
    eprintln!("copying {} ({} bytes) to the ST-Link drive {}…", name, bin.len(), drive.display());
    let t = Instant::now();
    msd::flash(&drive, &name, &bin)?;
    println!("flashed through {} in {:.1}s; the board has been reset and is running", drive.display(), t.elapsed().as_secs_f64());
    Ok(())
}

/// Serial ports of a Pico running a Fogu program with the USB console.
fn pico_ports() -> Vec<String> {
    serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| matches!(&p.port_type, serialport::SerialPortType::UsbPort(u) if u.vid == 0x2E8A && u.pid == 0x000A))
        .map(|p| p.port_name)
        .collect()
}

/// No RPI-RP2 drive yet: ask a running Fogu program (USB console) to reboot
/// into BOOTSEL by opening its port at 1200 baud ("1200 baud touch"), then
/// wait for the drive.
fn pico_to_bootsel(a: &Args) -> Result<(), String> {
    if a.opt("drive").is_some() || !uf2::find().is_empty() {
        return Ok(());
    }
    let port = match (a.opt("flash-port"), pico_ports().as_slice()) {
        (Some(p), _) => p.to_string(),
        (None, [p]) => p.clone(),
        _ => return Ok(()), // let uf2::resolve explain BOOTSEL
    };
    eprintln!("rebooting the Pico on {} into BOOTSEL (1200 baud touch)…", port);
    if let Ok(mut p) = serialport::new(&port, 1200).timeout(Duration::from_millis(100)).open() {
        let _ = p.write_data_terminal_ready(true);
        std::thread::sleep(Duration::from_millis(50));
        let _ = p.write_data_terminal_ready(false);
        std::thread::sleep(Duration::from_millis(50));
    }
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if !uf2::find().is_empty() {
            std::thread::sleep(Duration::from_millis(500)); // let the drive settle
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err("the Pico did not show its RPI-RP2 drive after the 1200 baud touch: hold BOOTSEL and plug it in".into())
}

fn flash_uf2(path: &Path, img: &Image, chip: &Chip, a: &Args) -> Result<(), String> {
    firmware::check(img, chip, None)?;
    pico_to_bootsel(a)?;
    let drive = uf2::resolve(a.opt("drive"))?;
    let name = path.with_extension("uf2").file_name().unwrap().to_string_lossy().to_uppercase();
    let data = uf2::from_image(img, uf2::FAMILY_RP2040);
    eprintln!("copying {} ({} blocks) to the RPI-RP2 drive {}…", name, data.len() / 512, drive.display());
    let t = Instant::now();
    uf2::flash(&drive, &name, &data)?;
    println!("flashed through {} in {:.1}s; the Pico rebooted into the program", drive.display(), t.elapsed().as_secs_f64());
    Ok(())
}

fn esp_flash(port: &str, img: &Image, chip: &Chip, a: &Args) -> Result<(), String> {
    if let Err(e) = esp::check(img, chip) {
        // a raw .bin of something else: allowed, but say so
        eprintln!("note: {}", e);
    }
    let given = a.opt("baud").map(|b| b.parse::<u32>().map_err(|_| "--baud: number".to_string())).transpose()?;
    // the C3's USB-Serial-JTAG ignores the baud rate; a USB-serial bridge
    // (CH340, CP2102) takes 460800 on every board tried, with 115200 as the
    // fallback of the later attempts when nothing was asked for
    let usb_jtag = usb_ports().iter().any(|(n, vid, _)| n.eq_ignore_ascii_case(port) && *vid == 0x303A);
    let verify = !a.flag("no-verify");
    let mut attempt = 1;
    loop {
        let baud = match given {
            Some(b) => Some(b),
            None if usb_jtag => None,
            None if attempt == 1 => Some(460_800),
            None => Some(115_200),
        };
        match esp::flash(port, img, chip, baud, verify) {
            // a link that dropped (seen with the CYD's CH340), or a C3/S3 whose
            // USB-Serial-JTAG port re-enumerates while the chip resets: wait for
            // the port to come back and try again, up to three times in all
            Err(e) if attempt < 3 && (e.contains("connecting") || e.contains("Connection") || e.contains("timed out") || e.contains("cannot open") || e.contains("baud")) => {
                eprintln!("\n{}; trying again ({}/3{})…", e, attempt + 1, if given.is_none() && !usb_jtag { " at 115200 baud" } else { "" });
                wait_for_port(port, 6);
                attempt += 1;
            }
            r => return r,
        }
    }
}

/// Waits up to `secs` for `port` to be listed (a USB device re-enumerating).
fn wait_for_port(port: &str, secs: u64) {
    let until = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < until {
        if serialport::available_ports().map(|v| v.iter().any(|p| p.port_name.eq_ignore_ascii_case(port))).unwrap_or(false) {
            std::thread::sleep(Duration::from_millis(300)); // let the driver finish
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

const AVR_HELP: &str = "\
The Arduino bootloader did not answer. Check the port (fogu-mcu ports) and close other
programs using it (Arduino IDE serial monitor). An old Nano or a clone usually has the old
bootloader: use --board nano-old (57600 baud). Without auto-reset (some clones, or a
USB-serial adapter without DTR wired to RESET), press RESET just before the command.";

/// Opens the port at the bootloader's baud rate, resets the board with DTR/RTS
/// (as avrdude does) and synchronises.
fn avr_connect(port: &str, board: &Board, a: &Args) -> Result<(stk500::Programmer<Box<dyn serialport::SerialPort>>, u32), String> {
    let FlashMethod::Stk500 { baud, .. } = board.flash else {
        return Err(format!("the {} has no Arduino bootloader", board.name));
    };
    let baud: u32 = match a.opt("baud") {
        Some(b) => b.parse().map_err(|_| "--baud: number")?,
        None => baud,
    };
    let b = serialport::new(port, baud)
        .data_bits(serialport::DataBits::Eight)
        .parity(serialport::Parity::None)
        .stop_bits(serialport::StopBits::One)
        .flow_control(serialport::FlowControl::None)
        .timeout(Duration::from_millis(20));
    let mut p = open_retry(b, port)?;
    eprintln!("resetting the board on {} into its bootloader ({} baud)…", port, baud);
    for attempt in 0..2 {
        let _ = p.write_data_terminal_ready(false);
        let _ = p.write_request_to_send(false);
        std::thread::sleep(Duration::from_millis(250));
        let _ = p.write_data_terminal_ready(true);
        let _ = p.write_request_to_send(true);
        std::thread::sleep(Duration::from_millis(50));
        let _ = p.clear(serialport::ClearBuffer::All);
        let mut prog = stk500::Programmer::new(p);
        match prog.sync(5) {
            Ok(()) => return Ok((prog, baud)),
            Err(e) if attempt == 1 => return Err(format!("{}\n\n{}", e, AVR_HELP)),
            Err(_) => p = prog.into_inner(),
        }
    }
    unreachable!()
}

/// Arduino bootloader: reset, sync, check the signature, write every 128-byte
/// page, read it back, then leave programming mode (the program starts).
/// Returns the open port (switched to 115200) for the monitor.
fn flash_avr(port: &str, img: &Image, chip: &Chip, board: &Board, a: &Args) -> Result<Box<dyn serialport::SerialPort>, String> {
    firmware::check(img, chip, Some(board))?;
    let (mut p, _) = avr_connect(port, board, a)?;
    let sig = p.signature().map_err(|e| e.to_string())?;
    if sig != stk500::SIG_ATMEGA328P {
        return Err(format!("signature {:02X} {:02X} {:02X}: not an ATmega328P", sig[0], sig[1], sig[2]));
    }
    if let Ok((major, minor)) = p.version() {
        println!("ATmega328P, bootloader version {}.{}", major, minor);
    }
    p.enter().map_err(|e| e.to_string())?;
    let mut bin = img.to_bin();
    while bin.len() % stk500::PAGE_SIZE != 0 {
        bin.push(0xFF);
    }
    let t = Instant::now();
    for (i, page) in bin.chunks(stk500::PAGE_SIZE).enumerate() {
        p.write_page((i * stk500::PAGE_SIZE) as u32, page).map_err(|e| e.to_string())?;
        eprint!("\rwriting {}/{} bytes", (i + 1) * stk500::PAGE_SIZE, bin.len());
    }
    eprintln!();
    if !a.flag("no-verify") {
        for (i, page) in bin.chunks(stk500::PAGE_SIZE).enumerate() {
            let addr = (i * stk500::PAGE_SIZE) as u32;
            let got = p.read_page(addr, page.len()).map_err(|e| e.to_string())?;
            if got != page {
                let k = got.iter().zip(page).position(|(x, y)| x != y).unwrap_or(0);
                return Err(format!("verify failed at 0x{:04X}", addr as usize + k));
            }
            eprint!("\rverifying {}/{} bytes", (i + 1) * stk500::PAGE_SIZE, bin.len());
        }
        eprintln!();
    }
    p.leave().map_err(|e| e.to_string())?;
    println!(
        "wrote {} bytes in {:.1}s{}; the program is starting",
        img.size(),
        t.elapsed().as_secs_f64(),
        if a.flag("no-verify") { "" } else { ", verified" }
    );
    let mut port = p.into_inner();
    let _ = port.set_baud_rate(115_200);
    Ok(port)
}

fn flash_serial(port: &str, img: &Image, a: &Args, go: bool) -> Result<(), String> {
    let (Some(start), Some(end)) = (img.start(), img.end()) else {
        return Err("empty image".into());
    };
    // only main flash: never option bytes, OTP or system memory
    if start < chips::FLASH_BASE || end > chips::FLASH_BASE + 0x0020_0000 {
        return Err(format!("refusing to write 0x{:08X}..0x{:08X}: outside main flash", start, end));
    }
    if a.flag("unprotect") {
        // explicit only: removes read protection (the chip erases all its
        // flash, which is what makes this safe) and write protection; each
        // command resets the chip, which comes back in the bootloader (BOOT0 = 1)
        let mut c = connect(port, a)?;
        eprintln!("--unprotect: Readout Unprotect (the chip erases its whole flash)…");
        c.bl.readout_unprotect().map_err(|e| e.to_string())?;
        drop(c);
        std::thread::sleep(Duration::from_millis(1500));
        let mut c = connect(port, a)?;
        eprintln!("--unprotect: Write Unprotect…");
        c.bl.write_unprotect().map_err(|e| e.to_string())?;
        drop(c);
        std::thread::sleep(Duration::from_millis(1500));
    }
    let mut c = connect(port, a)?;
    let id = chips::chip_id(c.pid);
    println!("chip ID 0x{:03X}: {}", c.pid, id.map(|i| i.name).unwrap_or("unknown"));
    let extended = c.info.has(an3155::CMD_EXT_ERASE);
    if !extended && !c.info.has(an3155::CMD_ERASE) {
        return Err("the bootloader offers no erase command (read protection? --unprotect removes it, erasing the chip)".into());
    }
    if a.flag("mass-erase") {
        eprintln!("erasing the whole flash…");
        c.bl.mass_erase(extended).map_err(|e| e.to_string())?;
    } else {
        let layout = id.map(|i| i.layout).unwrap_or(chips::Layout::Unknown);
        let mut units: Vec<u16> = vec![];
        for s in &img.segments {
            let u = chips::erase_units(layout, s.addr, s.addr + s.data.len() as u32)
                .ok_or("flash layout of this chip unknown: pass --mass-erase to erase everything")?;
            for x in u {
                if !units.contains(&x) {
                    units.push(x);
                }
            }
        }
        eprintln!("erasing {} page(s)/sector(s): {:?}…", units.len(), units);
        for chunk in units.chunks(if extended { 64 } else { 255 }) {
            c.bl.erase(extended, chunk).map_err(|e| e.to_string())?;
        }
    }
    let total = img.size();
    let mut done = 0;
    let t = Instant::now();
    for s in &img.segments {
        for (i, chunk) in s.data.chunks(256).enumerate() {
            let addr = s.addr + (i * 256) as u32;
            c.bl.write_memory(addr, chunk).map_err(|e| e.to_string())?;
            done += chunk.len();
            eprint!("\rwriting {}/{} bytes", done, total);
        }
    }
    eprintln!();
    if !a.flag("no-verify") {
        let mut checked = 0;
        for s in &img.segments {
            for (i, chunk) in s.data.chunks(256).enumerate() {
                let addr = s.addr + (i * 256) as u32;
                let got = c.bl.read_memory(addr, chunk.len()).map_err(|e| e.to_string())?;
                if got != chunk {
                    let k = got.iter().zip(chunk).position(|(x, y)| x != y).unwrap_or(0);
                    return Err(format!("verify failed at 0x{:08X}", addr + k as u32));
                }
                checked += chunk.len();
                eprint!("\rverifying {}/{} bytes", checked, total);
            }
        }
        eprintln!();
    }
    println!("wrote {} bytes in {:.1}s{}", total, t.elapsed().as_secs_f64(), if a.flag("no-verify") { "" } else { ", verified" });
    if go {
        c.bl.go(chips::FLASH_BASE).map_err(|e| e.to_string())?;
        println!("started the program (Go 0x{:08X})", chips::FLASH_BASE);
    } else {
        println!("set BOOT0 = 0 and press RESET to run it (or pass --go)");
    }
    Ok(())
}

// ---- monitor / run -------------------------------------------------------------

fn open_console(port: &str, board: &Board) -> Result<Box<dyn serialport::SerialPort>, String> {
    let open = || {
        serialport::new(port, 115_200)
            .data_bits(serialport::DataBits::Eight)
            .parity(serialport::Parity::None)
            .stop_bits(serialport::StopBits::One)
            .flow_control(serialport::FlowControl::None)
            .timeout(Duration::from_millis(100))
            .open()
    };
    // open at once (a UART bridge keeps its port, and the first lines come
    // right after the reset); a chip whose console is its own USB (C3
    // USB-Serial-JTAG, Pico CDC) re-enumerates after a reset: wait for it
    let mut p = match open() {
        Ok(p) => p,
        Err(_) => {
            wait_for_port(port, 5);
            open().map_err(|e| format!("cannot open {}: {}", port, e))?
        }
    };
    if board.flash == FlashMethod::EspRom {
        // ESP auto-reset circuit: RTS low = EN (reset), DTR low = GPIO0/9 (boot mode).
        // Release RTS first, then DTR, so opening the monitor never resets the chip.
        let _ = p.write_request_to_send(false);
        let _ = p.write_data_terminal_ready(false);
    } else if board.console == chips::Console::Usb {
        // the Pico's USB console sends only while a terminal holds DTR
        let _ = p.write_data_terminal_ready(true);
    }
    Ok(p)
}

/// Prints everything the board sends; reopens the port if it drops (the
/// ST-Link may re-enumerate after flashing). Stops after `seconds` if given.
/// `--send TEXT` (`\\n`, `\\r`, `\\t` escapes) and `--send-after S` (default 1 s):
/// what `monitor` / `run` type into the port once.
fn send_opt(a: &Args) -> Result<Option<(f64, Vec<u8>)>, String> {
    let Some(t) = a.opt("send") else { return Ok(None) };
    let after = a.opt("send-after").map(|s| s.parse::<f64>().map_err(|_| "--send-after needs a number of seconds".to_string())).transpose()?.unwrap_or(1.0);
    let mut out = vec![];
    let mut it = t.bytes();
    while let Some(c) = it.next() {
        if c == b'\\' {
            match it.next() {
                Some(b'n') => out.push(b'\n'),
                Some(b'r') => out.push(b'\r'),
                Some(b't') => out.push(b'\t'),
                Some(o) => out.push(o),
                None => out.push(b'\\'),
            }
        } else {
            out.push(c);
        }
    }
    Ok(Some((after, out)))
}

fn monitor(port: &str, seconds: Option<f64>, already: Option<Box<dyn serialport::SerialPort>>, board: &Board, send: Option<(f64, Vec<u8>)>) -> Result<(), String> {
    let deadline = seconds.map(|s| Instant::now() + Duration::from_secs_f64(s));
    let started = Instant::now();
    let mut send = send;
    let mut p = match already {
        Some(p) => p,
        None => open_console(port, board)?,
    };
    eprintln!(
        "--- {} at 115200 8N1{} ---",
        port,
        match seconds {
            Some(s) => format!(", {} s", s),
            None => ", Ctrl+C to stop".into(),
        }
    );
    let mut buf = [0u8; 256];
    let out = std::io::stdout();
    loop {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            eprintln!("\n--- end ---");
            return Ok(());
        }
        if send.as_ref().is_some_and(|(after, _)| started.elapsed().as_secs_f64() >= *after) {
            let (_, data) = send.take().unwrap();
            // byte by byte: an 8-bit board's receive queue is small
            for b in data {
                let _ = p.write_all(&[b]);
                let _ = p.flush();
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        match p.read(&mut buf) {
            Ok(n) if n > 0 => {
                let mut o = out.lock();
                let _ = o.write_all(&buf[..n]);
                let _ = o.flush();
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => {
                eprintln!("\n--- {}: {}; reopening ---", port, e);
                let until = Instant::now() + Duration::from_secs(10);
                loop {
                    std::thread::sleep(Duration::from_millis(500));
                    if let Ok(np) = open_console(port, board) {
                        p = np;
                        break;
                    }
                    if Instant::now() > until {
                        return Err(format!("{} went away", port));
                    }
                }
            }
        }
    }
}

fn cmd_run(a: &Args) -> Result<(), String> {
    let path = a.file("a .fg/.hex/.bin/.uf2 file")?;
    let (chip, board) = target(a)?;
    let img = load_image(&path, a)?;
    let seconds = a.seconds()?;
    match board.flash {
        FlashMethod::Uf2Drive if board.console == chips::Console::Usb => {
            flash_uf2(&path, &img, chip, a)?;
            // the program's USB serial port appears about a second after it starts
            let port = match a.opt("port") {
                Some(p) => Some(p.to_string()),
                None => {
                    let until = Instant::now() + Duration::from_secs(10);
                    loop {
                        if let [p] = pico_ports().as_slice() {
                            break Some(p.clone());
                        }
                        if Instant::now() > until {
                            break None;
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
            };
            match port {
                Some(p) => monitor(&p, seconds, None, board, send_opt(a)?),
                None => {
                    println!("the Pico's USB serial port did not appear (is it plugged into this computer?); pass --port");
                    Ok(())
                }
            }
        }
        FlashMethod::Uf2Drive => {
            flash_uf2(&path, &img, chip, a)?;
            // the console is a USB-serial adapter on GP0/GP1, if there is one
            match console_port(a, board) {
                Ok(cport) => {
                    std::thread::sleep(Duration::from_millis(300));
                    monitor(&cport, seconds, None, board, send_opt(a)?)
                }
                Err(_) => {
                    println!("no console port: wire a USB-serial adapter to GP0 (TX) / GP1 (RX) / GND and pass --port");
                    Ok(())
                }
            }
        }
        FlashMethod::Stk500 { .. } => {
            let port = flash_port(a, board)?;
            let p = flash_avr(&port, &img, chip, board, a)?;
            monitor(&port, seconds, Some(p), board, send_opt(a)?)
        }
        FlashMethod::EspRom => {
            let port = flash_port(a, board)?;
            esp_flash(&port, &img, chip, a)?;
            monitor(&port, seconds, None, board, send_opt(a)?)
        }
        FlashMethod::MassStorage | FlashMethod::SerialBootloader => {
            let serial_flash = a.opt("flash-port").is_some()
                || a.opt("method") == Some("serial")
                || (board.flash == FlashMethod::SerialBootloader && a.opt("drive").is_none());
            if serial_flash {
                // flash through the bootloader, start it, then listen on the same adapter
                let fport = match a.opt("flash-port") {
                    Some(p) => p.to_string(),
                    None => flash_port(a, board)?,
                };
                flash_serial(&fport, &img, a, true)?;
                let cport = a.opt("port").unwrap_or(&fport).to_string();
                std::thread::sleep(Duration::from_millis(100));
                monitor(&cport, seconds, None, board, send_opt(a)?)
            } else {
                // NUCLEO: open the ST-Link VCP first so the first lines are not missed
                let cport = console_port(a, board)?;
                let early = open_console(&cport, board).ok();
                flash_msd(&path, &img, chip, a)?;
                monitor(&cport, seconds, early, board, send_opt(a)?)
            }
        }
    }
}
