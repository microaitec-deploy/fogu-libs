
// ==== microSD card (runtime/sd.rs; STM32, RP2040, ESP) ============================
// `mcu.sd({ sck, mosi, miso, cs, freq })`: a card in SPI mode on the chip's SPI
// master (the runtime's `Spi`, through a small embedded-hal adapter) and the
// FAT16/FAT32 file system of `embedded-sdmmc` (pure Rust). Operations are
// synchronous; a failure leaves a message in `card.error()` and returns
// false / -1 / "" (the Fogu subset has no error values). Paths are
// "/dir/file.ext" with 8.3 names (the FAT driver creates short names only).
// Only linked into programs that use `mcu.sd`.

use embedded_hal::spi::{ErrorType, Operation, SpiDevice};
use embedded_sdmmc::embedded_sdmmc_types::sdcard::CardType;
use embedded_sdmmc::{BlockDevice, Mode, RawDirectory, RawFile, RawVolume, SdCard, ShortFileName, TimeSource, Timestamp, VolumeIdx, VolumeManager};

/// The runtime's SPI master plus a chip-select pin, as embedded-hal sees it.
struct SdSpi {
    spi: Spi,
    cs: Pin,
}

#[derive(Debug)]
struct NoErr;
impl embedded_hal::spi::Error for NoErr {
    fn kind(&self) -> embedded_hal::spi::ErrorKind {
        embedded_hal::spi::ErrorKind::Other
    }
}
impl ErrorType for SdSpi {
    type Error = NoErr;
}
impl SpiDevice<u8> for SdSpi {
    fn transaction(&mut self, ops: &mut [Operation<'_, u8>]) -> Result<(), NoErr> {
        self.cs.low();
        for op in ops {
            match op {
                Operation::Read(buf) => {
                    buf.fill(0xFF);
                    self.spi.xfer(buf);
                }
                Operation::Write(data) => {
                    let mut tmp = [0u8; 64];
                    for chunk in data.chunks(64) {
                        tmp[..chunk.len()].copy_from_slice(chunk);
                        self.spi.xfer(&mut tmp[..chunk.len()]);
                    }
                }
                Operation::Transfer(read, write) => {
                    let n = read.len().max(write.len());
                    let mut tmp = [0u8; 64];
                    let mut off = 0;
                    while off < n {
                        let k = (n - off).min(64);
                        for i in 0..k {
                            tmp[i] = write.get(off + i).copied().unwrap_or(0xFF);
                        }
                        self.spi.xfer(&mut tmp[..k]);
                        for i in 0..k {
                            if let Some(r) = read.get_mut(off + i) {
                                *r = tmp[i];
                            }
                        }
                        off += k;
                    }
                }
                Operation::TransferInPlace(buf) => self.spi.xfer(buf),
                Operation::DelayNs(ns) => delay_us((*ns / 1000) as i32 + 1),
            }
        }
        self.cs.high();
        // a few clocks with CS high: some cards need them to release MISO
        let mut one = [0xFFu8];
        self.spi.xfer(&mut one);
        Ok(())
    }
}

struct Wait;
impl embedded_hal::delay::DelayNs for Wait {
    fn delay_ns(&mut self, ns: u32) {
        delay_us((ns / 1000) as i32 + 1);
    }
}

/// Files get this time stamp (the boards have no clock): 2026-01-01 00:00.
struct Clock;
impl TimeSource for Clock {
    fn get_timestamp(&self) -> Timestamp {
        Timestamp { year_since_1970: 56, zero_indexed_month: 0, zero_indexed_day: 0, hours: 0, minutes: 0, seconds: 0 }
    }
}

type Mgr = VolumeManager<SdCard<SdSpi, Wait>, Clock, 4, 4, 1>;

static mut MGR: Option<Mgr> = None;
static mut VOL: Option<RawVolume> = None;
static mut SD_ERR: Str = Str::EMPTY;
/// SPI unit, alternate function, SCK, MOSI, MISO, CS and the data clock.
static mut SD_PINS: (u8, u8, (u8, u8), (u8, u8), (u8, u8), (u8, u8), i32) = (0, 0, (0, 0), (0, 0), (0, 0), (0, 0), 0);
/// Open files (`card.open`): the handle and whether it was opened for reading.
static mut FILES: [Option<RawFile>; 4] = [None, None, None, None];
/// The directory of the last `list` and its entry count.
static mut LIST_DIR: Str = Str::EMPTY;

fn set_err(args: core::fmt::Arguments) {
    let mut e = Str::EMPTY;
    let _ = core::fmt::write(&mut StrW(&mut e), args);
    unsafe { SD_ERR = e };
}

struct StrW<'a>(&'a mut Str);
impl core::fmt::Write for StrW<'_> {
    fn write_str(&mut self, t: &str) -> core::fmt::Result {
        for &b in t.as_bytes() {
            if (self.0.n as usize) < SN {
                self.0.d[self.0.n as usize] = b;
                self.0.n += 1;
            }
        }
        Ok(())
    }
}

