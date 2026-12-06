
// ==== fogufs: a small log-structured store in flash (runtime/fs_core.rs) ========
// Portable: the chip part supplies a `FlashDev` (read, program, erase a unit)
// and the geometry; the tool's unit tests run this same file on a RAM "flash".
//
// Layout: two units (ping-pong) of `unit` bytes each. A unit starts with
// [seq: u32][magic "FGS1"], then records appended at 4-byte boundaries:
//   [header: u32][name][data][crc16: u16][pad to 4]
//   header = 0xA << 28 | kind << 24 | (name + data length) << 8 | name length
//   kind 1 = set (a file's whole content, or a key's value), 2 = delete
// A record's name, data and CRC are written first and its header last, so a
// record interrupted by a reset has no header: the scan stops there and the
// space is reclaimed at the next garbage collection. The newest record of a
// name wins; when the current unit is full, the live records are copied into
// the other unit (erased first), which becomes current (seq + 1). Every byte
// of flash is written once between erases (STM32F1 halfwords, NOR pages).

pub trait FlashDev {
    fn read(&mut self, off: u32, buf: &mut [u8]);
    /// Programs `data` at `off` (4-byte aligned offset and length).
    fn program(&mut self, off: u32, data: &[u8]) -> bool;
    /// Erases unit `u` (all its bytes read 0xFF afterwards).
    fn erase_unit(&mut self, u: u32) -> bool;
}

pub const FS_MAGIC: u32 = 0x3153_4746; // "FGS1" little-endian
const HDR_TAG: u32 = 0xA;
pub const K_SET: u8 = 1;
pub const K_DEL: u8 = 2;
/// Longest name (a path or a key).
pub const NAME_MAX: usize = 48;

pub struct Fs<D: FlashDev> {
    pub dev: D,
    /// Size of each of the two units.
    pub unit: u32,
    /// The current unit (0 or 1), its sequence number and write offset.
    cur: u32,
    seq: u32,
    end: u32,
    ready: bool,
}

/// A record found by a scan.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rec {
    pub off: u32,
    pub kind: u8,
    pub name_len: u8,
    pub len: u16,
}

impl Rec {
    /// Offset of the data (after the header and the name).
    pub fn data_off(&self) -> u32 {
        self.off + 4 + self.name_len as u32
    }
    pub fn data_len(&self) -> u32 {
        self.len as u32 - self.name_len as u32
    }
    fn total(&self) -> u32 {
        (4 + self.len as u32 + 2 + 3) & !3
    }
}

