//! Builds firmware: Fogu → Rust crate → `cargo build` for the chip's target
//! → ELF → the files a board is flashed with (.bin/.hex, .uf2, ESP image).

use crate::chips::{self, Board, Chip, Console, Family};
use crate::compiler::{self, Features};
use crate::esp;
use crate::image::{self, Image};
use crate::uf2;
use std::path::{Path, PathBuf};
use std::process::Command;

const RT_COMMON: &str = include_str!("../runtime/common.rs");
const RT_STM32: &str = include_str!("../runtime/stm32.rs");
const RT_RP2040: &str = include_str!("../runtime/rp2040.rs");
const RT_RP2040_UART: &str = include_str!("../runtime/rp2040_uart.rs");
const RT_RP2040_USB: &str = include_str!("../runtime/rp2040_usb.rs");
const RT_AVR: &str = include_str!("../runtime/avr.rs");
const RT_ESP: &str = include_str!("../runtime/esp.rs");
const RT_ESP_C3: &str = include_str!("../runtime/esp_c3.rs");
const RT_ESP_32: &str = include_str!("../runtime/esp_32.rs");
const RT_ESP_DISPLAY: &str = include_str!("../runtime/esp_display.rs");
const RT_ESP_NET: &str = include_str!("../runtime/esp_net.rs");
const RT_ESP_UI: &str = include_str!("../runtime/esp_ui.rs");
const RT_SD: &str = include_str!("../runtime/sd.rs");
const RT_FS_CORE: &str = include_str!("../runtime/fs_core.rs");
const RT_FS: &str = include_str!("../runtime/fs.rs");
const RT_CORES: &str = include_str!("../runtime/cores.rs");
const RT_TASKS: &str = include_str!("../runtime/tasks.rs");
const RT_UART: &str = include_str!("../runtime/uart.rs");
const RT_USB_HID: &str = include_str!("../runtime/usb_hid.rs");
const RT_RFID: &str = include_str!("../runtime/rfid.rs");
const RT_LORA: &str = include_str!("../runtime/lora.rs");
const RT_ESP_BLE: &str = include_str!("../runtime/esp_ble.rs");
const RT_ZIGBEE: &str = include_str!("../runtime/zigbee.rs");
/// Without `mcu.usb`: the console (Pico) and the STM32 interrupt dispatcher still call these.
const RT_USB_HID_STUB: &str = "
pub fn usb_hid_isr() {}
";
const RT_USB_HID_STUB_PICO: &str = "
pub fn hid_init(_alloc: &usb_device::bus::UsbBusAllocator<rp2040_hal::usb::UsbBus>) {}
pub fn hid_poll(dev: &mut usb_device::device::UsbDevice<'static, rp2040_hal::usb::UsbBus>, extra: Option<&mut dyn usb_device::class::UsbClass<rp2040_hal::usb::UsbBus>>) -> bool {
    match extra {
        Some(e) => dev.poll(&mut [e]),
        None => dev.poll(&mut []),
    }
}
pub fn usb_hid_isr() {}
";
/// ESP chips with the network or tasks: a heap and esp-rtos (the crates come with those features).
const RT_ESP_RTOS: &str = "
static mut RTOS_ON: bool = false;