type SdError = embedded_sdmmc::Error<embedded_sdmmc::SdCardError>;

fn describe(e: SdError) -> &'static str {
    use embedded_sdmmc::Error::*;
    match e {
        DeviceError(embedded_sdmmc::SdCardError::CardNotFound) => "no card",
        DeviceError(embedded_sdmmc::SdCardError::TimeoutCommand(_))
        | DeviceError(embedded_sdmmc::SdCardError::TimeoutACommand(_))
        | DeviceError(embedded_sdmmc::SdCardError::TimeoutReadBuffer)
        | DeviceError(embedded_sdmmc::SdCardError::TimeoutWaitNotBusy) => "the card does not answer (no card, or the wiring)",
        DeviceError(_) => "card error",
        FormatError(_) => "not a FAT16 / FAT32 card",
        NoSuchVolume => "no partition",
        FilenameError(_) => "invalid name (8.3 names: up to 8 letters, a dot, 3 letters)",
        TooManyOpenDirs | TooManyOpenFiles => "too many open files (4)",
        NotFound => "not found",
        FileAlreadyOpen => "the file is already open",
        DeleteNonEmptyDir => "the directory is not empty",
        NotEnoughSpace => "the card is full",
        EndOfFile => "end of file",
        _ => "file system error",
    }
}

fn mgr() -> Option<&'static mut Mgr> {
    unsafe { (*(&raw mut MGR)).as_mut() }
}

/// `card.error()`: why the last operation failed ("" when it did not).
pub fn sd_error() -> Str {
    unsafe { SD_ERR }
}

#[derive(Clone, Copy)]
pub struct Sd {
    on: bool,
}

/// A file opened with `card.open`.
#[derive(Clone, Copy)]
pub struct File(pub u8);

fn ok<T>(r: Result<T, SdError>) -> Option<T> {
    match r {
        Ok(v) => {
            set_err(format_args!(""));
            Some(v)
        }
        Err(e) => {
            set_err(format_args!("{}", describe(e)));
            None
        }
    }
}

/// Walks "/a/b" from the root; returns the directory and, for a file path, its name.
/// The opened directories are closed by `close_path`.
struct Opened {
    dirs: [Option<RawDirectory>; 6],
    n: usize,
}

impl Opened {
    fn last(&self) -> RawDirectory {
        self.dirs[self.n - 1].unwrap()
    }
}

fn close_path(m: &Mgr, o: Opened) {
    for i in (0..o.n).rev() {
        if let Some(d) = o.dirs[i] {
            let _ = m.close_dir(d);
        }
    }
}

