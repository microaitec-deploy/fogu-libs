
// ==== internal flash store: mcu.fs (files) and mcu.storage (key-value) =========
// (runtime/fs.rs) The chip's own flash through the fogufs core above: a region
// of two units (`board::FS_BASE`, `FS_UNIT`) at the end of the flash — on the
// ATmega328P its 1 KB EEPROM. Files and keys share one namespace: file names
// start with "/", keys do not. Values are whole records: a file is at most
// `FS_MAX` bytes (4 KB; 128 on the AVR) and `append` rewrites it, so this is
// for settings, counters and small logs, not for data streams (use the card).

const FS_MAX: usize = board::FS_MAX;
static mut FBUF: [u8; FS_MAX] = [0; FS_MAX];
static mut FS_ERR: Str = Str::EMPTY;

pub fn fs_error() -> Str {
    unsafe { FS_ERR }
}

fn fs_err(msg: &'static [u8]) -> bool {
    unsafe { FS_ERR = Str::of_lossy(msg) };
    false
}

fn fs_ok() {
    unsafe { FS_ERR = Str::EMPTY };
}

// ---- the chip's flash as a FlashDev ------------------------------------------------

#[cfg(any(target_arch = "riscv32", target_arch = "xtensa"))]
mod dev {
    use super::*;
    pub struct Dev {
        st: Option<esp_storage::FlashStorage<'static>>,
    }
    impl Dev {
        pub const fn new() -> Dev {
            Dev { st: None }
        }
        fn st(&mut self) -> &mut esp_storage::FlashStorage<'static> {
            if self.st.is_none() {
                self.st = Some(esp_storage::FlashStorage::new(unsafe { esp_hal::peripherals::FLASH::steal() }));
            }
            self.st.as_mut().unwrap()
        }
    }
    impl FlashDev for Dev {
        /// The ROM reads whole words: read an aligned superset and copy.
        fn read(&mut self, off: u32, buf: &mut [u8]) {
            let mut tmp = [0u8; 72];
            let mut done = 0usize;
            while done < buf.len() {
                let abs = board::FS_BASE + off + done as u32;
                let a0 = abs & !3;
                let want = (buf.len() - done).min(64);
                let n = ((abs - a0) as usize + want + 3) & !3;
                if self.st().read_nor(a0, &mut tmp[..n]).is_err() {
                    buf[done..].fill(0xFF);
                    return;
                }
                let s = (abs - a0) as usize;
                buf[done..done + want].copy_from_slice(&tmp[s..s + want]);
                done += want;
            }
        }
        /// Programs are 4-byte aligned already (the core's records are); pad to be sure.
        fn program(&mut self, off: u32, data: &[u8]) -> bool {
            if data.len() % 4 == 0 {
                return self.st().write_nor(board::FS_BASE + off, data).is_ok();
            }
            let mut tmp = [0xFFu8; 72];
            let n = (data.len() + 3) & !3;
            tmp[..data.len()].copy_from_slice(data);
            self.st().write_nor(board::FS_BASE + off, &tmp[..n]).is_ok()
        }
        fn erase_unit(&mut self, u: u32) -> bool {
            let from = board::FS_BASE + u * board::FS_UNIT;
            self.st().erase(from, from + board::FS_UNIT).is_ok()
        }
    }
}