/// A heap (the radio driver, the task stacks) and esp-rtos on TIMG0, once.
pub fn rtos_start() {
    unsafe {
        if RTOS_ON {
            return;
        }
        RTOS_ON = true;
        esp_alloc::heap_allocator!(size: crate::HEAP_SIZE);
        let timg0 = esp_hal::timer::timg::TimerGroup::new(esp_hal::peripherals::TIMG0::steal());
        esp_rtos::start(timg0.timer0, esp_hal::peripherals::FROM_CPU_INTR0::steal());
    }
}
";
const RT_ESP_RTOS_STUB: &str = "
pub fn rtos_start() {}
";
/// Without `mcu.uart`: what the chips' interrupt dispatchers and poll call.
const RT_UART_STUB: &str = "
pub fn uart_isr_hook(_irqn: i16) {}
pub fn uart_poll() {}
";
const RT_TASKS_ESP: &str = include_str!("../runtime/tasks_esp.rs");
/// What the shared runtime calls when the program has no tasks.
const RT_TASKS_STUB: &str = "
// ==== no tasks in this program ====
pub fn in_task() -> bool {
    false
}
pub fn yield_now() {}
pub fn task_sleep_until(_until: u32) {}
pub fn task_out_lock() {}
pub fn task_out_unlock() {}
pub fn sched_tick() {}
pub fn task_current() -> usize {
    0
}
pub fn task_prio(_i: usize) -> u8 {
    1
}
pub fn task_boost(_i: usize, _p: u8) {}
pub fn task_unboost(_i: usize) {}
pub fn task_wake(_i: usize) {}
pub fn mutex_wait_us() -> u32 {
    0
}
/// `mcu.delayUntil(ms)` without tasks: a plain wait.
pub fn delay_until(ms: i32) {
    let left = ms.wrapping_sub(millis());
    if left > 0 {
        delay_ms(left);
    }
}
/// TIMER0_COMPA (the millisecond) without tasks: the light interrupt.
#[cfg(target_arch = \"avr\")]
#[no_mangle]
pub unsafe extern \"avr-interrupt\" fn __vector_14() {
    tick_ms();
}
";
/// `mcu.fs.copyTo(card, from, to)`: a flash file to the card, in 64-byte chunks.
const RT_FS_TO_SD: &str = "
pub fn fs_copy_to_sd(card: Sd, from: Str, to: Str) -> bool {
    if fs().find(from.as_bytes()).is_none() {
        fs_err(b\"not found\");
        return false;
    }
    let f = card.open(to, Str::of_lossy(b\"w\"));
    if !f.valid() {
        return false;
    }
    let mut buf = [0u8; 64];
    let mut at = 0u32;
    let mut okk = true;
    loop {
        let n = fs().read(from.as_bytes(), at, &mut buf);
        if n == 0 {
            break;
        }
        if !f.write_bytes(&buf[..n]) {
            okk = false;
            break;
        }
        at += n as u32;
    }
    f.close();
    okk
}
";

/// `src/rt.rs` of the firmware crate: the chip part (with its console part
/// on the RP2040), then the shared part.
#[cfg(test)]
pub fn rt_rs(chip: &Chip, board: &Board) -> String {
    rt_rs_with(chip, board, &Features::default())
}

/// `rt.rs` with the optional parts a program needs.
pub fn rt_rs_with(chip: &Chip, board: &Board, f: &Features) -> String {
    let mut part = match chip.family {
        Family::F1 | Family::F4 => RT_STM32.to_string(),
        Family::Rp2040 => {
            let console = if board.console == Console::Usb { RT_RP2040_USB } else { RT_RP2040_UART };
            format!("{}\n{}", RT_RP2040, console)
        }
        Family::Avr => RT_AVR.to_string(),
        Family::Esp32c3 => format!("{}\n{}", RT_ESP, RT_ESP_C3),
        Family::Esp32 => format!("{}\n{}", RT_ESP, RT_ESP_32),
    };
    if chip.family.is_esp() {
        part.push_str(if f.net || f.tasks || f.ble { RT_ESP_RTOS } else { RT_ESP_RTOS_STUB });
    }
    if chip.family.is_esp() && f.display {
        part.push_str(RT_ESP_DISPLAY);
        part.push_str(RT_ESP_UI);
    }
    if chip.family.is_esp() && f.net {
        part.push_str(RT_ESP_NET);
    }
    if f.sd && chip.family != Family::Avr {
        part.push_str(RT_SD);
    }
    if f.fs {
        part.push_str(RT_FS_CORE);
        part.push_str(RT_FS);
    }
    if f.cores {
        part.push_str(RT_CORES);
    }
    if f.tasks {
        part.push_str(if chip.family.is_esp() { RT_TASKS_ESP } else { RT_TASKS });
    } else {
        part.push_str(RT_TASKS_STUB);
    }
    if f.fs && f.sd && chip.family != Family::Avr {
        part.push_str(RT_FS_TO_SD);
    }
    part.push_str(if f.uart || f.zigbee { RT_UART } else { RT_UART_STUB });
    if f.zigbee {
        part.push_str(RT_ZIGBEE);
    }
    if f.rfid {
        part.push_str(RT_RFID);
    }
    if f.lora {
        part.push_str(RT_LORA);
    }
    if f.ble && chip.family.is_esp() {
        part.push_str(RT_ESP_BLE);
    }
    if f.usb {
        part.push_str(RT_USB_HID);
    } else if chip.family == Family::Rp2040 && board.console == Console::Usb {
        part.push_str(RT_USB_HID_STUB_PICO);
    } else {
        part.push_str(RT_USB_HID_STUB);
    }
    format!("{}\n{}", part, RT_COMMON)
}

/// The ESP32 ROM's Bluetooth link-layer hooks the BT blob (libbtdm_app) refers
/// to; esp-rom-sys's ROM symbol list leaves some out. The addresses are
/// ESP-IDF's (components/esp_rom/esp32/ld/esp32.rom.ld).
const ESP32_BTROM_X: &str = "/* Generated by fogu-mcu: the ESP32 ROM's Bluetooth link-layer hooks (the BT blob refers to
   some that esp-rom-sys's ROM symbol list leaves out; PROVIDE only fills what is missing) */
PROVIDE ( ld_sco_evt_canceled_cbk = 0x40031e18 );
PROVIDE ( ld_acl_rsw_frm_cbk = 0x40033bb0 );
PROVIDE ( ld_sco_resched_cbk = 0x40031a10 );
PROVIDE ( ld_sco_frm_cbk = 0x400349dc );
PROVIDE ( ld_sco_evt_start_cbk = 0x40031afc );
PROVIDE ( ld_sco_evt_stop_cbk = 0x40031d78 );
PROVIDE ( ld_acl_rsw_evt_start_cbk = 0x40031154 );
PROVIDE ( ld_acl_sniff_frm_cbk = 0x4003482c );
PROVIDE ( ld_inq_frm_cbk = 0x4003ae4c );
PROVIDE ( ld_pscan_frm_cbk = 0x4003ebe4 );
PROVIDE ( ld_pscan_evt_start_cbk = 0x4003e924 );
PROVIDE ( ld_acl_frm_cbk = 0x40034414 );
PROVIDE ( ld_csb_tx_evt_start_cbk = 0x40039d0c );
PROVIDE ( ld_csb_tx_evt_canceled_cbk = 0x40039ee4 );
PROVIDE ( ld_iscan_evt_start_cbk = 0x4003b58c );
PROVIDE ( ld_page_frm_cbk = 0x4003d280 );
PROVIDE ( ld_page_evt_start_cbk = 0x4003cf40 );
PROVIDE ( ld_acl_evt_canceled_cbk = 0x40033944 );
PROVIDE ( ld_acl_rsw_evt_canceled_cbk = 0x40033364 );
PROVIDE ( ld_acl_evt_stop_cbk = 0x40033870 );
PROVIDE ( ld_acl_evt_start_cbk = 0x40030ab0 );
PROVIDE ( ld_acl_sniff_evt_start_cbk = 0x40031360 );
PROVIDE ( ld_acl_afh_switch_on_cbk = 0x40030fa8 );
PROVIDE ( ld_acl_afh_switch_off_cbk = 0x400310c4 );
";

const BUILD_RS: &str = r#"// Puts the linker script fragments (memory.x for cortex-m-rt, avr.x) where
// the linker finds them.
use std::{env, fs, path::PathBuf};
fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for f in ["memory.x", "avr.x", "btrom.x"] {
        if let Ok(d) = fs::read(f) {
            fs::write(out.join(f), d).unwrap();
        }
        println!("cargo:rerun-if-changed={}", f);
    }
    println!("cargo:rustc-link-search={}", out.display());
}
"#;

#[cfg(test)]
fn cargo_toml(chip: &Chip, board: &Board) -> String {
    cargo_toml_with(chip, board, &Features::default())
}

fn cargo_toml_with(chip: &Chip, board: &Board, f: &Features) -> String {
    let mut deps = match chip.family {
        Family::F1 | Family::F4 => "cortex-m = \"0.7.7\"\ncortex-m-rt = \"0.7.5\"\n".to_string(),
        Family::Rp2040 if board.console == Console::Usb => "cortex-m = \"0.7.7\"\ncortex-m-rt = \"0.7.5\"\nrp2040-boot2 = \"0.3.0\"\n\
             # USB console: the hal's USB device driver only (clocks and the rest are the runtime's own)\n\
             rp2040-hal = { version = \"0.11\", features = [\"critical-section-impl\", \"disable-intrinsics\"] }\n\
             usb-device = \"0.3\"\nusbd-serial = \"0.2\"\n"
            .to_string(),
        Family::Rp2040 => "cortex-m = \"0.7.7\"\ncortex-m-rt = \"0.7.5\"\nrp2040-boot2 = \"0.3.0\"\n".to_string(),
        Family::Avr => String::new(),
        Family::Esp32c3 | Family::Esp32 => format!(
            "# unstable: the ADC, LEDC (PWM), GPIO interrupt and temperature sensor drivers\n\
             esp-hal = {{ version = \"1.2\", features = [\"{c}\", \"unstable\"] }}\n\
             esp-bootloader-esp-idf = {{ version = \"0.6\", features = [\"{c}\"] }}\n\
             critical-section = \"1\"\nnb = \"1\"\n",
            c = chip.name
        ),
    };
    if f.usb && chip.family == Family::Rp2040 {
        deps.push_str("# mcu.usb: HID classes on the console's USB device\nusbd-hid = \"0.10\"\n");
    }
    if f.usb && chip.family == Family::F4 {
        // the OTG driver locks with critical-section: cortex-m's single-core implementation
        deps = deps.replace("cortex-m = \"0.7.7\"\n", "cortex-m = { version = \"0.7.7\", features = [\"critical-section-single-core\"] }\n");
        deps.push_str("# mcu.usb: the OTG_FS device with HID classes\nusb-device = \"0.3\"\nusbd-hid = \"0.10\"\nsynopsys-usb-otg = { version = \"0.5\", features = [\"fs\"] }\n");
    }
    if chip.family.is_esp() && f.display {
        deps.push_str("# mcu.display() / mcu.touch()\nmipidsi = \"0.10\"\nembedded-graphics = \"0.8\"\nembedded-hal-bus = \"0.3\"\n");
    }
    if f.sd && chip.family != Family::Avr {
        deps.push_str("# mcu.sd(): a FAT16/FAT32 microSD card in SPI mode\nembedded-sdmmc = { version = \"0.10\", default-features = false }\nembedded-hal = \"1\"\n");
    }
    let mut profile_extra = String::new();
    if f.ble && chip.family.is_esp() && !f.net {
        deps.push_str(&format!(
            "# Bluetooth LE: esp-radio's controller (on esp-rtos and esp-alloc)\n\
             esp-radio = {{ version = \"=1.0.0-beta.1\", features = [\"{c}\", \"ble\", \"unstable\"] }}\n\
             esp-rtos = {{ version = \"0.4\", features = [\"{c}\", \"esp-radio\", \"esp-alloc\"] }}\n\
             esp-alloc = \"0.11\"\n",
            c = chip.name
        ));
        profile_extra.push_str("\n[profile.release.package.esp-radio]\nopt-level = 3\n");
    }
    if f.tasks && chip.family.is_esp() && !f.net && !f.ble {
        // the scheduler (the networking already brings it)
        deps.push_str(&format!(
            "# mcu.task: esp-rtos's preemptive scheduler through the esp-radio-rtos-driver interface\n\
             esp-rtos = {{ version = \"0.4\", features = [\"{c}\", \"esp-radio\", \"esp-alloc\"] }}\n\
             esp-radio-rtos-driver = \"0.4\"\nesp-alloc = \"0.11\"\n",
            c = chip.name
        ));
    } else if f.tasks && chip.family.is_esp() {
        deps.push_str("esp-radio-rtos-driver = \"0.4\"\n");
    }
    if f.fs && chip.family.is_esp() {
        deps.push_str(&format!("# mcu.fs / mcu.storage: the chip's flash\nesp-storage = {{ version = \"0.10\", features = [\"{}\"] }}\n", chip.name));
    }
    if chip.family.is_esp() && f.net {
        deps.push_str(&format!(
            "# networking: Wi-Fi / ESP-NOW (esp-radio, on esp-rtos and esp-alloc) and smoltcp\n\
             esp-radio = {{ version = \"=1.0.0-beta.1\", features = [\"{c}\", \"wifi\", \"esp-now\", \"unstable\"{ble}] }}\n\
             esp-rtos = {{ version = \"0.4\", features = [\"{c}\", \"esp-radio\", \"esp-alloc\"] }}\n\
             esp-alloc = \"0.11\"\n\
             smoltcp = {{ version = \"0.12\", default-features = false, features = [\"alloc\", \"medium-ethernet\", \"proto-ipv4\", \"socket-tcp\", \"socket-udp\", \"socket-dhcpv4\", \"socket-dns\"] }}\n",
            c = chip.name,
            ble = if f.ble { ", \"ble\"" } else { "" }
        ));
        // the radio blobs need optimization level 2 or 3 (esp-radio's documentation)
        profile_extra.push_str("\n[profile.release.package.esp-radio]\nopt-level = 3\n");
    }
    format!(
        r#"# Generated by fogu-mcu.
[package]
name = "fogu-app"
version = "0.1.0"
edition = "2021"
publish = false

[dependencies]
{deps}
[profile.release]
opt-level = "s"
lto = true
codegen-units = 1
debug = false
panic = "abort"
# Fogu's overflow and division checks are in the generated code (rt::add,
# rt::mul…, with the Fogu line); the runtime's own arithmetic wraps.
overflow-checks = false

[profile.dev]
panic = "abort"
{profile_extra}
[workspace]
"#
    )
}

/// Linker memory map: `memory.x` for cortex-m-rt, `avr.x` (a whole linker
/// script) for the AVR; none for the ESP chips (esp-hal brings linkall.x).
fn linker_files(chip: &Chip) -> Vec<(&'static str, String)> {
    match chip.family {
        Family::F1 | Family::F4 => vec![(
            "memory.x",
            format!(
                "/* Generated by fogu-mcu: STM32{} */\nMEMORY\n{{\n  FLASH : ORIGIN = 0x{:08X}, LENGTH = {}K\n  RAM   : ORIGIN = 0x{:08X}, LENGTH = {}K\n}}\n",
                chip.name.to_uppercase(),
                chips::FLASH_BASE,
                chip.flash_kb,
                chips::RAM_BASE,
                chip.ram_kb
            ),
        )],
        Family::Rp2040 => vec![(
            "memory.x",
            format!(
                "/* Generated by fogu-mcu: RP2040 (Raspberry Pi Pico) */\n\
                 MEMORY\n{{\n\
                 \x20 BOOT2 : ORIGIN = 0x10000000, LENGTH = 0x100\n\
                 \x20 FLASH : ORIGIN = 0x10000100, LENGTH = {}K - 0x100\n\
                 \x20 RAM   : ORIGIN = 0x20000000, LENGTH = {}K\n}}\n\n\
                 /* the second-stage bootloader takes the first 256 bytes of flash */\n\
                 SECTIONS {{\n  .boot2 ORIGIN(BOOT2) :\n  {{\n    KEEP(*(.boot2));\n  }} > BOOT2\n}} INSERT BEFORE .text;\n",
                chip.flash_kb, chip.ram_kb
            ),
        )],
        Family::Avr => vec![("avr.x", AVR_X.to_string())],
        Family::Esp32c3 | Family::Esp32 => vec![],
    }
}

/// Linker script of the ATmega328P firmware (no avr-libc): flash at 0, RAM
/// at 0x100 (data space 0x800100 in the ELF). Constants live in RAM (Rust
/// reads them with `ld`), so .rodata goes into .data; `.progmem*` stays in
/// flash (read with `lpm`).
const AVR_X: &str = "/* Generated by fogu-mcu: ATmega328P */
MEMORY
{
  text (rx)   : ORIGIN = 0, LENGTH = 32K
  data (rw!x) : ORIGIN = 0x800100, LENGTH = 2K
}
ENTRY(__vectors)
SECTIONS
{
  .text :
  {
    KEEP(*(.vectors))
    *(.progmem*)
    . = ALIGN(2);
    KEEP(*(.init*))
    *(.text .text.*)
    . = ALIGN(2);
  } > text
  .data :
  {
    __data_start = .;
    *(.data .data.* .rodata .rodata.*)
    . = ALIGN(2);
    __data_end = .;
  } > data AT > text
  __data_load_start = LOADADDR(.data);
  .bss (NOLOAD) :
  {
    __bss_start = .;
    *(.bss .bss.* COMMON)
    __bss_end = .;
  } > data
  .noinit (NOLOAD) :
  {
    *(.noinit .noinit.*)
  } > data
  __stack = ORIGIN(data) + LENGTH(data) - 1;
  /DISCARD/ : { *(.eh_frame*) }
}
";

fn config_toml(chip: &Chip) -> String {
    match chip.family {
        Family::F1 | Family::F4 | Family::Rp2040 => format!(
            "[build]\ntarget = \"{}\"\n\n[target.'cfg(all(target_arch = \"arm\", target_os = \"none\"))']\nrustflags = [\"-C\", \"link-arg=-Tlink.x\"{}]\n",
            chip.target(),
            if chip.family == Family::Rp2040 { ", \"--cfg\", \"rp2040\"" } else { "" }
        ),
        // links with rust-lld: no avr-gcc needed
        Family::Avr => "[build]\ntarget = \"avr-none\"\n\n[unstable]\nbuild-std = [\"core\"]\n\n\
             [target.avr-none]\nrustflags = [\"-Z\", \"unstable-options\", \"-C\", \"target-cpu=atmega328p\", \
             \"-C\", \"linker=rust-lld\", \"-C\", \"linker-flavor=gnu-lld\", \"-C\", \"link-arg=-Tavr.x\", \"-C\", \"link-arg=--gc-sections\"]\n"
            .to_string(),
        Family::Esp32c3 => "[build]\ntarget = \"riscv32imc-unknown-none-elf\"\n\n[target.riscv32imc-unknown-none-elf]\n\
             rustflags = [\"-C\", \"force-frame-pointers\", \"-C\", \"link-arg=-Tlinkall.x\"]\n"
            .to_string(),
        Family::Esp32 => "[build]\ntarget = \"xtensa-esp32-none-elf\"\n\n[unstable]\nbuild-std = [\"core\", \"alloc\"]\n\n\
             [target.xtensa-esp32-none-elf]\nrustflags = [\"-C\", \"link-arg=-nostartfiles\", \"-C\", \"link-arg=-Wl,-Tlinkall.x\", \"-C\", \"link-arg=-Wl,-Tbtrom.x\"]\n"
            .to_string(),
    }
}

fn toolchain_toml(chip: &Chip) -> Option<String> {
    match chip.family {
        Family::Avr => Some("[toolchain]\nchannel = \"nightly\"\ncomponents = [\"rust-src\"]\n".into()),
        Family::Esp32 => Some("[toolchain]\nchannel = \"esp\"\n".into()),
        _ => None,
    }
}

/// Cache directory: `$FOGU_MCU_HOME`, else `~/.cache/fogu-mcu`
/// (`%LOCALAPPDATA%\fogu-mcu` on Windows).
pub fn cache_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("FOGU_MCU_HOME") {
        return PathBuf::from(d);
    }
    if cfg!(windows) {
        if let Some(d) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(d).join("fogu-mcu");
        }
    }
    if let Some(d) = std::env::var_os("XDG_CACHE_HOME") {
        return PathBuf::from(d).join("fogu-mcu");
    }
    if let Some(h) = std::env::var_os("HOME") {
        return PathBuf::from(h).join(".cache").join("fogu-mcu");
    }
    std::env::temp_dir().join("fogu-mcu")
}