fn crc16(data: &[u8], mut crc: u16) -> u16 {
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

fn rd32(dev: &mut impl FlashDev, off: u32) -> u32 {
    let mut b = [0u8; 4];
    dev.read(off, &mut b);
    u32::from_le_bytes(b)
}

impl<D: FlashDev> Fs<D> {
    pub const fn new(dev: D, unit: u32) -> Fs<D> {
        Fs { dev, unit, cur: 0, seq: 0, end: 0, ready: false }
    }

    fn base(&self, u: u32) -> u32 {
        u * self.unit
    }

    /// Sequence number of unit `u`, None when it holds no valid header.
    fn unit_seq(&mut self, u: u32) -> Option<u32> {
        let b = self.base(u);
        let seq = rd32(&mut self.dev, b);
        if seq != 0xFFFF_FFFF && rd32(&mut self.dev, b + 4) == FS_MAGIC { Some(seq) } else { None }
    }

    /// Finds the current unit and its end; formats an empty region.
    pub fn mount(&mut self) -> bool {
        if self.ready {
            return true;
        }
        let (s0, s1) = (self.unit_seq(0), self.unit_seq(1));
        let (cur, seq) = match (s0, s1) {
            (None, None) => {
                if !self.format() {
                    return false;
                }
                return true;
            }
            (Some(a), Some(b)) => {
                if a >= b { (0, a) } else { (1, b) }
            }
            (Some(a), None) => (0, a),
            (None, Some(b)) => (1, b),
        };
        self.cur = cur;
        self.seq = seq;
        self.end = self.find_end(cur);
        self.ready = true;
        if self.dirty(cur) {
            // leftovers of an interrupted write: move the live records to a clean unit
            return self.collect();
        }
        true
    }

    /// Erases both units and starts at sequence 1.
    pub fn format(&mut self) -> bool {
        if !self.dev.erase_unit(0) || !self.dev.erase_unit(1) {
            return false;
        }
        if !self.dev.program(0, &[1, 0, 0, 0, 0x46, 0x47, 0x53, 0x31]) {
            return false;
        }
        self.cur = 0;
        self.seq = 1;
        self.end = 8;
        self.ready = true;
        true
    }

    /// The record at `off` in unit `u`, if its header is valid.
    fn rec_at(&mut self, u: u32, off: u32) -> Option<Rec> {
        if off + 4 > self.unit {
            return None;
        }
        let a = self.base(u) + off;
        let h = rd32(&mut self.dev, a);
        if h >> 28 != HDR_TAG {
            return None;
        }
        let kind = ((h >> 24) & 0xF) as u8;
        let len = ((h >> 8) & 0xFFFF) as u16;
        let name_len = (h & 0xFF) as u8;
        if kind == 0 || kind > 2 || name_len as u16 > len || name_len == 0 || off + 4 + len as u32 + 2 > self.unit {
            return None;
        }
        Some(Rec { off, kind, name_len, len })
    }

    /// Where the next record goes in unit `u` (after the last valid one).
    fn find_end(&mut self, u: u32) -> u32 {
        let mut off = 8;
        while let Some(r) = self.rec_at(u, off) {
            off += r.total();
        }
        // a record whose body was written but not its header (a reset in
        // between) leaves bytes that are not erased after `off`: skip them
        let base = self.base(u);
        let mut tail = self.unit;
        while tail > off && rd32(&mut self.dev, base + tail - 4) == 0xFFFF_FFFF {
            tail -= 4;
        }
        tail.max(off)
    }

    /// Are there bytes after the last record that are not erased (a record
    /// interrupted before its header)? They cannot be written over.
    fn dirty(&mut self, u: u32) -> bool {
        let mut off = 8;
        while let Some(r) = self.rec_at(u, off) {
            off += r.total();
        }
        let a = self.base(u) + off;
        off + 4 <= self.unit && rd32(&mut self.dev, a) != 0xFFFF_FFFF || self.find_end(u) > off
    }

    /// Does the record `r` of unit `u` carry `name`?
    fn has_name(&mut self, u: u32, r: &Rec, name: &[u8]) -> bool {
        if r.name_len as usize != name.len() {
            return false;
        }
        let mut buf = [0u8; NAME_MAX];
        let n = name.len().min(NAME_MAX);
        self.dev.read(self.base(u) + r.off + 4, &mut buf[..n]);
        &buf[..n] == name
    }

    /// Reads a record's name into `out`; returns its length.
    pub fn name_of(&mut self, u: u32, r: &Rec, out: &mut [u8; NAME_MAX]) -> usize {
        let n = (r.name_len as usize).min(NAME_MAX);
        self.dev.read(self.base(u) + r.off + 4, &mut out[..n]);
        n
    }

    /// The newest record of `name` in the current unit (scanning the whole unit).
    fn latest(&mut self, name: &[u8]) -> Option<Rec> {
        let mut off = 8;
        let mut found = None;
        while let Some(r) = self.rec_at(self.cur, off) {
            if self.has_name(self.cur, &r, name) {
                found = Some(r);
            }
            off += r.total();
        }
        found
    }

    /// The live record of `name` (a set, not a delete): unit base offset and record.
    pub fn find(&mut self, name: &[u8]) -> Option<(u32, Rec)> {
        if !self.mount() || name.is_empty() || name.len() > NAME_MAX {
            return None;
        }
        match self.latest(name) {
            Some(r) if r.kind == K_SET => Some((self.base(self.cur), r)),
            _ => None,
        }
    }

    /// Reads `buf.len()` bytes of `name`'s data from `from`; the count read.
    pub fn read(&mut self, name: &[u8], from: u32, buf: &mut [u8]) -> usize {
        let Some((b, r)) = self.find(name) else { return 0 };
        let len = r.data_len();
        if from >= len {
            return 0;
        }
        let n = (buf.len() as u32).min(len - from) as usize;
        self.dev.read(b + r.data_off() + from, &mut buf[..n]);
        n
    }

    pub fn size(&mut self, name: &[u8]) -> Option<u32> {
        self.find(name).map(|(_, r)| r.data_len())
    }

    /// Bytes still free for records in the current unit.
    pub fn free(&mut self) -> u32 {
        if !self.mount() {
            return 0;
        }
        self.unit.saturating_sub(self.end)
    }

    /// Writes one record at the current end (name, data, CRC, then the header).
    fn put(&mut self, kind: u8, name: &[u8], data: &[u8]) -> bool {
        let len = (name.len() + data.len()) as u32;
        let total = (4 + len + 2 + 3) & !3;
        if self.end + total > self.unit {
            return false;
        }
        let at = self.base(self.cur) + self.end;
        // body: name, data, crc, padding — in 64-byte chunks, every byte written once
        let crc = crc16(data, crc16(name, 0xFFFF)).to_le_bytes();
        let body_len = total - 4;
        let mut chunk = [0xFFu8; 64];
        let mut written = 0u32;
        let (nl, dl) = (name.len() as u32, data.len() as u32);
        for i in 0..body_len {
            let b = if i < nl {
                name[i as usize]
            } else if i < nl + dl {
                data[(i - nl) as usize]
            } else if i < nl + dl + 2 {
                crc[(i - nl - dl) as usize]
            } else {
                0xFF
            };
            chunk[(i % 64) as usize] = b;
            if (i + 1) % 64 == 0 {
                if !self.dev.program(at + 4 + written, &chunk) {
                    return false;
                }
                written += 64;
                chunk = [0xFF; 64];
            }
        }
        if body_len % 64 != 0 {
            let n = (body_len % 64) as usize;
            if !self.dev.program(at + 4 + written, &chunk[..n]) {
                return false;
            }
        }
        let h = (HDR_TAG << 28) | ((kind as u32) << 24) | (len << 8) | name.len() as u32;
        if !self.dev.program(at, &h.to_le_bytes()) {
            return false;
        }
        self.end += total;
        true
    }

    /// Copies the live records into the other unit and makes it current.
    fn collect(&mut self) -> bool {
        let old = self.cur;
        let new = 1 - old;
        if !self.dev.erase_unit(new) {
            return false;
        }
        let seq = self.seq + 1;
        let mut hdr = [0u8; 8];
        hdr[..4].copy_from_slice(&seq.to_le_bytes());
        hdr[4..].copy_from_slice(&FS_MAGIC.to_le_bytes());
        if !self.dev.program(self.base(new), &hdr) {
            return false;
        }
        let old_end = self.end;
        self.cur = new;
        self.seq = seq;
        self.end = 8;
        // every record of the old unit that is the newest of its name and a set
        let mut off = 8;
        let mut name = [0u8; NAME_MAX];
        while let Some(r) = self.rec_at(old, off) {
            let n = self.name_of(old, &r, &mut name);
            let newest = {
                let mut o2 = off;
                let mut last = r;
                while let Some(r2) = self.rec_at(old, o2) {
                    if self.has_name(old, &r2, &name[..n]) {
                        last = r2;
                    }
                    o2 += r2.total();
                }
                last
            };
            if newest.off == r.off && r.kind == K_SET {
                if !self.copy_record(old, &r, &name[..n]) {
                    return false;
                }
            }
            off += r.total();
        }
        let _ = old_end;
        self.dev.erase_unit(old)
    }

    /// Appends a copy of record `r` (of unit `u`) to the current unit.
    fn copy_record(&mut self, u: u32, r: &Rec, name: &[u8]) -> bool {
        let total = r.total();
        if self.end + total > self.unit {
            return false;
        }
        let src = self.base(u) + r.off;
        let dst = self.base(self.cur) + self.end;
        let mut buf = [0u8; 64];
        let mut done = 4; // the header last
        while done < total {
            let n = ((total - done) as usize).min(64);
            self.dev.read(src + done, &mut buf[..n]);
            if !self.dev.program(dst + done, &buf[..n]) {
                return false;
            }
            done += n as u32;
        }
        let h = (HDR_TAG << 28) | ((r.kind as u32) << 24) | ((r.len as u32) << 8) | name.len() as u32;
        if !self.dev.program(dst, &h.to_le_bytes()) {
            return false;
        }
        self.end += total;
        true
    }

    /// Sets `name` to `data` (a file's content or a key's value).
    pub fn write(&mut self, name: &[u8], data: &[u8]) -> bool {
        if !self.mount() || name.is_empty() || name.len() > NAME_MAX {
            return false;
        }
        let total = (4 + (name.len() + data.len()) as u32 + 2 + 3) & !3;
        if total > self.unit - 8 {
            return false;
        }
        if self.end + total > self.unit {
            if !self.collect() {
                return false;
            }
            if self.end + total > self.unit {
                return false; // the live data fills the unit
            }
        }
        self.put(K_SET, name, data)
    }

    pub fn remove(&mut self, name: &[u8]) -> bool {
        if self.find(name).is_none() {
            return false;
        }
        let total = (4 + name.len() as u32 + 2 + 3) & !3;
        if self.end + total > self.unit && !self.collect() {
            return false;
        }
        // after a collection the name may be gone with the delete already applied
        if self.find(name).is_none() {
            return true;
        }
        self.put(K_DEL, name, &[])
    }

    /// The `i`-th live name (newest set, not deleted), by first appearance.
    pub fn nth(&mut self, i: usize, prefix: &[u8], out: &mut [u8; NAME_MAX]) -> Option<usize> {
        if !self.mount() {
            return None;
        }
        let mut off = 8;
        let mut k = 0;
        let mut name = [0u8; NAME_MAX];
        while let Some(r) = self.rec_at(self.cur, off) {
            let n = self.name_of(self.cur, &r, &mut name);
            if name[..n].starts_with(prefix) {
                // the first record of this name decides its position; is it live?
                let mut first_off = off;
                let mut o2 = 8;
                let mut last = r;
                while let Some(r2) = self.rec_at(self.cur, o2) {
                    if self.has_name(self.cur, &r2, &name[..n]) {
                        if o2 < first_off {
                            first_off = o2;
                        }
                        last = r2;
                    }
                    o2 += r2.total();
                }
                if first_off == off && last.kind == K_SET {
                    if k == i {
                        out[..n].copy_from_slice(&name[..n]);
                        return Some(n);
                    }
                    k += 1;
                }
            }
            off += r.total();
        }
        None
    }

    /// Number of live names with `prefix`.
    pub fn count(&mut self, prefix: &[u8]) -> usize {
        let mut out = [0u8; NAME_MAX];
        let mut n = 0;
        while self.nth(n, prefix, &mut out).is_some() {
            n += 1;
        }
        n
    }

    /// Sum of the live data with `prefix`.
    pub fn used(&mut self, prefix: &[u8]) -> u32 {
        let mut out = [0u8; NAME_MAX];
        let mut n = 0;
        let mut sum = 0;
        while let Some(l) = self.nth(n, prefix, &mut out) {
            if let Some((_, r)) = self.find(&out[..l]) {
                sum += r.total();
            }
            n += 1;
        }
        sum
    }
}