#[cfg(all(target_arch = "arm", target_os = "none", rp2040))]
mod dev {
    use super::*;
    /// The boot ROM's flash functions (RP2040 datasheet 2.8.3), looked up by their two-letter codes.
    fn rom_func(c1: u8, c2: u8) -> u32 {
        let table = unsafe { core::ptr::read_volatile(0x0000_0014 as *const u16) } as u32;
        let lookup: extern "C" fn(u32, u32) -> u32 = unsafe { core::mem::transmute(core::ptr::read_volatile(0x0000_0018 as *const u16) as u32) };
        lookup(table, (c1 as u32) | ((c2 as u32) << 8))
    }
    pub struct Dev;
    impl Dev {
        pub const fn new() -> Dev {
            Dev
        }
    }
    /// Runs `f` with XIP disabled: from RAM, interrupts off, the flash in command mode.
    #[inline(never)]
    #[link_section = ".data.flash_ops"]
    fn with_flash(f: impl FnOnce(extern "C" fn(u32, *const u8, u32), extern "C" fn(u32, u32, u32, u8))) {
        let connect: extern "C" fn() = unsafe { core::mem::transmute(rom_func(b'I', b'F')) };
        let exit_xip: extern "C" fn() = unsafe { core::mem::transmute(rom_func(b'E', b'X')) };
        let program: extern "C" fn(u32, *const u8, u32) = unsafe { core::mem::transmute(rom_func(b'R', b'P')) };
        let erase: extern "C" fn(u32, u32, u32, u8) = unsafe { core::mem::transmute(rom_func(b'R', b'E')) };
        let flush: extern "C" fn() = unsafe { core::mem::transmute(rom_func(b'F', b'C')) };
        let enter_xip: extern "C" fn() = unsafe { core::mem::transmute(rom_func(b'C', b'X')) };
        cortex_m::interrupt::free(|_| {
            connect();
            exit_xip();
            f(program, erase);
            flush();
            enter_xip();
        });
    }
    impl FlashDev for Dev {
        fn read(&mut self, off: u32, buf: &mut [u8]) {
            let p = (0x1000_0000 + board::FS_BASE + off) as *const u8;
            for (i, b) in buf.iter_mut().enumerate() {
                *b = unsafe { core::ptr::read_volatile(p.add(i)) };
            }
        }
        /// The ROM programs whole 256-byte pages: read-modify-write of the page(s).
        fn program(&mut self, off: u32, data: &[u8]) -> bool {
            let mut page = [0xFFu8; 256];
            let mut i = 0;
            while i < data.len() {
                let abs = board::FS_BASE + off + i as u32;
                let pbase = abs & !255;
                self.read(pbase - board::FS_BASE, &mut page);
                let start = (abs - pbase) as usize;
                let n = (256 - start).min(data.len() - i);
                page[start..start + n].copy_from_slice(&data[i..i + n]);
                with_flash(|program, _| program(pbase, page.as_ptr(), 256));
                i += n;
            }
            true
        }
        fn erase_unit(&mut self, u: u32) -> bool {
            let from = board::FS_BASE + u * board::FS_UNIT;
            with_flash(|_, erase| erase(from, board::FS_UNIT, 1 << 16, 0xD8)); // 64 KB blocks where possible
            true
        }
    }
}