fn write_if_changed(path: &Path, content: &str) -> Result<(), String> {
    if std::fs::read_to_string(path).ok().as_deref() == Some(content) {
        return Ok(());
    }
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("{}: {}", p.display(), e))?;
    }
    std::fs::write(path, content).map_err(|e| format!("{}: {}", path.display(), e))
}

/// Takes the cache's build lock (released when the returned file is dropped),
/// waiting while another fogu-mcu process builds into the same cache.
pub fn lock_cache() -> Result<std::fs::File, String> {
    let dir = cache_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
    let path = dir.join("build.lock");
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("{}: {}", path.display(), e))?;
    match f.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            eprintln!("waiting for another fogu-mcu build to finish (lock {})…", path.display());
            f.lock().map_err(|e| format!("{}: {}", path.display(), e))?;
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(format!("{}: {}", path.display(), e)),
    }
    Ok(f)
}

pub struct Built {
    /// The files written, the one to flash first.
    pub files: Vec<PathBuf>,
    /// What is programmed (for an ESP: bootloader, partition table and app at their flash offsets).
    pub image: Image,
    /// Bytes of program (the ESP app alone, without bootloader and partition table).
    pub program_size: usize,
    /// One line about the image's start: vector table, reset vector, ESP layout.
    pub summary: String,
    /// Static RAM (.data + .bss) in bytes.
    pub ram_used: u64,
    /// ESP: bytes of code and constant data in the app (the rest of the app
    /// image is the 64 KB MMU-page alignment between its flash segments).
    pub code_size: u64,
}