/// Opens every directory of `path` except the last component when `file`
/// is true; returns the chain and the last component.
fn walk(path: &Str, file: bool) -> Option<(Opened, Str)> {
    let m = mgr()?;
    let Some(vol) = (unsafe { VOL }) else {
        set_err(format_args!("not mounted"));
        return None;
    };
    let mut o = Opened { dirs: [None; 6], n: 0 };
    o.dirs[0] = Some(ok(m.open_root_dir(vol))?);
    o.n = 1;
    let p = path.as_bytes();
    let mut parts: [&[u8]; 8] = [b""; 8];
    let mut np = 0;
    for part in p.split(|&c| c == b'/').filter(|s| !s.is_empty()) {
        if np >= 8 {
            set_err(format_args!("path too deep"));
            close_path(m, o);
            return None;
        }
        parts[np] = part;
        np += 1;
    }
    let parts = &parts[..np];
    let last_i = if file { parts.len().saturating_sub(1) } else { parts.len() };
    for part in parts.iter().take(last_i) {
        if o.n >= 6 {
            set_err(format_args!("path too deep"));
            close_path(m, o);
            return None;
        }
        let Ok(name) = ShortFileName::create_from_str(core::str::from_utf8(part).unwrap_or("?")) else {
            set_err(format_args!("invalid name (8.3 names)"));
            close_path(m, o);
            return None;
        };
        match ok(m.open_dir(o.last(), name)) {
            Some(d) => {
                o.dirs[o.n] = Some(d);
                o.n += 1;
            }
            None => {
                close_path(m, o);
                return None;
            }
        }
    }
    let name = if file && !parts.is_empty() { Str::of_lossy(parts[parts.len() - 1]) } else { Str::EMPTY };
    Some((o, name))
}

fn short(name: &Str) -> Option<ShortFileName> {
    match ShortFileName::create_from_str(core::str::from_utf8(name.as_bytes()).unwrap_or("?")) {
        Ok(n) => Some(n),
        Err(_) => {
            set_err(format_args!("invalid name (8.3 names: up to 8 letters, a dot, 3 letters)"));
            None
        }
    }
}

fn sfn_str(n: &ShortFileName) -> Str {
    let mut s = Str::EMPTY;
    let base = n.base_name();
    let ext = n.extension();
    let b = base.iter().rposition(|&c| c != b' ').map(|i| i + 1).unwrap_or(0);
    let e = ext.iter().rposition(|&c| c != b' ').map(|i| i + 1).unwrap_or(0);
    for &c in &base[..b] {
        s.push(c.to_ascii_lowercase(), 0);
    }
    if e > 0 {
        s.push(b'.', 0);
        for &c in &ext[..e] {
            s.push(c.to_ascii_lowercase(), 0);
        }
    }
    s
}

impl Sd {
    pub const NONE: Sd = Sd { on: false };

    /// Remembers the pins; the card is talked to by `mount`.
    pub fn new(unit: u8, af: u8, sck: (u8, u8), mosi: (u8, u8), miso: (u8, u8), cs: (u8, u8), freq: i32) -> Sd {
        unsafe { SD_PINS = (unit, af, sck, mosi, miso, cs, if freq > 0 { freq } else { 20_000_000 }) };
        Sd { on: true }
    }

    fn check(self) {
        if !self.on {
            fail(E_UNSET, 0);
        }
    }

    /// Initializes the card (at 400 kHz, then at `freq`) and opens its first partition.
    pub fn mount(self) -> bool {
        self.check();
        if unsafe { VOL.is_some() } {
            return true;
        }
        let (unit, af, sck, mosi, miso, cs, freq) = unsafe { SD_PINS };
        let cs_pin = Pin::at(cs.0, cs.1).output();
        cs_pin.high();
        // a pull-up on MISO: with no card the line reads 0xFF and the probe below fails at once
        Pin::at(miso.0, miso.1).input(1);
        let spi = Spi::new(unit, af, sck, mosi, miso, 400_000, 0, 0);
        if !probe(spi, cs_pin) {
            set_err(format_args!("no card (nothing answers on the SPI pins)"));
            return false;
        }
        let card = SdCard::new(SdSpi { spi, cs: cs_pin }, Wait);
        if ok(card.num_bytes().map_err(embedded_sdmmc::Error::DeviceError)).is_none() {
            return false;
        }
        // the card is initialized: the data clock can go up
        let _ = Spi::new(unit, af, sck, mosi, miso, freq, 0, 0);
        let m = VolumeManager::new(card, Clock);
        unsafe { *(&raw mut MGR) = Some(m) };
        let m = mgr().unwrap();
        match ok(m.open_raw_volume(VolumeIdx(0))) {
            Some(v) => {
                unsafe { VOL = Some(v) };
                true
            }
            None => {
                unsafe { *(&raw mut MGR) = None };
                false
            }
        }
    }