#[cfg(all(target_arch = "arm", target_os = "none", not(rp2040)))]
mod dev {
    use super::*;
    pub struct Dev;
    impl Dev {
        pub const fn new() -> Dev {
            Dev
        }
    }
    const F4_FLASH: u32 = 0x4002_3C00;
    const F1_FLASH: u32 = 0x4002_2000;
    fn unlock() {
        let (keyr, cr) = if board::F4 { (F4_FLASH + 0x04, F4_FLASH + 0x10) } else { (F1_FLASH + 0x04, F1_FLASH + 0x10) };
        if rd(cr) & (1 << 31) != 0 || (!board::F4 && rd(cr) & (1 << 7) != 0) {
            wr(keyr, 0x4567_0123);
            wr(keyr, 0xCDEF_89AB);
        }
    }
    fn wait() {
        let sr = if board::F4 { F4_FLASH + 0x0C } else { F1_FLASH + 0x0C };
        let bsy = if board::F4 { 1 << 16 } else { 1 };
        while rd(sr) & bsy != 0 {}
    }
    impl FlashDev for Dev {
        fn read(&mut self, off: u32, buf: &mut [u8]) {
            let p = (board::FS_BASE + off) as *const u8;
            for (i, b) in buf.iter_mut().enumerate() {
                *b = unsafe { core::ptr::read_volatile(p.add(i)) };
            }
        }
        fn program(&mut self, off: u32, data: &[u8]) -> bool {
            unlock();
            let base = board::FS_BASE + off;
            critical(|| {
                if board::F4 {
                    wait();
                    wr(F4_FLASH + 0x10, (rd(F4_FLASH + 0x10) & !(0b11 << 8)) | 1); // PSIZE x8, PG
                    for (i, &b) in data.iter().enumerate() {
                        unsafe { core::ptr::write_volatile((base + i as u32) as *mut u8, b) };
                        wait();
                    }
                    wr(F4_FLASH + 0x10, rd(F4_FLASH + 0x10) & !1);
                } else {
                    wait();
                    wr(F1_FLASH + 0x10, 1); // PG: halfwords
                    let mut i = 0;
                    while i + 1 < data.len() + 1 {
                        let lo = data[i];
                        let hi = if i + 1 < data.len() { data[i + 1] } else { 0xFF };
                        unsafe { core::ptr::write_volatile((base + i as u32) as *mut u16, u16::from_le_bytes([lo, hi])) };
                        wait();
                        i += 2;
                    }
                    wr(F1_FLASH + 0x10, 0);
                }
            });
            let sr = if board::F4 { F4_FLASH + 0x0C } else { F1_FLASH + 0x0C };
            let err = rd(sr) & if board::F4 { 0xF2 } else { 0x14 };
            if err != 0 {
                wr(sr, err); // clear the error flags
                return false;
            }
            true
        }
        fn erase_unit(&mut self, u: u32) -> bool {
            unlock();
            let from = board::FS_BASE + u * board::FS_UNIT;
            critical(|| {
                if board::F4 {
                    // sector number of the unit (board::FS_SECTORS: the sectors of unit 0 and 1)
                    let sector = if u == 0 { board::FS_SECTORS.0 } else { board::FS_SECTORS.1 };
                    wait();
                    wr(F4_FLASH + 0x10, (rd(F4_FLASH + 0x10) & !(0b11 << 8 | 0xF << 3)) | 2 | (sector << 3)); // SER, SNB
                    wr(F4_FLASH + 0x10, rd(F4_FLASH + 0x10) | (1 << 16)); // STRT
                    wait();
                    wr(F4_FLASH + 0x10, rd(F4_FLASH + 0x10) & !(2 | 0xF << 3));
                } else {
                    let mut page = from;
                    while page < from + board::FS_UNIT {
                        wait();
                        wr(F1_FLASH + 0x10, 2); // PER
                        wr(F1_FLASH + 0x14, page); // AR
                        wr(F1_FLASH + 0x10, 2 | (1 << 6)); // STRT
                        wait();
                        wr(F1_FLASH + 0x10, 0);
                        page += 1024;
                    }
                }
            });
            true
        }
    }
}

#[cfg(target_arch = "avr")]
mod dev {
    use super::*;
    pub struct Dev;
    impl Dev {
        pub const fn new() -> Dev {
            Dev
        }
    }
    const EECR: u16 = 0x3F;
    const EEDR: u16 = 0x40;
    const EEARL: u16 = 0x41;
    const EEARH: u16 = 0x42;
    fn ee_read(a: u16) -> u8 {
        while rd(EECR) & 2 != 0 {}
        wr(EEARH, (a >> 8) as u8);
        wr(EEARL, a as u8);
        wr(EECR, 1); // EERE
        rd(EEDR)
    }
    fn ee_write(a: u16, v: u8) {
        if ee_read(a) == v {
            return;
        }
        while rd(EECR) & 2 != 0 {}
        wr(EEARH, (a >> 8) as u8);
        wr(EEARL, a as u8);
        wr(EEDR, v);
        critical(|| {
            // EEMPE then EEPE within four cycles
            unsafe { core::arch::asm!("sbi 0x1F, 2", "sbi 0x1F, 1", options(nostack)) };
        });
    }
    impl FlashDev for Dev {
        fn read(&mut self, off: u32, buf: &mut [u8]) {
            for (i, b) in buf.iter_mut().enumerate() {
                *b = ee_read(off as u16 + i as u16);
            }
        }
        fn program(&mut self, off: u32, data: &[u8]) -> bool {
            for (i, &b) in data.iter().enumerate() {
                ee_write(off as u16 + i as u16, b);
            }
            true
        }
        fn erase_unit(&mut self, u: u32) -> bool {
            let from = (u * board::FS_UNIT) as u16;
            for a in from..from + board::FS_UNIT as u16 {
                ee_write(a, 0xFF);
            }
            true
        }
    }
}