/// Writes the firmware crate for `main_rs` and returns its directory.
pub fn write_crate(main_rs: &str, chip: &Chip, board: &Board, f: &Features) -> Result<PathBuf, String> {
    let variant = if board.console == Console::Usb { format!("{}-usb", board.name) } else { board.name.to_string() };
    let dir = cache_dir().join("projects").join(variant).join(chip.name);
    write_if_changed(&dir.join("Cargo.toml"), &cargo_toml_with(chip, board, f))?;
    write_if_changed(&dir.join(".cargo").join("config.toml"), &config_toml(chip))?;
    if let Some(t) = toolchain_toml(chip) {
        write_if_changed(&dir.join("rust-toolchain.toml"), &t)?;
    }
    write_if_changed(&dir.join("build.rs"), BUILD_RS)?;
    if chip.family == Family::Esp32 {
        write_if_changed(&dir.join("btrom.x"), ESP32_BTROM_X)?;
    }
    for (name, text) in linker_files(chip) {
        write_if_changed(&dir.join(name), &text)?;
    }
    write_if_changed(&dir.join("src").join("rt.rs"), &rt_rs_with(chip, board, f))?;
    write_if_changed(&dir.join("src").join("board.rs"), &compiler::board_rs(chip, board))?;
    write_if_changed(&dir.join("src").join("main.rs"), main_rs)?;
    Ok(dir)
}