    /// Closes open files and the partition; the card can be removed.
    pub fn unmount(self) {
        if let Some(m) = mgr() {
            unsafe {
                for f in (*(&raw mut FILES)).iter_mut() {
                    if let Some(h) = f.take() {
                        let _ = m.close_file(h);
                    }
                }
                if let Some(v) = VOL.take() {
                    let _ = m.close_volume(v);
                }
                *(&raw mut MGR) = None;
            }
        }
    }

    pub fn mounted(self) -> bool {
        unsafe { VOL.is_some() }
    }

    /// Card size in KB (-1 without a card).
    pub fn size(self) -> i32 {
        let Some(m) = mgr() else { return -1 };
        m.device(|d| d.num_bytes().map(|b| (b / 1024) as i32).unwrap_or(-1))
    }

    /// Free space in KB, from the FAT32 FSInfo sector (-1 when unknown or FAT16).
    pub fn free(self) -> i32 {
        let Some(m) = mgr() else { return -1 };
        let mut bpb = [0u8; 512];
        let mut blk = [embedded_sdmmc::Block::new()];
        // the first partition's start from the MBR, then its BPB and FSInfo
        if m.device(|d| d.read(&mut blk, embedded_sdmmc::BlockIdx(0))).is_err() {
            return -1;
        }
        let mbr = blk[0].contents;
        let start = if mbr[510] == 0x55 && mbr[511] == 0xAA && mbr[0x1C2] != 0 {
            u32::from_le_bytes([mbr[0x1C6], mbr[0x1C7], mbr[0x1C8], mbr[0x1C9]])
        } else {
            0 // no MBR: the BPB is the first block
        };
        if start != 0 && m.device(|d| d.read(&mut blk, embedded_sdmmc::BlockIdx(start))).is_err() {
            return -1;
        }
        bpb.copy_from_slice(&blk[0].contents);
        let sectors_per_cluster = bpb[13] as u32;
        let fsinfo = u16::from_le_bytes([bpb[48], bpb[49]]) as u32;
        let fat32 = u16::from_le_bytes([bpb[22], bpb[23]]) == 0;
        if !fat32 || fsinfo == 0 || sectors_per_cluster == 0 {
            return -1;
        }
        if m.device(|d| d.read(&mut blk, embedded_sdmmc::BlockIdx(start + fsinfo))).is_err() {
            return -1;
        }
        let fi = blk[0].contents;
        if fi[0..4] != [0x52, 0x52, 0x61, 0x41] {
            return -1;
        }
        let free_clusters = u32::from_le_bytes([fi[488], fi[489], fi[490], fi[491]]);
        if free_clusters == 0xFFFF_FFFF {
            return -1;
        }
        ((free_clusters as u64 * sectors_per_cluster as u64 * 512 / 1024).min(i32::MAX as u64)) as i32
    }

    /// The volume label ("" when none).
    pub fn label(self) -> Str {
        let (Some(m), Some(v)) = (mgr(), unsafe { VOL }) else { return Str::EMPTY };
        match ok(m.get_root_volume_label(v)) {
            Some(Some(name)) => {
                let mut s = Str::EMPTY;
                let b = name.name();
                let end = b.iter().rposition(|&c| c != b' ').map(|i| i + 1).unwrap_or(0);
                for &c in &b[..end] {
                    s.push(c, 0);
                }
                s
            }
            _ => Str::EMPTY,
        }
    }

