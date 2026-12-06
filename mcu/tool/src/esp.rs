//! Espressif chips (ESP32-C3, ESP32): the flash image and the ROM bootloader,
//! through the `espflash` crate used as a library.
//!
//! An ESP chip boots the ESP-IDF second-stage bootloader at flash offset 0x0
//! (0x1000 on the ESP32), which reads the partition table at 0x8000 and starts
//! the app at 0x10000. `espflash` provides the bootloader binaries and turns the
//! ELF into an ESP app image; flashing speaks the ROM bootloader's SLIP
//! protocol (with its flasher stub) and resets the chip into download mode with
//! DTR/RTS, like `espflash flash` and `esptool.py`.

use crate::chips::{Chip, Family};
use crate::image::{Image, Segment};
use espflash::connection::{Connection, ResetAfterOperation, ResetBeforeOperation};
use espflash::flasher::{FlashData, FlashSettings, Flasher};
use espflash::image_format::idf::IdfBootloaderFormat;
use espflash::target::{Chip as EspChip, ProgressCallbacks, XtalFrequency};
use std::borrow::Cow;
use std::time::Instant;

fn esp_chip(chip: &Chip) -> Result<EspChip, String> {
    match chip.family {
        Family::Esp32c3 => Ok(EspChip::Esp32c3),
        Family::Esp32 => Ok(EspChip::Esp32),
        _ => Err(format!("{} is not an Espressif chip", chip.display_name())),
    }
}

/// The three things written to flash: bootloader, partition table, app.
/// Returns the image (segments at flash offsets) and the app size.
pub fn image_from_elf(elf: &[u8], chip: &Chip) -> Result<(Image, usize), String> {
    let c = esp_chip(chip)?;
    let data = FlashData::new(FlashSettings::default(), 0, None, c, XtalFrequency::_40Mhz);
    let fmt = IdfBootloaderFormat::new(elf, &data, None, None, None, None)
        .map_err(|e| format!("making the ESP app image: {}", e))?;
    let mut img = Image { segments: vec![], entry: None };
    let mut app = 0;
    for s in fmt.flash_segments() {
        if s.addr >= 0x1_0000 {
            app = s.data.len();
        }
        img.segments.push(Segment { addr: s.addr, data: s.data.into_owned() });
    }
    img.normalize()?;
    Ok((img, app))
}

/// Checks an image for an ESP chip: the second-stage bootloader where the ROM
/// looks for it, and an app image header (magic 0xE9) at 0x10000.
pub fn check(img: &Image, chip: &Chip) -> Result<String, String> {
    let boot = if chip.family == Family::Esp32 { 0x1000 } else { 0x0 };
    let byte = |addr: u32| {
        img.segments
            .iter()
            .find(|s| addr >= s.addr && ((addr - s.addr) as usize) < s.data.len())
            .map(|s| s.data[(addr - s.addr) as usize])
    };
    if byte(boot) != Some(0xE9) {
        return Err(format!("no ESP bootloader image (magic 0xE9) at 0x{:X}", boot));
    }
    if byte(0x8000) != Some(0xAA) {
        return Err("no partition table at 0x8000".into());
    }
    if byte(0x1_0000) != Some(0xE9) {
        return Err("no ESP app image (magic 0xE9) at 0x10000".into());
    }
    // the chip ID in the extended header (offset 12, 16 bits)
    let id = |a: u32| Some(u16::from_le_bytes([byte(a + 12)?, byte(a + 13)?]));
    let want: u16 = if chip.family == Family::Esp32 { 0 } else { 5 };
    if id(0x1_0000) != Some(want) {
        return Err(format!("the app image is for another chip (chip ID {:?}, expected {})", id(0x1_0000), want));
    }
    Ok(format!("ESP-IDF layout: bootloader 0x{:X}, partition table 0x8000, app 0x10000 (chip ID {})", boot, want))
}

struct Progress {
    addr: u32,
    total: usize,
}

impl ProgressCallbacks for Progress {
    fn init(&mut self, addr: u32, total: usize) {
        self.addr = addr;
        self.total = total;
        eprint!("\rwriting 0x{:05X}: 0/{}", addr, total);
    }
    fn update(&mut self, current: usize) {
        eprint!("\rwriting 0x{:05X}: {}/{}", self.addr, current, self.total);
    }
    fn verifying(&mut self) {
        eprint!("  verifying");
    }
    fn finish(&mut self, skipped: bool) {
        eprintln!("{}", if skipped { "  unchanged, skipped" } else { "  done" });
    }
}

pub const HELP: &str = "\
The ESP ROM bootloader did not answer. Check the port (fogu-mcu ports), close other
programs using it (serial monitors, Arduino IDE), and if the board has no auto-reset
circuit: hold BOOT, press and release RESET (EN), release BOOT, then run the command again.";