/// The commands that install the toolchain of `chip` (each: program, then its
/// arguments). `fogu mcu toolchain install` runs them.
pub fn install_steps(chip: &Chip) -> Vec<Vec<String>> {
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    match chip.family {
        Family::Avr => vec![v(&["rustup", "toolchain", "install", "nightly", "--component", "rust-src"])],
        Family::Esp32 => {
            let mut steps = Vec::new();
            if which("espup").is_none() {
                steps.push(v(&["cargo", "install", "espup", "--locked"]));
            }
            steps.push(v(&["espup", "install", "--targets", "esp32"]));
            steps
        }
        _ => vec![v(&["rustup", "target", "add", chip.target()])],
    }
}

/// Is the toolchain of `chip` ready? `Err` says what is missing.
pub fn toolchain_status(chip: &Chip) -> Result<(), String> {
    preflight(chip).map(|_| ()).map_err(|e| e.lines().next().unwrap_or("not installed").to_string())
}

/// Installs the toolchain of `chip` (nothing to do when it is already there).
pub fn install_toolchain(chip: &Chip) -> Result<(), String> {
    if preflight(chip).is_ok() {
        return Ok(());
    }
    if which("rustup").is_none() {
        return Err("rustup was not found: install Rust from https://rustup.rs first (it brings rustup and cargo)".into());
    }
    for step in install_steps(chip) {
        println!("$ {}", step.join(" "));
        let status = Command::new(&step[0])
            .args(&step[1..])
            .status()
            .map_err(|e| format!("cannot run {}: {}", step[0], e))?;
        if !status.success() {
            return Err(format!("'{}' failed ({})", step.join(" "), status));
        }
    }
    preflight(chip).map(|_| ())
}

/// What to install for a chip, as shell commands (the same on Windows).
pub fn install_hint(chip: &Chip) -> String {
    match chip.family {
        Family::Avr => "rustup toolchain install nightly --component rust-src\n  \
             (the AVR firmware links with rust-lld from the nightly toolchain: avr-gcc is not needed)"
            .into(),
        Family::Esp32 => "cargo install espup --locked     (or download espup from https://github.com/esp-rs/espup/releases)\n  \
             espup install --targets esp32\n  \
             (fogu-mcu finds the Xtensa linker espup installs; no need to source export-esp.sh)"
            .into(),
        _ => format!("rustup target add {}", chip.target()),
    }
}

fn rustc_sysroot(toolchain: Option<&str>) -> Result<PathBuf, String> {
    let mut cmd = Command::new("rustc");
    if let Some(t) = toolchain {
        cmd.arg(format!("+{}", t));
    }
    cmd.arg("--print").arg("sysroot").env_remove("RUSTUP_TOOLCHAIN").env_remove("RUSTC");
    let out = cmd.output().map_err(|e| format!("cannot run rustc: {} (install Rust from https://rustup.rs)", e))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

/// The Xtensa GCC (linker) espup put inside the esp toolchain:
/// `<sysroot>/xtensa-esp-elf/<version>/xtensa-esp-elf/bin`.
fn xtensa_gcc_dir(sysroot: &Path) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(sysroot.join("xtensa-esp-elf"))
        .ok()?
        .flatten()
        .map(|e| e.path().join("xtensa-esp-elf").join("bin"))
        .filter(|d| d.join(if cfg!(windows) { "xtensa-esp32-elf-gcc.exe" } else { "xtensa-esp32-elf-gcc" }).is_file())
        .collect();
    found.sort();
    found.pop()
}

/// Checks that the Rust toolchain and target for `chip` are installed, so a
/// missing piece is reported with the command that installs it instead of a
/// page of cargo errors. Returns a directory to put in front of PATH (the
/// Xtensa linker), if one is needed.
pub fn preflight(chip: &Chip) -> Result<Option<PathBuf>, String> {
    let missing = |what: String| {
        format!("{}\n\nInstall it with:\n  fogu mcu toolchain install {}\nor by hand:\n  {}", what, chip.name, install_hint(chip))
    };
    let sysroot = match rustc_sysroot(chip.toolchain()) {
        Ok(s) => s,
        Err(e) if chip.toolchain().is_some() => {
            return Err(missing(format!(
                "the '{}' Rust toolchain is needed for the {} and is not installed ({})",
                chip.toolchain().unwrap(),
                chip.display_name(),
                e.lines().next().unwrap_or("")
            )));
        }
        Err(e) => return Err(format!("{}\n\nInstall Rust from https://rustup.rs, then: {}", e, install_hint(chip))),
    };
    let lib = sysroot.join("lib").join("rustlib");
    match chip.family {
        Family::Avr | Family::Esp32 => {
            // tier-3 targets: core is compiled from source
            if !lib.join("src").join("rust").join("library").join("core").is_dir() {
                return Err(missing(format!(
                    "the {} toolchain has no rust-src (needed to build core for {})",
                    chip.toolchain().unwrap(),
                    chip.target()
                )));
            }
            if chip.family == Family::Esp32 && which("xtensa-esp32-elf-gcc").is_none() {
                // not on PATH (export-esp.sh not sourced): use the one espup installed
                return match xtensa_gcc_dir(&sysroot) {
                    Some(d) => Ok(Some(d)),
                    None => Err(missing("the Xtensa linker (xtensa-esp32-elf-gcc) was not found: run espup install".into())),
                };
            }
        }
        _ => {
            if !lib.join(chip.target()).is_dir() {
                return Err(missing(format!("the Rust target {} is not installed", chip.target())));
            }
        }
    }
    Ok(None)
}

