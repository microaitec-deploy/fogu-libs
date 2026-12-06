//! Firmware images: ELF → loadable segments, Intel HEX writer/reader, raw .bin.

use object::elf::{FileHeader32, PT_LOAD};
use object::read::elf::{FileHeader, ProgramHeader};
use object::Endianness;

/// A contiguous block of bytes at an address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub addr: u32,
    pub data: Vec<u8>,
}

/// What is programmed into flash (sorted, non-overlapping segments).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Image {
    pub segments: Vec<Segment>,
    /// Entry point (start address record), if known.
    pub entry: Option<u32>,
}

impl Image {
    pub fn start(&self) -> Option<u32> {
        self.segments.first().map(|s| s.addr)
    }
    pub fn end(&self) -> Option<u32> {
        self.segments.last().map(|s| s.addr + s.data.len() as u32)
    }
    pub fn size(&self) -> usize {
        self.segments.iter().map(|s| s.data.len()).sum()
    }

    /// Sorts and merges touching segments.
    pub fn normalize(&mut self) -> Result<(), String> {
        self.segments.retain(|s| !s.data.is_empty());
        self.segments.sort_by_key(|s| s.addr);
        let mut out: Vec<Segment> = Vec::new();
        for s in self.segments.drain(..) {
            if let Some(last) = out.last_mut() {
                let last_end = last.addr as u64 + last.data.len() as u64;
                if (s.addr as u64) < last_end {
                    return Err(format!("overlapping data at 0x{:08X}", s.addr));
                }
                if s.addr as u64 == last_end {
                    last.data.extend_from_slice(&s.data);
                    continue;
                }
            }
            out.push(s);
        }
        self.segments = out;
        Ok(())
    }

    /// One flat buffer from the first address to the last, gaps = 0xFF.
    pub fn to_bin(&self) -> Vec<u8> {
        let (Some(start), Some(end)) = (self.start(), self.end()) else {
            return vec![];
        };
        let mut out = vec![0xFF; (end - start) as usize];
        for s in &self.segments {
            let o = (s.addr - start) as usize;
            out[o..o + s.data.len()].copy_from_slice(&s.data);
        }
        out
    }

    pub fn from_bin(addr: u32, data: Vec<u8>) -> Image {
        Image { segments: vec![Segment { addr, data }], entry: None }
    }

    /// Reads the 32-bit little-endian word at `addr`, if it is in the image.
    pub fn word(&self, addr: u32) -> Option<u32> {
        for s in &self.segments {
            if addr >= s.addr && (addr as u64 + 4) <= s.addr as u64 + s.data.len() as u64 {
                let o = (addr - s.addr) as usize;
                return Some(u32::from_le_bytes(s.data[o..o + 4].try_into().unwrap()));
            }
        }
        None
    }
}

/// Loadable contents of a 32-bit ARM ELF, placed at their *load* (physical)
/// addresses — so initialised `.data` lands in flash right after `.rodata`,
/// exactly as objcopy -O ihex does.
pub fn from_elf(bytes: &[u8]) -> Result<Image, String> {
    let header = FileHeader32::<Endianness>::parse(bytes).map_err(|e| format!("not an ELF file: {}", e))?;
    let endian = header.endian().map_err(|e| e.to_string())?;
    if endian != Endianness::Little {
        return Err("big-endian ELF not supported".into());
    }
    let mut img = Image { segments: vec![], entry: Some(header.e_entry(endian)) };
    for ph in header.program_headers(endian, bytes).map_err(|e| e.to_string())? {
        if ph.p_type(endian) != PT_LOAD || ph.p_filesz(endian) == 0 {
            continue;
        }
        let data = ph.data(endian, bytes).map_err(|_| "truncated ELF segment".to_string())?;
        img.segments.push(Segment { addr: ph.p_paddr(endian), data: data.to_vec() });
    }
    img.normalize()?;
    Ok(img)
}