    /// "SD", "SDHC" or "" (no card).
    pub fn kind(self) -> Str {
        let Some(m) = mgr() else { return Str::EMPTY };
        Str::of_lossy(match m.device(|d| d.get_card_type()) {
            Some(CardType::SD1) | Some(CardType::SD2) => b"SD",
            Some(CardType::SdhcSdxc) => b"SDHC",
            None => b"",
        })
    }

    /// `card.list(dir)`: the number of entries (-1 on error); then `entry(i)`, `entrySize(i)`, `entryIsDir(i)`.
    pub fn list(self, dir: Str) -> i32 {
        self.check();
        unsafe { LIST_DIR = dir };
        self.nth(-1).map(|(n, _, _, _)| n).unwrap_or(-1)
    }

    /// Walks the listed directory: the count, and entry `i` (name, size, is a directory).
    fn nth(self, i: i32) -> Option<(i32, Str, i32, bool)> {
        let dir = unsafe { LIST_DIR };
        let (o, _) = walk(&dir, false)?;
        let m = mgr()?;
        let mut k = 0;
        let mut found = (Str::EMPTY, 0, false);
        let r = m.iterate_dir(o.last(), |e| {
            if e.attributes.is_volume() || e.attributes.is_hidden() && e.name.base_name()[0] == b'.' {
                return core::ops::ControlFlow::Continue(());
            }
            if k == i {
                found = (sfn_str(&e.name), e.size.min(i32::MAX as u32) as i32, e.attributes.is_directory());
            }
            k += 1;
            core::ops::ControlFlow::Continue(())
        });
        close_path(m, o);
        ok(r)?;
        Some((k, found.0, found.1, found.2))
    }
    pub fn entry(self, i: i32) -> Str {
        self.nth(i).map(|x| x.1).unwrap_or(Str::EMPTY)
    }
    pub fn entry_size(self, i: i32) -> i32 {
        self.nth(i).map(|x| x.2).unwrap_or(-1)
    }
    pub fn entry_is_dir(self, i: i32) -> bool {
        self.nth(i).map(|x| x.3).unwrap_or(false)
    }

    /// Finds `path`: (size, is a directory), None when missing.
    fn stat(self, path: Str) -> Option<(i32, bool)> {
        self.check();
        let (o, name) = walk(&path, true)?;
        let m = mgr()?;
        if name.len() == 0 {
            close_path(m, o);
            return Some((0, true)); // the root
        }
        let r = short(&name).and_then(|n| ok(m.find_directory_entry(o.last(), n)));
        close_path(m, o);
        r.map(|e| (e.size.min(i32::MAX as u32) as i32, e.attributes.is_directory()))
    }
    pub fn exists(self, path: Str) -> bool {
        self.stat(path).is_some()
    }
    pub fn is_dir(self, path: Str) -> bool {
        self.stat(path).is_some_and(|s| s.1)
    }
    /// File size in bytes, -1 when missing.
    pub fn file_size(self, path: Str) -> i32 {
        self.stat(path).map(|s| s.0).unwrap_or(-1)
    }

    pub fn mkdir(self, path: Str) -> bool {
        self.check();
        let Some((o, name)) = walk(&path, true) else { return false };
        let Some(m) = mgr() else { return false };
        let r = short(&name).and_then(|n| ok(m.make_dir_in_dir(o.last(), n)));
        close_path(m, o);
        r.is_some()
    }

    /// Removes a file or an empty directory.
    pub fn remove(self, path: Str) -> bool {
        self.check();
        let Some((o, name)) = walk(&path, true) else { return false };
        let Some(m) = mgr() else { return false };
        let r = short(&name).and_then(|n| ok(m.delete_entry_in_dir(o.last(), n)));
        close_path(m, o);
        r.is_some()
    }