fn which(prog: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: &[&str] = if cfg!(windows) { &[".exe", ""] } else { &[""] };
    for dir in std::env::split_paths(&path) {
        for e in exts {
            let p = dir.join(format!("{}{}", prog, e));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Compiles `src` (a .fg file) and writes the board's files next to `out`.
pub fn build(src: &Path, out: &Path, chip: &Chip, board: &Board, verbose: bool) -> Result<Built, String> {
    let source = std::fs::read_to_string(src).map_err(|e| format!("{}: {}", src.display(), e))?;
    let file = src.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
    // modules imported with a relative path are read from the program's folder
    let output = compiler::compile_at(&source, &file, Some(src.parent().unwrap_or(Path::new(""))), chip, board)?;
    let extra_path = preflight(chip)?;
    // one build at a time per cache: the crates and target/ are shared
    let _lock = lock_cache()?;
    let dir = write_crate(&output.main_rs, chip, board, &output.features)?;

    let target_dir = cache_dir().join("target");
    let mut cmd;
    if let Some(tc) = chip.toolchain() {
        // through the rustup proxy, which selects the toolchain
        cmd = Command::new("cargo");
        cmd.arg(format!("+{}", tc));
    } else {
        cmd = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    }
    cmd.arg("build").arg("--release").arg("--target").arg(chip.target());
    if !verbose {
        cmd.arg("--quiet");
    }
    cmd.current_dir(&dir).env("CARGO_TARGET_DIR", &target_dir);
    if let Some(d) = extra_path {
        let mut paths = vec![d];
        paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
        cmd.env("PATH", std::env::join_paths(paths).map_err(|e| e.to_string())?);
    }
    // a RUSTFLAGS from the environment would replace the linker script flag;
    // RUSTUP_TOOLCHAIN / RUSTC from an outer cargo would pick the wrong compiler
    cmd.env_remove("RUSTFLAGS").env_remove("CARGO_ENCODED_RUSTFLAGS").env_remove("RUSTUP_TOOLCHAIN").env_remove("RUSTC");
    let res = cmd
        .output()
        .map_err(|e| format!("cannot run cargo: {} (install Rust from https://rustup.rs, then: {})", e, install_hint(chip)))?;
    if verbose {
        eprint!("{}", String::from_utf8_lossy(&res.stderr));
    }
    if !res.status.success() {
        let stderr = String::from_utf8_lossy(&res.stderr);
        let mut msg = format!("building the firmware failed (crate in {}):\n{}", dir.display(), stderr);
        if stderr.contains("target may not be installed") || stderr.contains("can't find crate for `core`") {
            msg.push_str(&format!("\nhint: {}", install_hint(chip)));
        }
        return Err(msg);
    }
    let elf_src = target_dir.join(chip.target()).join("release").join(if chip.family == Family::Avr { "fogu-app.elf" } else { "fogu-app" });
    let elf_bytes = std::fs::read(&elf_src).map_err(|e| format!("{}: {}", elf_src.display(), e))?;
    let ram_used = ram_usage(&elf_bytes);
    if let Some(d) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {}", d.display(), e))?;
    }
    let elf = out.with_extension("elf");
    std::fs::write(&elf, &elf_bytes).map_err(|e| format!("{}: {}", elf.display(), e))?;
    let write = |ext: &str, data: &[u8]| -> Result<PathBuf, String> {
        let p = out.with_extension(ext);
        std::fs::write(&p, data).map_err(|e| format!("{}: {}", p.display(), e))?;
        Ok(p)
    };

    let (img, program_size, files) = if chip.family.is_esp() {
        let (img, app) = esp::image_from_elf(&elf_bytes, chip)?;
        let bin = write("bin", &img.to_bin())?;
        (img, app, vec![bin, elf.clone()])
    } else {
        let img = image::from_elf(&elf_bytes)?;
        let size = img.size();
        let hex = write("hex", image::to_hex(&img).as_bytes())?;
        let bin = write("bin", &img.to_bin())?;
        let files = if chip.family == Family::Rp2040 {
            let u = write("uf2", &uf2::from_image(&img, uf2::FAMILY_RP2040))?;
            vec![u, bin, hex, elf.clone()]
        } else if chip.family == Family::Avr {
            vec![hex, bin, elf.clone()]
        } else {
            vec![hex, bin, elf.clone()]
        };
        (img, size, files)
    };
    let summary = check(&img, chip, Some(board))?;
    let code_size = if chip.family.is_esp() { code_usage(&elf_bytes) } else { program_size as u64 };
    Ok(Built { files, image: img, program_size, summary, ram_used, code_size })
}

/// Checks an image for `chip` (start address, size, vector table or reset
/// vector, ESP layout) and describes it in one line.
pub fn check(img: &Image, chip: &Chip, board: Option<&Board>) -> Result<String, String> {
    match chip.family {
        Family::Esp32c3 | Family::Esp32 => esp::check(img, chip),
        Family::Avr => {
            let limit = match board.map(|b| b.flash) {
                Some(chips::FlashMethod::Stk500 { boot_bytes, .. }) => chip.flash_kb * 1024 - boot_bytes,
                _ => chip.flash_kb * 1024,
            };
            if img.start() != Some(0) {
                return Err("the image does not start at 0x0000 (the reset vector)".into());
            }
            if img.end().unwrap_or(0) > limit {
                return Err(format!("the image ({} bytes) does not fit in the {} bytes the bootloader leaves", img.size(), limit));
            }
            // the reset vector is `jmp k`: 0x940C | k bits, then the 16-bit word address
            let w = img.word(0).ok_or("no reset vector")?;
            let (op, k) = (w as u16, (w >> 16) as u16);
            if op & 0xFE0E != 0x940C {
                return Err(format!("the reset vector is not a JMP (0x{:04X})", op));
            }
            Ok(format!("reset vector: jmp 0x{:04X}; fits the {} bytes below the bootloader", k as u32 * 2, limit))
        }
        Family::F1 | Family::F4 | Family::Rp2040 => {
            let base = chip.flash_base();
            let flash = (base, chip.flash_kb * 1024);
            let ram = (chip.ram_base(), chip.ram_kb * 1024);
            if img.start() != Some(flash.0) {
                return Err(format!("the image does not start at 0x{:08X}", flash.0));
            }
            if img.end().unwrap_or(0) > flash.0 + flash.1 {
                return Err(format!("the image ({} bytes) does not fit in {} KB of flash", img.size(), chip.flash_kb));
            }
            let mut extra = String::new();
            let vectors = if chip.family == Family::Rp2040 {
                // 252 bytes of boot2 code + CRC32 (the boot ROM checks it)
                let boot2: Vec<u8> = (0..256).map(|i| img.word(base + (i & !3)).map(|w| w.to_le_bytes()[(i & 3) as usize]).unwrap_or(0xFF)).collect();
                let crc = crc32_mpeg2(&boot2[..252]);
                if crc.to_le_bytes() != boot2[252..256] {
                    return Err("the second-stage bootloader (boot2) in the first 256 bytes has a bad CRC".into());
                }
                extra.push_str("boot2 CRC OK; ");
                (base + 0x100, flash.1 - 0x100)
            } else {
                flash
            };
            let (sp, reset) = image::check_vectors(img, vectors, ram)?;
            Ok(format!("{}vector table: initial SP 0x{:08X}, reset 0x{:08X}", extra, sp, reset))
        }
    }
}

/// CRC-32/MPEG-2 (poly 0x04C11DB7, no reflection, init 0xFFFFFFFF), as the
/// RP2040 boot ROM computes over boot2.
pub fn crc32_mpeg2(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
        }
    }
    crc
}

