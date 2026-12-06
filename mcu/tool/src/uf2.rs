//! UF2 files and the RP2040 boot ROM drive.
//!
//! UF2 (https://github.com/microsoft/uf2) is a file of 512-byte blocks, each
//! carrying 256 bytes for one flash address. Holding BOOTSEL while plugging a
//! Pico in starts the boot ROM's USB drive `RPI-RP2` (with `INFO_UF2.TXT` and
//! `INDEX.HTM`); copying a .uf2 to it programs the flash and reboots the chip.

use crate::image::Image;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const MAGIC_START0: u32 = 0x0A32_4655; // "UF2\n"
pub const MAGIC_START1: u32 = 0x9E5D_5157;
pub const MAGIC_END: u32 = 0x0AB1_6F30;
pub const FLAG_FAMILY_ID: u32 = 0x0000_2000;
pub const FAMILY_RP2040: u32 = 0xE48B_FF56;
const PAYLOAD: usize = 256;

/// The image as UF2 blocks of 256 bytes. Blocks are aligned to 256 bytes;
/// bytes the image does not cover inside a block are 0xFF.
pub fn from_image(img: &Image, family: u32) -> Vec<u8> {
    // the 256-byte pages touched by the image, in order
    let mut pages: Vec<u32> = vec![];
    for s in &img.segments {
        let first = s.addr / PAYLOAD as u32;
        let last = (s.addr + s.data.len() as u32).div_ceil(PAYLOAD as u32);
        for p in first..last {
            if pages.last() != Some(&p) {
                pages.push(p);
            }
        }
    }
    let total = pages.len() as u32;
    let mut out = Vec::with_capacity(pages.len() * 512);
    for (i, p) in pages.iter().enumerate() {
        let addr = p * PAYLOAD as u32;
        let mut data = [0xFFu8; PAYLOAD];
        for s in &img.segments {
            let (s0, s1) = (s.addr, s.addr + s.data.len() as u32);
            let (a, b) = (addr.max(s0), (addr + PAYLOAD as u32).min(s1));
            if a < b {
                data[(a - addr) as usize..(b - addr) as usize].copy_from_slice(&s.data[(a - s0) as usize..(b - s0) as usize]);
            }
        }
        let mut block = [0u8; 512];
        let words = [MAGIC_START0, MAGIC_START1, FLAG_FAMILY_ID, addr, PAYLOAD as u32, i as u32, total, family];
        for (k, w) in words.iter().enumerate() {
            block[k * 4..k * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        block[32..32 + PAYLOAD].copy_from_slice(&data);
        block[508..512].copy_from_slice(&MAGIC_END.to_le_bytes());
        out.extend_from_slice(&block);
    }
    out
}

/// Reads a UF2 file back into an image (checks the magic numbers).
pub fn to_image(bytes: &[u8]) -> Result<Image, String> {
    if bytes.is_empty() || bytes.len() % 512 != 0 {
        return Err("a UF2 file is a whole number of 512-byte blocks".into());
    }
    let mut img = Image::default();
    for (i, b) in bytes.chunks(512).enumerate() {
        let w = |k: usize| u32::from_le_bytes(b[k * 4..k * 4 + 4].try_into().unwrap());
        if w(0) != MAGIC_START0 || w(1) != MAGIC_START1 || u32::from_le_bytes(b[508..512].try_into().unwrap()) != MAGIC_END {
            return Err(format!("block {}: bad UF2 magic", i));
        }
        let (addr, len) = (w(3), w(4) as usize);
        if len > 476 {
            return Err(format!("block {}: payload of {} bytes", i, len));
        }
        img.segments.push(crate::image::Segment { addr, data: b[32..32 + len].to_vec() });
    }
    img.normalize()?;
    Ok(img)
}

// ---- the RPI-RP2 drive -------------------------------------------------------

fn is_rp2_drive(root: &Path) -> bool {
    root.join("INFO_UF2.TXT").is_file()
        && std::fs::read_to_string(root.join("INFO_UF2.TXT")).is_ok_and(|t| t.contains("RP2"))
}

/// UF2 boot drives of RP2040 boards (root path, model from INFO_UF2.TXT).
pub fn find() -> Vec<(PathBuf, String)> {
    crate::msd::roots()
        .into_iter()
        .filter(|r| is_rp2_drive(r))
        .map(|r| {
            let info = std::fs::read_to_string(r.join("INFO_UF2.TXT")).unwrap_or_default();
            let model = info
                .lines()
                .find_map(|l| l.strip_prefix("Model:").map(|m| m.trim().to_string()))
                .unwrap_or_else(|| "RP2040 boot drive".into());
            (r, model)
        })
        .collect()
}

pub fn resolve(drive: Option<&str>) -> Result<PathBuf, String> {
    if let Some(d) = drive {
        let p = crate::msd::drive_path(d);
        if !is_rp2_drive(&p) {
            return Err(format!("{} is not an RPI-RP2 drive (no INFO_UF2.TXT)", p.display()));
        }
        return Ok(p);
    }
    let found = find();
    match found.len() {
        0 => Err("no RPI-RP2 drive found: unplug the Pico, hold BOOTSEL, plug it in again and release BOOTSEL (or pass --drive E:)".into()),
        1 => Ok(found[0].0.clone()),
        _ => Err(format!(
            "several RPI-RP2 drives: {} (pick one with --drive)",
            found.iter().map(|(p, _)| p.display().to_string()).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// Copies the UF2 to the drive; the boot ROM programs it and reboots into the
/// program, which makes the drive disappear.
pub fn flash(drive: &Path, name: &str, uf2: &[u8]) -> Result<(), String> {
    let dest = drive.join(name);
    {
        let mut f = std::fs::File::create(&dest).map_err(|e| format!("{}: {}", dest.display(), e))?;
        f.write_all(uf2).map_err(|e| format!("{}: {}", dest.display(), e))?;
        // the drive may vanish before the close completes: that is success
        let _ = f.sync_all();
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if !is_rp2_drive(drive) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err("the RPI-RP2 drive is still there after 10 s: the UF2 was not accepted (wrong chip family or a damaged file?)".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Segment;

    fn word(b: &[u8], k: usize) -> u32 {
        u32::from_le_bytes(b[k * 4..k * 4 + 4].try_into().unwrap())
    }

    #[test]
    fn blocks() {
        // 300 bytes at the flash base + 10 bytes in a later page
        let img = Image {
            segments: vec![
                Segment { addr: 0x1000_0000, data: (0..300).map(|i| i as u8).collect() },
                Segment { addr: 0x1000_0400, data: vec![7; 10] },
            ],
            entry: None,
        };
        let u = from_image(&img, FAMILY_RP2040);
        assert_eq!(u.len(), 3 * 512);
        let b0 = &u[0..512];
        assert_eq!(word(b0, 0), 0x0A32_4655);
        assert_eq!(word(b0, 1), 0x9E5D_5157);
        assert_eq!(word(b0, 2), 0x2000);
        assert_eq!(word(b0, 3), 0x1000_0000);
        assert_eq!(word(b0, 4), 256);
        assert_eq!(word(b0, 5), 0);
        assert_eq!(word(b0, 6), 3);
        assert_eq!(word(b0, 7), 0xE48B_FF56);
        assert_eq!(&b0[508..], &[0x30, 0x6F, 0xB1, 0x0A]);
        assert_eq!(b0[32 + 255], 255);
        let b1 = &u[512..1024];
        assert_eq!(word(b1, 3), 0x1000_0100);
        assert_eq!(b1[32 + 43], 43); // byte 299
        assert_eq!(b1[32 + 44], 0xFF); // padding
        let b2 = &u[1024..];
        assert_eq!((word(b2, 3), word(b2, 5)), (0x1000_0400, 2));
        // reading it back gives the image, padded to whole pages
        let back = to_image(&u).unwrap();
        assert_eq!(back.segments.len(), 2);
        assert_eq!(&back.segments[0].data[..300], &img.segments[0].data[..]);
        assert_eq!(back.segments[1].addr, 0x1000_0400);
    }

    #[test]
    fn rejects_garbage() {
        assert!(to_image(&[0u8; 512]).is_err());
        assert!(to_image(&[0u8; 100]).is_err());
    }

    #[test]
    fn detects_a_fake_drive() {
        let d = std::env::temp_dir().join(format!("fogu-mcu-rp2-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(!is_rp2_drive(&d));
        std::fs::write(d.join("INFO_UF2.TXT"), "UF2 Bootloader v3.0\nModel: Raspberry Pi RP2\nBoard-ID: RPI-RP2\n").unwrap();
        assert!(is_rp2_drive(&d));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