static mut FS: Fs<dev::Dev> = Fs::new(dev::Dev::new(), board::FS_UNIT);

fn fs() -> &'static mut Fs<dev::Dev> {
    unsafe { &mut *(&raw mut FS) }
}

// ---- mcu.storage: keys ----------------------------------------------------------

/// A key (no leading "/"), checked.
fn key_ok(k: &Str) -> bool {
    let b = k.as_bytes();
    if b.is_empty() || b.len() > NAME_MAX || b[0] == b'/' {
        return fs_err(b"a key is 1..48 characters and does not start with '/'");
    }
    true
}

/// `mcu.storage.set(key, ...)`: what was printed into the call, as the value.
pub fn storage_set(key: Str) -> bool {
    let d = stage_take_fs();
    if !key_ok(&key) {
        return false;
    }
    if fs().write(key.as_bytes(), d.as_slice()) {
        fs_ok();
        true
    } else {
        fs_err(b"the storage is full (or not mounted)")
    }
}

/// `mcu.storage.get(key)`: the value as a str ("" when missing).
pub fn storage_get(key: Str) -> Str {
    let mut buf = [0u8; SN];
    let n = fs().read(key.as_bytes(), 0, &mut buf);
    Str::of_lossy(&buf[..n])
}

/// `mcu.storage.getInt(key, default)`.
pub fn storage_get_int(key: Str, default: i32) -> i32 {
    let s = storage_get(key);
    if s.len() == 0 {
        return default;
    }
    s.parse_int().unwrap_or(default)
}

pub fn storage_has(key: Str) -> bool {
    fs().find(key.as_bytes()).is_some()
}

pub fn storage_remove(key: Str) -> bool {
    fs().remove(key.as_bytes())
}

/// `mcu.storage.keys()`: how many; `mcu.storage.key(i)`.
pub fn storage_count() -> i32 {
    // every live name that does not start with '/'
    let mut out = [0u8; NAME_MAX];
    let mut i = 0;
    let mut k = 0;
    while let Some(n) = fs().nth(i, b"", &mut out) {
        if n > 0 && out[0] != b'/' {
            k += 1;
        }
        i += 1;
    }
    k
}

pub fn storage_key(i: i32) -> Str {
    let mut out = [0u8; NAME_MAX];
    let mut j = 0;
    let mut k = 0;
    while let Some(n) = fs().nth(j, b"", &mut out) {
        if n > 0 && out[0] != b'/' {
            if k == i {
                return Str::of_lossy(&out[..n]);
            }
            k += 1;
        }
        j += 1;
    }
    Str::EMPTY
}

/// Removes every key (files stay).
pub fn storage_clear() {
    while storage_count() > 0 {
        let k = storage_key(0);
        if !fs().remove(k.as_bytes()) {
            break;
        }
    }
}

// ---- mcu.fs: files ----------------------------------------------------------------

fn path_ok(p: &Str) -> bool {
    let b = p.as_bytes();
    if b.len() < 2 || b.len() > NAME_MAX || b[0] != b'/' {
        return fs_err(b"a path is \"/name\" (up to 48 characters)");
    }
    true
}