fn connect(port: &str, chip: &Chip, baud: Option<u32>, verify: bool) -> Result<Flasher, String> {
    let c = esp_chip(chip)?;
    let info = serialport::available_ports()
        .ok()
        .and_then(|ps| ps.into_iter().find(|p| p.port_name.eq_ignore_ascii_case(port)))
        .and_then(|p| match p.port_type {
            serialport::SerialPortType::UsbPort(u) => Some(u),
            _ => None,
        })
        .unwrap_or(serialport::UsbPortInfo { vid: 0, pid: 0, serial_number: None, manufacturer: None, product: None });
    let serial = serialport::new(port, 115_200)
        .flow_control(serialport::FlowControl::None)
        .open_native()
        .map_err(|e| format!("cannot open {}: {}", port, e))?;
    let conn = Connection::new(serial, info, ResetAfterOperation::HardReset, ResetBeforeOperation::DefaultReset, 115_200);
    eprintln!("connecting to the ESP ROM bootloader on {} (reset by DTR/RTS)…", port);
    Flasher::connect(conn, true, verify, true, Some(c), baud).map_err(|e| format!("{}\n\n{}", e, HELP))
}

/// Prints the chip, revision, flash size and MAC address.
pub fn detect(port: &str, chip: &Chip) -> Result<(), String> {
    let mut f = connect(port, chip, None, false)?;
    let info = f.device_info().map_err(|e| e.to_string())?;
    println!("chip: {}", info.chip);
    if let Some((major, minor)) = info.revision {
        println!("revision: v{}.{}", major, minor);
    }
    println!("crystal: {}", info.crystal_frequency);
    println!("flash size: {}", info.flash_size);
    if !info.features.is_empty() {
        println!("features: {}", info.features.join(", "));
    }
    if let Some(mac) = info.mac_address {
        println!("MAC address: {}", mac);
    }
    let c = f.chip();
    f.connection().reset_after(true, c).map_err(|e| e.to_string())?;
    Ok(())
}

/// Writes the segments (bootloader, partition table, app — or one merged .bin
/// at 0x0), verifies them and resets the chip so the program runs.
pub fn flash(port: &str, img: &Image, chip: &Chip, baud: Option<u32>, verify: bool) -> Result<(), String> {
    if img.segments.is_empty() {
        return Err("empty image".into());
    }
    let mut f = connect(port, chip, baud, verify)?;
    println!("connected: {}{}", f.chip(), baud.map(|b| format!(" at {} baud", b)).unwrap_or_default());
    let segs: Vec<espflash::image_format::Segment> = img
        .segments
        .iter()
        .map(|s| {
            let mut data = s.data.clone();
            while data.len() % 4 != 0 {
                data.push(0xFF);
            }
            espflash::image_format::Segment { addr: s.addr, data: Cow::Owned(data) }
        })
        .collect();
    let t = Instant::now();
    f.write_bins_to_flash(&segs, &mut Progress { addr: 0, total: 0 }).map_err(|e| e.to_string())?;
    let secs = t.elapsed().as_secs_f64();
    println!("wrote {} bytes in {:.1}s ({:.0} KB/s){}", img.size(), secs, img.size() as f64 / 1024.0 / secs.max(0.001), if verify { ", verified" } else { "" });
    let c = f.chip();
    f.connection().reset_after(true, c).map_err(|e| e.to_string())?;
    println!("reset: the program is running");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chips;

    /// A fake flash layout: image headers with the given chip ID.
    fn layout(boot: u32, chip_id: u16) -> Image {
        let header = |id: u16| {
            let mut h = vec![0xE9, 3, 2, 0x20, 0, 0, 0, 0, 0xEE, 0, 0, 0];
            h.extend(id.to_le_bytes());
            h.extend([0u8; 18]);
            h
        };
        let mut img = Image {
            segments: vec![
                Segment { addr: boot, data: header(chip_id) },
                Segment { addr: 0x8000, data: vec![0xAA, 0x50, 1, 0] },
                Segment { addr: 0x1_0000, data: header(chip_id) },
            ],
            entry: None,
        };
        img.normalize().unwrap();
        img
    }

    #[test]
    fn checks_the_layout() {
        let c3 = chips::chip("esp32c3").unwrap();
        let e = chips::chip("esp32").unwrap();
        assert!(check(&layout(0, 5), c3).unwrap().contains("bootloader 0x0"));
        assert!(check(&layout(0x1000, 0), e).unwrap().contains("bootloader 0x1000"));
        // an ESP32 image on a C3, and the C3 layout on an ESP32
        assert!(check(&layout(0, 0), c3).unwrap_err().contains("another chip"));
        assert!(check(&layout(0, 5), e).unwrap_err().contains("0x1000"));
        let mut no_app = layout(0, 5);
        no_app.segments.pop();
        assert!(check(&no_app, c3).unwrap_err().contains("0x10000"));
        // a merged .bin read back from a file is the same check
        let flat = Image::from_bin(0, layout(0, 5).to_bin());
        assert!(check(&flat, c3).is_ok());
    }

    #[test]
    fn rejects_other_chips() {
        assert!(image_from_elf(&[], chips::chip("f401re").unwrap()).is_err());
    }
}