fn record(out: &mut String, kind: u8, addr: u16, data: &[u8]) {
    let mut sum: u8 = data.len() as u8;
    sum = sum.wrapping_add((addr >> 8) as u8).wrapping_add(addr as u8).wrapping_add(kind);
    out.push_str(&format!(":{:02X}{:04X}{:02X}", data.len(), addr, kind));
    for &b in data {
        out.push_str(&format!("{:02X}", b));
        sum = sum.wrapping_add(b);
    }
    out.push_str(&format!("{:02X}\n", sum.wrapping_neg()));
}

/// Intel HEX (I32HEX): 16-byte data records, type 04 records when the upper
/// 16 address bits change, type 05 for the entry point, type 01 at the end.
pub fn to_hex(img: &Image) -> String {
    let mut out = String::new();
    let mut upper: Option<u16> = None;
    for s in &img.segments {
        let mut addr = s.addr;
        let mut rest = &s.data[..];
        while !rest.is_empty() {
            let hi = (addr >> 16) as u16;
            if upper != Some(hi) {
                record(&mut out, 0x04, 0, &hi.to_be_bytes());
                upper = Some(hi);
            }
            // do not cross a 64 KB boundary inside a record
            let room = 0x1_0000 - (addr & 0xFFFF);
            let n = rest.len().min(16).min(room as usize);
            record(&mut out, 0x00, addr as u16, &rest[..n]);
            addr = addr.wrapping_add(n as u32);
            rest = &rest[n..];
        }
    }
    if let Some(e) = img.entry {
        record(&mut out, 0x05, 0, &e.to_be_bytes());
    }
    record(&mut out, 0x01, 0, &[]);
    out
}

/// Parses Intel HEX (record types 00–05); checks every checksum.
pub fn parse_hex(text: &str) -> Result<Image, String> {
    let mut img = Image::default();
    let mut base: u32 = 0;
    let mut eof = false;
    for (i, line) in text.lines().enumerate() {
        let ln = i + 1;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if eof {
            return Err(format!("line {}: data after the end-of-file record", ln));
        }
        let hex = line.strip_prefix(':').ok_or_else(|| format!("line {}: missing ':'", ln))?;
        if hex.len() % 2 != 0 || hex.len() < 10 {
            return Err(format!("line {}: bad record length", ln));
        }
        let bytes: Vec<u8> = (0..hex.len() / 2)
            .map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16))
            .collect::<Result<_, _>>()
            .map_err(|_| format!("line {}: not hexadecimal", ln))?;
        let n = bytes[0] as usize;
        if bytes.len() != n + 5 {
            return Err(format!("line {}: length field does not match", ln));
        }
        if bytes.iter().fold(0u8, |a, &b| a.wrapping_add(b)) != 0 {
            return Err(format!("line {}: bad checksum", ln));
        }
        let addr = u16::from_be_bytes([bytes[1], bytes[2]]) as u32;
        let data = &bytes[4..4 + n];
        match bytes[3] {
            0x00 => {
                let a = base.wrapping_add(addr);
                match img.segments.last_mut() {
                    Some(s) if s.addr as u64 + s.data.len() as u64 == a as u64 => s.data.extend_from_slice(data),
                    _ => img.segments.push(Segment { addr: a, data: data.to_vec() }),
                }
            }
            0x01 => eof = true,
            0x02 if n == 2 => base = (u16::from_be_bytes([data[0], data[1]]) as u32) << 4,
            0x04 if n == 2 => base = (u16::from_be_bytes([data[0], data[1]]) as u32) << 16,
            0x03 if n == 4 => {
                let cs = u16::from_be_bytes([data[0], data[1]]) as u32;
                let ip = u16::from_be_bytes([data[2], data[3]]) as u32;
                img.entry = Some((cs << 4) + ip);
            }
            0x05 if n == 4 => img.entry = Some(u32::from_be_bytes([data[0], data[1], data[2], data[3]])),
            t => return Err(format!("line {}: unsupported record type {:02X} (or bad length)", ln, t)),
        }
    }
    if !eof {
        return Err("missing end-of-file record".into());
    }
    img.normalize()?;
    Ok(img)
}