    /// Opens a file: mode "r" (read), "w" (create or truncate), "a" (create or append).
    pub fn open(self, path: Str, mode: Str) -> File {
        self.check();
        let slot = unsafe { (*(&raw const FILES)).iter().position(|f| f.is_none()) };
        let Some(slot) = slot else {
            set_err(format_args!("too many open files (4)"));
            return File::NONE;
        };
        let Some((o, name)) = walk(&path, true) else { return File::NONE };
        let Some(m) = mgr() else { return File::NONE };
        let md = match mode.as_bytes().first() {
            Some(b'w') => Mode::ReadWriteCreateOrTruncate,
            Some(b'a') => Mode::ReadWriteCreateOrAppend,
            _ => Mode::ReadOnly,
        };
        let r = short(&name).and_then(|n| ok(m.open_file_in_dir(o.last(), n, md)));
        close_path(m, o);
        match r {
            Some(f) => {
                unsafe { FILES[slot] = Some(f) };
                File(slot as u8)
            }
            None => File::NONE,
        }
    }

    /// `card.write(path, ...)`: what was printed into the call replaces the file; `append` adds to it.
    pub fn write_all(self, path: Str, append: bool) -> bool {
        let data = stage_take_sd();
        let f = self.open(path, Str::of_lossy(if append { b"a" } else { b"w" }));
        if !f.valid() {
            return false;
        }
        let r = f.write_bytes(data.as_slice());
        f.close();
        r
    }

    /// The first `--text` bytes of a file as a str ("" when missing: see `error()`).
    pub fn read_text(self, path: Str) -> Str {
        let f = self.open(path, Str::of_lossy(b"r"));
        if !f.valid() {
            return Str::EMPTY;
        }
        let mut buf = [0u8; SN];
        let n = f.read_into(&mut buf);
        f.close();
        Str::of_lossy(&buf[..n])
    }

    /// Copies a file to a new name and removes the old one (the FAT driver has no rename).
    pub fn rename(self, from: Str, to: Str) -> bool {
        let src = self.open(from, Str::of_lossy(b"r"));
        if !src.valid() {
            return false;
        }
        let dst = self.open(to, Str::of_lossy(b"w"));
        if !dst.valid() {
            src.close();
            return false;
        }
        let mut buf = [0u8; 256];
        let mut okk = true;
        loop {
            let n = src.read_into(&mut buf);
            if n == 0 {
                break;
            }
            if !dst.write_bytes(&buf[..n]) {
                okk = false;
                break;
            }
        }
        src.close();
        dst.close();
        okk && self.remove(from)
    }
}

/// Is a card there? 80 clocks with CS high, then CMD0 (go idle) up to three
/// times, waiting at most 16 bytes for its R1 answer (0x01 = idle). Bounded,
/// so a missing card fails in a few milliseconds instead of the FAT driver's
/// long retries.
fn probe(spi: Spi, cs: Pin) -> bool {
    let mut idle = [0xFFu8; 10];
    spi.xfer(&mut idle);
    for _ in 0..3 {
        cs.low();
        let mut cmd = [0x40, 0, 0, 0, 0, 0x95];
        spi.xfer(&mut cmd);
        let mut found = false;
        for _ in 0..16 {
            let mut b = [0xFFu8];
            spi.xfer(&mut b);
            if b[0] & 0x80 == 0 {
                found = b[0] == 0x01 || b[0] == 0x00;
                break;
            }
        }
        cs.high();
        let mut one = [0xFFu8];
        spi.xfer(&mut one);
        if found {
            return true;
        }
        delay_us(2000);
    }
    false
}

/// Bytes printed into a `card.write` / `file.write` call.
static mut SD_STAGE: [u8; 512] = [0; 512];
static mut SD_STAGE_N: usize = 0;

fn sd_stage_emit(_h: u8, b: u8) {
    unsafe {
        if SD_STAGE_N < 512 {
            SD_STAGE[SD_STAGE_N] = b;
            SD_STAGE_N += 1;
        }
    }
}

static mut PREV_EMIT: Option<fn(u8, u8)> = None;

/// Starts printing into the staging buffer (the data of a write): the output
/// sink's network hook points here until the write takes the data.
pub fn sd_stage_begin() -> Saved {
    unsafe {
        SD_STAGE_N = 0;
        PREV_EMIT = NET_EMIT;
        NET_EMIT = Some(sd_stage_emit);
    }
    sink_net(0)
}