pub fn fs_exists(p: Str) -> bool {
    path_ok(&p) && fs().find(p.as_bytes()).is_some()
}

/// Size in bytes, -1 when missing.
pub fn fs_size(p: Str) -> i32 {
    match fs().size(p.as_bytes()) {
        Some(n) => n as i32,
        None => -1,
    }
}

/// `mcu.fs.write(path, ...)`: replaces the file with what was printed.
pub fn fs_write(p: Str) -> bool {
    let d = stage_take_fs();
    if !path_ok(&p) {
        return false;
    }
    if d.len() > FS_MAX {
        return fs_err(b"a file holds at most FS_MAX bytes (see the README)");
    }
    if fs().write(p.as_bytes(), d.as_slice()) {
        fs_ok();
        true
    } else {
        fs_err(b"the flash store is full")
    }
}

/// `mcu.fs.append(path, ..., { max })`: adds what was printed; over `max`
/// bytes the oldest lines are dropped (a rotating log). `max` 0 = `FS_MAX`.
pub fn fs_append(p: Str, max: i32) -> bool {
    let d = stage_take_fs();
    if !path_ok(&p) {
        return false;
    }
    let max = if max <= 0 || max as usize > FS_MAX { FS_MAX } else { max as usize };
    unsafe {
        let buf = &mut *(&raw mut FBUF);
        let old = fs().read(p.as_bytes(), 0, &mut buf[..max]);
        let add = d.as_slice();
        let mut total = old + add.len();
        let mut start = 0;
        if total > max {
            // drop from the front, at a line start
            let drop = total - max;
            let mut s = drop.min(old);
            while s < old && buf[s.saturating_sub(1)] != b'\n' && s > 0 {
                s += 1;
            }
            start = s;
            total = old - start + add.len();
            if total > max {
                // a single addition larger than max: keep its tail
                let keep = max;
                let skip = add.len() - keep;
                if fs().write(p.as_bytes(), &add[skip..]) {
                    fs_ok();
                    return true;
                }
                return fs_err(b"the flash store is full");
            }
        }
        buf.copy_within(start..old, 0);
        let kept = old - start;
        buf[kept..kept + add.len()].copy_from_slice(add);
        if fs().write(p.as_bytes(), &buf[..kept + add.len()]) {
            fs_ok();
            true
        } else {
            fs_err(b"the flash store is full")
        }
    }
}

/// `mcu.fs.readText(path)`: the first `--text` bytes.
pub fn fs_read_text(p: Str) -> Str {
    let mut buf = [0u8; SN];
    let n = fs().read(p.as_bytes(), 0, &mut buf);
    Str::of_lossy(&buf[..n])
}

/// `mcu.fs.read(path, from, n)`: bytes.
pub fn fs_read(p: Str, from: i32, n: i32) -> Bytes {
    let mut b = Bytes::EMPTY;
    let want = if n <= 0 || n as usize > BN { BN } else { n as usize };
    let mut tmp = [0u8; 255];
    let k = fs().read(p.as_bytes(), from.max(0) as u32, &mut tmp[..want]);
    for &x in &tmp[..k] {
        b.d[b.n as usize] = x;
        b.n += 1;
    }
    b
}

/// `mcu.fs.lines(path)`: the number of lines; `mcu.fs.line(path, i)`: one of them.
pub fn fs_lines(p: Str) -> i32 {
    unsafe {
        let buf = &mut *(&raw mut FBUF);
        let n = fs().read(p.as_bytes(), 0, buf);
        let mut lines = 0;
        for &c in &buf[..n] {
            if c == b'\n' {
                lines += 1;
            }
        }
        if n > 0 && buf[n - 1] != b'\n' {
            lines += 1;
        }
        lines
    }
}