/// Checks the Cortex-M vector table at the start of flash: the initial stack
/// pointer must be in RAM and the reset vector must be a Thumb address in flash.
pub fn check_vectors(img: &Image, flash: (u32, u32), ram: (u32, u32)) -> Result<(u32, u32), String> {
    let sp = img.word(flash.0).ok_or("no vector table at the start of flash")?;
    let reset = img.word(flash.0 + 4).ok_or("no reset vector")?;
    if sp < ram.0 || sp > ram.0 + ram.1 || sp % 4 != 0 {
        return Err(format!("initial stack pointer 0x{:08X} is not in RAM", sp));
    }
    if reset & 1 == 0 {
        return Err(format!("reset vector 0x{:08X} is not a Thumb address (bit 0 clear)", reset));
    }
    if (reset & !1) < flash.0 || (reset & !1) >= flash.0 + flash.1 {
        return Err(format!("reset vector 0x{:08X} is outside flash", reset));
    }
    Ok((sp, reset))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_format() {
        // the classic example from the Intel HEX specification
        let mut s = String::new();
        record(&mut s, 0x00, 0x0100, &[0x21, 0x46, 0x01, 0x36, 0x01, 0x21, 0x47, 0x01, 0x36, 0x00, 0x7E, 0xFE, 0x09, 0xD2, 0x19, 0x01]);
        assert_eq!(s, ":10010000214601360121470136007EFE09D2190140\n");
        let mut e = String::new();
        record(&mut e, 0x01, 0, &[]);
        assert_eq!(e, ":00000001FF\n");
        let mut x = String::new();
        record(&mut x, 0x04, 0, &[0x08, 0x00]);
        assert_eq!(x, ":020000040800F2\n");
    }

    #[test]
    fn round_trip() {
        let mut data = vec![];
        for i in 0..1000u32 {
            data.push((i * 7) as u8);
        }
        let img = Image {
            segments: vec![
                Segment { addr: 0x0800_0000, data: data.clone() },
                Segment { addr: 0x0800_FFF8, data: vec![1; 20] }, // crosses a 64 KB boundary
            ],
            entry: Some(0x0800_0101),
        };
        let text = to_hex(&img);
        assert!(text.starts_with(":020000040800F2\n"));
        assert!(text.contains(":020000040801F1\n"));
        assert!(text.ends_with(":00000001FF\n"));
        let back = parse_hex(&text).unwrap();
        assert_eq!(back, img);
        let bin = back.to_bin();
        assert_eq!(bin.len(), 0xFFF8 + 20);
        assert_eq!(&bin[..1000], &data[..]);
        assert_eq!(bin[1000], 0xFF);
    }

    #[test]
    fn rejects_bad_checksum() {
        assert!(parse_hex(":10010000214601360121470136007EFE09D2190141\n:00000001FF\n").is_err());
        assert!(parse_hex(":10010000214601360121470136007EFE09D2190140\n").is_err()); // no EOF
    }

    #[test]
    fn vectors() {
        let mut v = vec![];
        v.extend_from_slice(&0x2001_8000u32.to_le_bytes());
        v.extend_from_slice(&0x0800_0199u32.to_le_bytes());
        let img = Image::from_bin(0x0800_0000, v);
        let flash = (0x0800_0000, 512 * 1024);
        let ram = (0x2000_0000, 96 * 1024);
        assert_eq!(check_vectors(&img, flash, ram), Ok((0x2001_8000, 0x0800_0199)));
        let bad = Image::from_bin(0x0800_0000, vec![0; 8]);
        assert!(check_vectors(&bad, flash, ram).is_err());
    }
}