/// What was staged (up to 512 bytes per call).
struct Staged {
    d: [u8; 512],
    n: usize,
}
impl Staged {
    fn as_slice(&self) -> &[u8] {
        &self.d[..self.n]
    }
    fn push_crlf(&mut self) {
        for &c in b"\r\n" {
            if self.n < 512 {
                self.d[self.n] = c;
                self.n += 1;
            }
        }
    }
}

fn stage_take_sd() -> Staged {
    unsafe {
        let s = Staged { d: SD_STAGE, n: SD_STAGE_N };
        SD_STAGE_N = 0;
        NET_EMIT = PREV_EMIT;
        s
    }
}

impl File {
    pub const NONE: File = File(0xFF);

    fn valid(self) -> bool {
        self.0 != 0xFF && unsafe { (*(&raw const FILES)).get(self.0 as usize).is_some_and(|f| f.is_some()) }
    }
    fn raw(self) -> Option<RawFile> {
        if self.valid() { unsafe { FILES[self.0 as usize] } } else { None }
    }
    pub fn open(self) -> bool {
        self.valid()
    }

    fn read_into(self, buf: &mut [u8]) -> usize {
        let (Some(m), Some(f)) = (mgr(), self.raw()) else { return 0 };
        ok(m.read(f, buf)).unwrap_or(0)
    }
    fn write_bytes(self, data: &[u8]) -> bool {
        let (Some(m), Some(f)) = (mgr(), self.raw()) else {
            set_err(format_args!("the file is not open"));
            return false;
        };
        ok(m.write(f, data)).is_some()
    }

    /// The next bytes of the file (up to a `bytes` value, or `n`); empty at the end.
    pub fn read(self, n: i32) -> Bytes {
        let mut b = Bytes::EMPTY;
        let want = if n <= 0 || n as usize > BN { BN } else { n as usize };
        let mut tmp = [0u8; 255];
        let k = self.read_into(&mut tmp[..want]);
        for &x in &tmp[..k] {
            b.d[b.n as usize] = x;
            b.n += 1;
        }
        b
    }

    /// The next line (without CR LF); "" at the end (check `eof()`).
    pub fn read_line(self) -> Str {
        let mut r = Str::EMPTY;
        let mut one = [0u8; 1];
        loop {
            if self.read_into(&mut one) == 0 {
                return r;
            }
            if one[0] == b'\n' {
                if r.n > 0 && r.d[r.n as usize - 1] == b'\r' {
                    r.n -= 1;
                }
                return r;
            }
            if (r.n as usize) < SN {
                r.d[r.n as usize] = one[0];
                r.n += 1;
            }
        }
    }

    /// Writes what was printed into the call (`file.write(...)`, `writeLine` adds CR LF).
    pub fn write(self, newline: bool) -> bool {
        let mut d = stage_take_sd();
        if newline {
            d.push_crlf();
        }
        self.write_bytes(d.as_slice())
    }

    pub fn eof(self) -> bool {
        let (Some(m), Some(f)) = (mgr(), self.raw()) else { return true };
        m.file_eof(f).unwrap_or(true)
    }
    pub fn size(self) -> i32 {
        let (Some(m), Some(f)) = (mgr(), self.raw()) else { return -1 };
        m.file_length(f).map(|n| n.min(i32::MAX as u32) as i32).unwrap_or(-1)
    }
    pub fn position(self) -> i32 {
        let (Some(m), Some(f)) = (mgr(), self.raw()) else { return -1 };
        m.file_offset(f).map(|n| n.min(i32::MAX as u32) as i32).unwrap_or(-1)
    }
    pub fn seek(self, pos: i32) -> bool {
        let (Some(m), Some(f)) = (mgr(), self.raw()) else { return false };
        ok(m.file_seek_from_start(f, pos.max(0) as u32)).is_some()
    }
    pub fn close(self) {
        if let (Some(m), Some(f)) = (mgr(), self.raw()) {
            let _ = ok(m.close_file(f));
            unsafe { FILES[self.0 as usize] = None };
        }
    }
}