/// Bytes the ELF loads (allocated sections with contents), without the
/// alignment placeholders (`*_dummy`) of the ESP linker scripts.
fn code_usage(elf: &[u8]) -> u64 {
    use object::{Object, ObjectSection, SectionFlags};
    let Ok(f) = object::File::parse(elf) else { return 0 };
    f.sections()
        .filter(|s| {
            let alloc = matches!(s.flags(), SectionFlags::Elf { sh_flags } if sh_flags & 0x2 != 0);
            // file_range: None for NOBITS (.bss, the dummies, the stack)
            alloc && s.file_range().is_some() && !s.name().unwrap_or("").contains("dummy")
        })
        .map(|s| s.size())
        .sum()
}

fn ram_usage(elf: &[u8]) -> u64 {
    use object::{Object, ObjectSection, SectionFlags};
    let Ok(f) = object::File::parse(elf) else { return 0 };
    f.sections()
        .filter(|s| {
            let name = s.name().unwrap_or("");
            if matches!(name, ".data" | ".bss" | ".uninit") {
                return true;
            }
            // ESP: .dram0.data / .dram0.bss / .rwdata…, not the stack
            let writable = matches!(s.flags(), SectionFlags::Elf { sh_flags } if sh_flags & 0x3 == 0x3);
            writable && !name.contains("stack") && (name.contains("data") || name.contains("bss"))
        })
        .map(|s| s.size())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_of_boot2() {
        // CRC-32/MPEG-2 check value
        assert_eq!(crc32_mpeg2(b"123456789"), 0x0376_E6E7);
    }

    #[test]
    fn generated_files_per_family() {
        let rp = chips::chip("rp2040").unwrap();
        let pico = chips::board("pico").unwrap();
        assert!(cargo_toml(rp, pico).contains("rp2040-boot2") && cargo_toml(rp, pico).contains("usbd-serial"));
        let mut uart = *pico;
        uart.console = Console::Uart;
        assert!(!cargo_toml(rp, &uart).contains("usbd-serial"));
        assert!(rt_rs(rp, &uart).contains("PL011") && rt_rs(rp, pico).contains("usbd_serial"));
        assert!(linker_files(rp)[0].1.contains("BOOT2 : ORIGIN = 0x10000000"));
        assert!(config_toml(rp).contains("thumbv6m-none-eabi"));
        assert!(compiler::board_rs(rp, pico).contains("rp2040_boot2::BOOT_LOADER_W25Q080") && rt_rs(rp, pico).contains("fn print_int"));
        let avr = chips::chip("atmega328p").unwrap();
        assert!(config_toml(avr).contains("linker=rust-lld") && config_toml(avr).contains("build-std"));
        assert!(toolchain_toml(avr).unwrap().contains("nightly"));
        assert_eq!(linker_files(avr)[0].0, "avr.x");
        let c3 = chips::chip("esp32c3").unwrap();
        let c3b = chips::board("esp32c3-devkitm").unwrap();
        assert!(cargo_toml(c3, c3b).contains("\"esp32c3\""));
        assert!(config_toml(c3).contains("linkall.x"));
        let f4 = chips::chip("f401re").unwrap();
        let nucleo = chips::board("nucleo-f401re").unwrap();
        assert!(cargo_toml(f4, nucleo).contains("cortex-m-rt") && !cargo_toml(f4, nucleo).contains("boot2"));
        assert!(toolchain_toml(f4).is_none());
        let net = Features { net: true, display: true, ..Features::default() };
        assert!(cargo_toml_with(c3, c3b, &net).contains("esp-radio") && cargo_toml_with(c3, c3b, &net).contains("mipidsi"));
        assert!(cargo_toml_with(c3, c3b, &net).contains("[profile.release.package.esp-radio]\nopt-level = 3"));
        assert!(!cargo_toml(c3, c3b).contains("esp-radio") && !rt_rs(c3, c3b).contains("fn net_poll"));
        assert!(rt_rs_with(c3, c3b, &net).contains("fn net_poll") && rt_rs_with(c3, c3b, &net).contains("fn touch_poll"));
        let esp = chips::chip("esp32").unwrap();
        assert!(config_toml(esp).contains("build-std = [\"core\", \"alloc\"]"));
        assert!(rt_rs(esp, chips::board("esp32-devkitc").unwrap()).contains("GPIO36") && rt_rs(c3, c3b).contains("USB-Serial-JTAG"));
    }

    #[test]
    fn cache_lock_excludes_a_second_holder() {
        let dir = std::env::temp_dir().join(format!("fogu-mcu-lock-{}", std::process::id()));
        // SAFETY of the test: FOGU_MCU_HOME is only read by cache_dir(), in this test
        unsafe { std::env::set_var("FOGU_MCU_HOME", &dir) };
        let first = lock_cache().unwrap();
        let other = std::fs::OpenOptions::new().write(true).open(dir.join("build.lock")).unwrap();
        assert!(matches!(other.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
        drop(first);
        assert!(other.try_lock().is_ok());
        unsafe { std::env::remove_var("FOGU_MCU_HOME") };
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The fogufs core (`runtime/fs_core.rs`) on a RAM flash that enforces what a
/// real one does: 4-byte aligned programs, bits only from 1 to 0, erases per unit.
#[cfg(test)]
mod fs_core_tests {
    #![allow(dead_code)]
    include!("../runtime/fs_core.rs");

    struct Ram {
        mem: Vec<u8>,
        unit: u32,
        erases: [u32; 2],
    }
    impl FlashDev for Ram {
        fn read(&mut self, off: u32, buf: &mut [u8]) {
            buf.copy_from_slice(&self.mem[off as usize..off as usize + buf.len()]);
        }
        fn program(&mut self, off: u32, data: &[u8]) -> bool {
            assert!(off % 4 == 0, "unaligned program at {}", off);
            for (i, &b) in data.iter().enumerate() {
                let m = &mut self.mem[off as usize + i];
                assert_eq!(*m & b, b, "bit 0→1 at {} (was {:02x}, writing {:02x})", off as usize + i, *m, b);
                *m = b;
            }
            true
        }
        fn erase_unit(&mut self, u: u32) -> bool {
            let a = (u * self.unit) as usize;
            self.mem[a..a + self.unit as usize].fill(0xFF);
            self.erases[u as usize] += 1;
            true
        }
    }

    fn fs(unit: u32) -> Fs<Ram> {
        Fs::new(Ram { mem: vec![0xFF; 2 * unit as usize], unit, erases: [0; 2] }, unit)
    }

    fn text(f: &mut Fs<Ram>, name: &[u8]) -> Option<String> {
        let mut buf = [0u8; 600];
        let n = f.size(name)? as usize;
        let k = f.read(name, 0, &mut buf[..n]);
        Some(String::from_utf8_lossy(&buf[..k]).into_owned())
    }

    #[test]
    fn write_read_remove_list() {
        let mut f = fs(2048);
        assert!(f.mount());
        assert!(f.write(b"/a.txt", b"hello"));
        assert!(f.write(b"boot", b"7"));
        assert_eq!(text(&mut f, b"/a.txt").as_deref(), Some("hello"));
        assert!(f.write(b"/a.txt", b"hello world"));
        assert_eq!(text(&mut f, b"/a.txt").as_deref(), Some("hello world"));
        assert_eq!(f.size(b"boot"), Some(1));
        assert_eq!(f.count(b"/"), 1);
        assert_eq!(f.count(b""), 2);
        let mut out = [0u8; NAME_MAX];
        assert_eq!(f.nth(0, b"/", &mut out), Some(6));
        assert_eq!(&out[..6], b"/a.txt");
        assert!(f.remove(b"/a.txt"));
        assert!(f.find(b"/a.txt").is_none());
        assert_eq!(f.count(b"/"), 0);
        assert!(!f.remove(b"/a.txt"));
        // a partial read at an offset
        let mut b = [0u8; 2];
        assert!(f.write(b"/b", b"0123456789"));
        assert_eq!(f.read(b"/b", 8, &mut b), 2);
        assert_eq!(&b, b"89");
        // names too long or empty are refused
        assert!(!f.write(b"", b"x"));
        assert!(!f.write(&[b'n'; NAME_MAX + 1], b"x"));
    }

    #[test]
    fn collects_when_full_and_survives_a_reset() {
        let mut f = fs(1024);
        assert!(f.mount());
        for i in 0..200u32 {
            let v = format!("value {}", i);
            assert!(f.write(b"counter", v.as_bytes()), "write {}", i);
            assert!(f.write(b"/log", b"some log text that takes a bit of room"));
        }
        assert_eq!(text(&mut f, b"counter").as_deref(), Some("value 199"));
        assert!(f.dev.erases[0] + f.dev.erases[1] >= 2, "no garbage collection happened");
        // the other unit was erased, the live records moved: two names, no garbage
        assert_eq!(f.count(b""), 2);
        // a "reset": a new Fs over the same flash finds the newest unit
        let mem = f.dev.mem.clone();
        let mut g = Fs::new(Ram { mem, unit: 1024, erases: [0; 2] }, 1024);
        assert!(g.mount());
        assert_eq!(text(&mut g, b"counter").as_deref(), Some("value 199"));
        assert_eq!(text(&mut g, b"/log").as_deref(), Some("some log text that takes a bit of room"));
    }

    #[test]
    fn an_interrupted_write_is_ignored() {
        let mut f = fs(1024);
        assert!(f.mount());
        assert!(f.write(b"k", b"one"));
        // simulate a reset after the body of a second record was written but not its header:
        // the body is there, the header word still 0xFFFFFFFF
        let end = f.free();
        let at = (1024 - end) as usize;
        f.dev.mem[at + 4..at + 4 + 1].copy_from_slice(b"k");
        f.dev.mem[at + 5..at + 8].copy_from_slice(b"two");
        let mem = f.dev.mem.clone();
        let mut g = Fs::new(Ram { mem, unit: 1024, erases: [0; 2] }, 1024);
        assert!(g.mount());
        assert_eq!(text(&mut g, b"k").as_deref(), Some("one"));
        // and it keeps working: the next write goes after the valid records
        assert!(g.write(b"k", b"three"));
        assert_eq!(text(&mut g, b"k").as_deref(), Some("three"));
    }

    #[test]
    fn a_record_larger_than_the_unit_is_refused() {
        let mut f = fs(256);
        assert!(f.mount());
        assert!(!f.write(b"/big", &[1u8; 300]));
        assert!(f.write(b"/ok", &[1u8; 100]));
        assert!(f.write(b"/ok", &[2u8; 100]));
        assert!(f.write(b"/ok", &[3u8; 100])); // collects
        assert_eq!(f.size(b"/ok"), Some(100));
    }
}