pub fn fs_line(p: Str, i: i32) -> Str {
    unsafe {
        let buf = &mut *(&raw mut FBUF);
        let n = fs().read(p.as_bytes(), 0, buf);
        let mut k = 0;
        let mut start = 0;
        for j in 0..=n {
            if j == n || buf[j] == b'\n' {
                if k == i {
                    let mut end = j;
                    if end > start && buf[end - 1] == b'\r' {
                        end -= 1;
                    }
                    return Str::of_lossy(&buf[start..end]);
                }
                k += 1;
                start = j + 1;
                if j == n {
                    break;
                }
            }
        }
        Str::EMPTY
    }
}

pub fn fs_remove(p: Str) -> bool {
    if !path_ok(&p) {
        return false;
    }
    if fs().remove(p.as_bytes()) {
        fs_ok();
        true
    } else {
        fs_err(b"not found")
    }
}

pub fn fs_rename(from: Str, to: Str) -> bool {
    if !path_ok(&from) || !path_ok(&to) {
        return false;
    }
    unsafe {
        let buf = &mut *(&raw mut FBUF);
        if fs().find(from.as_bytes()).is_none() {
            return fs_err(b"not found");
        }
        let n = fs().read(from.as_bytes(), 0, buf);
        if !fs().write(to.as_bytes(), &buf[..n]) {
            return fs_err(b"the flash store is full");
        }
        fs().remove(from.as_bytes());
        fs_ok();
        true
    }
}

/// `mcu.fs.list(prefix)`: the number of files whose path starts with `prefix`; `mcu.fs.entry(i)`.
static mut LIST_PREFIX: Str = Str::EMPTY;

pub fn fs_list(prefix: Str) -> i32 {
    unsafe { LIST_PREFIX = prefix };
    let p = unsafe { LIST_PREFIX };
    let pre = if p.len() == 0 { &b"/"[..] } else { p.as_bytes() };
    fs().count(pre) as i32
}

pub fn fs_entry(i: i32) -> Str {
    let p = unsafe { LIST_PREFIX };
    let pre = if p.len() == 0 { &b"/"[..] } else { p.as_bytes() };
    let mut out = [0u8; NAME_MAX];
    match fs().nth(i.max(0) as usize, pre, &mut out) {
        Some(n) => Str::of_lossy(&out[..n]),
        None => Str::EMPTY,
    }
}

pub fn fs_entry_size(i: i32) -> i32 {
    let name = fs_entry(i);
    if name.len() == 0 { -1 } else { fs_size(name) }
}

pub fn fs_format() -> bool {
    fs().format()
}

/// Free bytes for new records in the current unit (a write may also collect).
pub fn fs_free() -> i32 {
    fs().free() as i32
}

pub fn fs_total() -> i32 {
    (board::FS_UNIT - 8) as i32
}

// ---- the data of a write, printed into a buffer ------------------------------------

static mut FS_STAGE: [u8; FS_MAX] = [0; FS_MAX];
static mut FS_STAGE_N: usize = 0;
static mut FS_PREV_EMIT: Option<fn(u8, u8)> = None;

fn fs_stage_emit(_h: u8, b: u8) {
    unsafe {
        if FS_STAGE_N < FS_MAX {
            FS_STAGE[FS_STAGE_N] = b;
            FS_STAGE_N += 1;
        }
    }
}

pub fn fs_stage_begin() -> Saved {
    unsafe {
        FS_STAGE_N = 0;
        FS_PREV_EMIT = NET_EMIT;
        NET_EMIT = Some(fs_stage_emit);
    }
    sink_net(0)
}

struct FsStaged {
    n: usize,
}
impl FsStaged {
    fn as_slice(&self) -> &'static [u8] {
        unsafe { core::slice::from_raw_parts((&raw const FS_STAGE) as *const u8, self.n) }
    }
    fn len(&self) -> usize {
        self.n
    }
}

fn stage_take_fs() -> FsStaged {
    unsafe {
        let n = FS_STAGE_N;
        FS_STAGE_N = 0;
        NET_EMIT = FS_PREV_EMIT;
        FsStaged { n }
    }
}
