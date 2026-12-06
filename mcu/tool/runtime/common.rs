// ==== shared by every chip (runtime/common.rs) ===============================
// Uses the chip part above: putc, flush, irq_off, line_entry, pbyte, micros_u32,
// millis, critical, idle.

// ---- constant strings ---------------------------------------------------------

/// A constant string that stays in flash on the AVR (read back with `lpm`);
/// an ordinary constant elsewhere. Used for every string the program prints.
#[macro_export]
macro_rules! pstr {
    ($s:literal) => {{
        #[cfg_attr(target_arch = "avr", link_section = ".progmem.data")]
        static S: [u8; $s.len()] = *$s;
        &S
    }};
}

pub fn print_p(s: &'static [u8]) {
    let p = s.as_ptr();
    for i in 0..s.len() {
        emit(pbyte(unsafe { p.add(i) }));
    }
}

// ---- output sink: the console, a str being built, or a network connection ----

/// Where `emit` writes: 0 console, 1 the str being built (`SINK_STR`), 2 a
/// network connection (`SINK_H`, through `NET_EMIT`).
static mut SINK: u8 = 0;
static mut SINK_H: u8 = 0;
static mut SINK_STR: Str = Str::EMPTY;
static mut SINK_LINE: u16 = 0;
/// Set by the network runtime: writes a byte to connection `h`.
pub static mut NET_EMIT: Option<fn(u8, u8)> = None;

/// Writes a byte of printed output to the current sink.
#[inline(never)]
pub fn emit(b: u8) {
    unsafe {
        match SINK {
            0 => putc(b),
            1 => {
                let s = &mut *(&raw mut SINK_STR);
                if s.n as usize >= SN {
                    SINK = 0;
                    fail(E_STR_FULL, SINK_LINE);
                }
                s.d[s.n as usize] = b;
                s.n += 1;
            }
            _ => {
                if let Some(f) = NET_EMIT {
                    f(SINK_H, b)
                }
            }
        }
    }
}

/// What `str_begin` / `sink_net` replaced, restored by `str_end` / `sink_end`
/// (so building a str inside a print, or a print inside a network write, works).
pub struct Saved {
    sink: u8,
    h: u8,
    line: u16,
    s: Str,
}

fn sink_save() -> Saved {
    unsafe { Saved { sink: SINK, h: SINK_H, line: SINK_LINE, s: SINK_STR } }
}

/// Starts building a str (a template string as a value).
pub fn str_begin(line: u16) -> Saved {
    let saved = sink_save();
    unsafe {
        SINK = 1;
        SINK_LINE = line;
        SINK_STR = Str::EMPTY;
    }
    saved
}

/// The str built since `str_begin`.
pub fn str_end(saved: Saved) -> Str {
    unsafe {
        let s = SINK_STR;
        sink_end(saved);
        s
    }
}

/// Sends printed output to network connection `h` until `sink_end`.
#[allow(dead_code)]
pub fn sink_net(h: u8) -> Saved {
    let saved = sink_save();
    unsafe {
        SINK = 2;
        SINK_H = h;
    }
    saved
}

pub fn sink_end(saved: Saved) {
    unsafe {
        SINK = saved.sink;
        SINK_H = saved.h;
        SINK_LINE = saved.line;
        SINK_STR = saved.s;
    }
}

/// The bytes themselves (network sends), not their printed form.
pub fn emit_raw(b: &Bytes) {
    for &x in b.as_slice() {
        emit(x);
    }
}

/// Around a print statement or a template: with preemptive tasks, no other
/// task's bytes get between ours (a recursive lock; nothing without tasks).
pub fn out_lock() {
    if crate::TASK_SLOTS > 0 {
        task_out_lock();
    }
}
pub fn out_unlock() {
    if crate::TASK_SLOTS > 0 {
        task_out_unlock();
    }
}

pub fn print_str(s: &Str) {
    for &b in s.as_bytes() {
        emit(b);
    }
}

// ---- printing -------------------------------------------------------------

pub fn print_int(v: i32) {
    // digits in reverse order, then printed backwards (no index can go out of range)
    let mut buf = [0u8; 10];
    let mut len = 0;
    let mut n = v.unsigned_abs();
    while len < buf.len() {
        buf[len] = b'0' + (n % 10) as u8;
        len += 1;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    if v < 0 {
        emit(b'-');
    }
    while len > 0 {
        len -= 1;
        emit(buf[len]);
    }
}

pub fn print_bool(v: bool) {
    if v { print_p(crate::pstr!(b"true")) } else { print_p(crate::pstr!(b"false")) }
}

pub fn print_dur(ms: i32) {
    print_int(ms);
    print_p(crate::pstr!(b"ms"));
}

pub fn print_bytes(b: Bytes) {
    emit(b'[');
    for (i, &x) in b.as_slice().iter().enumerate() {
        if i > 0 {
            emit(b',');
            emit(b' ');
        }
        print_int(x as i32);
    }
    emit(b']');
}

pub fn newline() {
    emit(b'\r');
    emit(b'\n');
}

// ---- runtime errors -------------------------------------------------------

pub const E_OVERFLOW: u8 = 1;
pub const E_DIV_ZERO: u8 = 2;
pub const E_NEG_POW: u8 = 3;
pub const E_NO_RETURN: u8 = 4;
pub const E_PIN_UNSET: u8 = 5;
pub const E_INDEX: u8 = 6;
pub const E_BYTE: u8 = 7;
pub const E_BYTES_FULL: u8 = 8;
pub const E_INPUT_ONLY: u8 = 9;
pub const E_UNSET: u8 = 10;
pub const E_PWM_FREQ: u8 = 11;
pub const E_NO_UNIT: u8 = 12;
pub const E_I2C_FREQ: u8 = 13;
pub const E_STR_FULL: u8 = 14;
pub const E_NOT_INT: u8 = 15;
pub const E_NET: u8 = 16;
pub const E_STACK: u8 = 17;
pub const E_RANGE: u8 = 18;
pub const E_SHIFT: u8 = 19;
pub const E_CHAR: u8 = 20;

fn message(code: u8) -> &'static [u8] {
    match code {
        E_OVERFLOW => crate::pstr!(b"integer overflow"),
        E_RANGE => crate::pstr!(b"value out of range for its sized type"),
        E_SHIFT => crate::pstr!(b"negative shift count"),
        E_CHAR => crate::pstr!(b"a char is exactly one character"),
        E_DIV_ZERO => crate::pstr!(b"division by zero"),
        E_NEG_POW => crate::pstr!(b"negative integer exponent in '**'"),
        E_NO_RETURN => crate::pstr!(b"function ended without returning a value"),
        E_PIN_UNSET => crate::pstr!(b"pin used before it was configured"),
        E_INDEX => crate::pstr!(b"index out of range"),
        E_BYTE => crate::pstr!(b"a byte must be 0..255"),
        E_BYTES_FULL => crate::pstr!(b"too many values for a bytes value (see --bytes)"),
        E_INPUT_ONLY => crate::pstr!(b"this GPIO is input only"),
        E_UNSET => crate::pstr!(b"peripheral used before it was created"),
        E_PWM_FREQ => crate::pstr!(b"PWM frequency out of range for this pin"),
        E_NO_UNIT => crate::pstr!(b"no free hardware unit (too many PWM frequencies / channels)"),
        E_I2C_FREQ => crate::pstr!(b"I2C frequency must be 10000..400000"),
        E_STR_FULL => crate::pstr!(b"string too long for a str value (see --text)"),
        E_NOT_INT => crate::pstr!(b"not an integer"),
        E_NET => crate::pstr!(b"network object used before it was created"),
        E_STACK => crate::pstr!(b"task stack overflow (give it a larger stack)"),
        _ => crate::pstr!(b"error"),
    }
}

/// Stops the program: `[fogu] runtime error at app.fg:LINE: message`.
#[cold]
#[inline(never)]
pub fn fail(code: u8, line: u16) -> ! {
    irq_off();
    unsafe { SINK = 0 };
    print_p(crate::pstr!(b"\r\n[fogu] runtime error"));
    if line > 0 {
        print_p(crate::pstr!(b" at "));
        print_source(line);
    }
    print_p(crate::pstr!(b": "));
    print_p(message(code));
    stop()
}

/// `file.fg:LINE` of a line number of the program: the program's own file, or
/// the imported module the line belongs to (`crate::source_of`, generated).
fn print_source(line: u16) {
    let (file, l) = crate::source_of(line);
    print_p(file);
    putc(b':');
    print_int(l as i32);
}

fn stop() -> ! {
    print_p(crate::pstr!(b" (program stopped)\r\n"));
    flush();
    loop {
        core::hint::spin_loop();
    }
}

/// Any other panic (should not happen): the Fogu line from `LINE_MAP`.
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    irq_off();
    unsafe { SINK = 0 };
    print_p(crate::pstr!(b"\r\n[fogu] runtime error"));
    if let Some(loc) = info.location() {
        if loc.file().ends_with("main.rs") {
            let l = loc.line() as usize;
            if l > 0 && l <= crate::LINE_MAP.len() && line_entry(l - 1) > 0 {
                print_p(crate::pstr!(b" at "));
                print_source(line_entry(l - 1));
            }
        }
    }
    #[cfg(not(target_arch = "avr"))]
    if let Some(msg) = info.message().as_str() {
        print_p(crate::pstr!(b": "));
        for &b in msg.as_bytes() {
            emit(b);
        }
    }
    stop()
}

// ---- checked arithmetic (Fogu stops on overflow and division by zero) -----

#[inline(always)]
pub fn add(a: i32, b: i32, line: u16) -> i32 {
    match a.checked_add(b) {
        Some(v) => v,
        None => fail(E_OVERFLOW, line),
    }
}
#[inline(always)]
pub fn sub(a: i32, b: i32, line: u16) -> i32 {
    match a.checked_sub(b) {
        Some(v) => v,
        None => fail(E_OVERFLOW, line),
    }
}
#[inline(always)]
pub fn mul(a: i32, b: i32, line: u16) -> i32 {
    // AVR: not checked_mul, whose helper (compiler_builtins' __mulosi4) writes
    // its overflow flag as 4 bytes where LLVM reserved a 2-byte C int, which
    // corrupts the caller's stack; a 64-bit product is checked instead
    #[cfg(target_arch = "avr")]
    {
        let p = a as i64 * b as i64;
        if p < i32::MIN as i64 || p > i32::MAX as i64 {
            fail(E_OVERFLOW, line)
        }
        p as i32
    }
    #[cfg(not(target_arch = "avr"))]
    match a.checked_mul(b) {
        Some(v) => v,
        None => fail(E_OVERFLOW, line),
    }
}
#[inline(always)]
pub fn div(a: i32, b: i32, line: u16) -> i32 {
    if b == 0 {
        fail(E_DIV_ZERO, line)
    }
    match a.checked_div(b) {
        Some(v) => v,
        None => fail(E_OVERFLOW, line),
    }
}
#[inline(always)]
pub fn rem(a: i32, b: i32, line: u16) -> i32 {
    if b == 0 {
        fail(E_DIV_ZERO, line)
    }
    match a.checked_rem(b) {
        Some(v) => v,
        None => fail(E_OVERFLOW, line),
    }
}
#[inline(always)]
pub fn neg(a: i32, line: u16) -> i32 {
    match a.checked_neg() {
        Some(v) => v,
        None => fail(E_OVERFLOW, line),
    }
}
/// A str bound to `char` (`let c: char = s`, a `char` parameter or result,
/// `char(s)`): it must be exactly one character.
#[inline(always)]
pub fn one_char(s: Str, line: u16) -> Str {
    if s.len() != 1 {
        fail(E_CHAR, line)
    }
    s
}
/// A value bound to a sized type (`let x: uint8 = v`, a `uint8` parameter or
/// result): it must be inside the type's range.
#[inline(always)]
pub fn range(v: i32, lo: i32, hi: i32, line: u16) -> i32 {
    if v < lo || v > hi {
        fail(E_RANGE, line)
    }
    v
}
/// `a << n`: bits shifted out are lost; 32 or more shifts everything out.
#[inline(always)]
pub fn shl(a: i32, n: i32, line: u16) -> i32 {
    if n < 0 {
        fail(E_SHIFT, line)
    }
    if n > 31 {
        0
    } else {
        ((a as u32) << n) as i32
    }
}
/// `a >> n`, keeping the sign.
#[inline(always)]
pub fn shr(a: i32, n: i32, line: u16) -> i32 {
    if n < 0 {
        fail(E_SHIFT, line)
    }
    a >> (if n > 31 { 31 } else { n })
}
/// `a ** b` for ints.
pub fn pow(a: i32, b: i32, line: u16) -> i32 {
    if b < 0 {
        fail(E_NEG_POW, line)
    }
    let mut r: i32 = 1;
    let mut i = 0;
    while i < b {
        r = mul(r, a, line);
        i += 1;
    }
    r
}

/// The top-level code has finished: the chip idles (handlers keep running).
pub fn finish() -> ! {
    flush();
    loop {
        poll();
        console_poll();
        if crate::TASK_SLOTS > 0 {
            yield_now();
        }
        core::hint::spin_loop();
    }
}

// ---- bytes ----------------------------------------------------------------

/// Up to `board::BYTES_N` bytes (`--bytes`, 64 by default, 32 on the AVR), by
/// value (`[1, 2, 3]` in Fogu; I2C, SPI and serial data).
const BN: usize = board::BYTES_N;
#[derive(Clone, Copy)]
pub struct Bytes {
    n: u8,
    d: [u8; BN],
}

/// An int that must be a byte.
#[inline(always)]
pub fn byte(v: i32, line: u16) -> u8 {
    if !(0..=255).contains(&v) {
        fail(E_BYTE, line)
    }
    v as u8
}

impl Bytes {
    pub const EMPTY: Bytes = Bytes { n: 0, d: [0; BN] };

    pub fn of(s: &[u8]) -> Bytes {
        let mut b = Bytes::EMPTY;
        for (d, &x) in b.d.iter_mut().zip(s) {
            *d = x;
            b.n += 1;
        }
        b
    }
    /// Appends a byte when there is room (the runtime's own building of values).
    pub fn push_lossy(&mut self, b: u8) {
        if (self.n as usize) < BN {
            self.d[self.n as usize] = b;
            self.n += 1;
        }
    }
    pub fn zeros(n: i32, line: u16) -> Bytes {
        if !(0..=BN as i32).contains(&n) {
            fail(E_BYTES_FULL, line)
        }
        let mut b = Bytes::EMPTY;
        b.n = n as u8;
        b
    }
    pub fn len(&self) -> i32 {
        self.n as i32
    }
    pub fn as_slice(&self) -> &[u8] {
        self.d.split_at(if self.n as usize > BN { BN } else { self.n as usize }).0
    }
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        let n = if self.n as usize > BN { BN } else { self.n as usize };
        self.d.split_at_mut(n).0
    }
    pub fn get(&self, i: i32, line: u16) -> i32 {
        match self.as_slice().get(i as usize) {
            Some(&x) if i >= 0 => x as i32,
            _ => fail(E_INDEX, line),
        }
    }
    pub fn set(&mut self, i: i32, v: i32, line: u16) {
        let x = byte(v, line);
        match self.as_mut_slice().get_mut(i as usize) {
            Some(d) if i >= 0 => *d = x,
            _ => fail(E_INDEX, line),
        }
    }
    pub fn push(&mut self, v: i32, line: u16) {
        let x = byte(v, line);
        match self.d.get_mut(self.n as usize) {
            Some(d) => *d = x,
            None => fail(E_BYTES_FULL, line),
        }
        self.n += 1;
    }
}

// ---- table: constant bytes in flash (`mcu.table([...])`) ------------------------

/// Constant bytes of any length that stay in flash (program memory on the
/// AVR, read with `lpm`): fonts, lookup tables, init sequences.
#[derive(Clone, Copy)]
pub struct Table {
    p: &'static [u8],
}

impl Table {
    pub const NONE: Table = Table { p: &[] };

    pub const fn of(p: &'static [u8]) -> Table {
        Table { p }
    }
    pub fn len(&self) -> i32 {
        self.p.len() as i32
    }
    pub fn get(&self, i: i32, line: u16) -> i32 {
        if i < 0 || i as usize >= self.p.len() {
            fail(E_INDEX, line)
        }
        pbyte(unsafe { self.p.as_ptr().add(i as usize) }) as i32
    }
    /// `n` bytes from position `i`, as a bytes value.
    pub fn slice(&self, i: i32, n: i32, line: u16) -> Bytes {
        let mut b = Bytes::zeros(n, line);
        if i < 0 || i as usize + n as usize > self.p.len() {
            fail(E_INDEX, line)
        }
        for (k, d) in b.as_mut_slice().iter_mut().enumerate() {
            *d = pbyte(unsafe { self.p.as_ptr().add(i as usize + k) });
        }
        b
    }
}

// ---- str: text values of up to board::STR_N bytes (--text) --------------------

const SN: usize = board::STR_N;

/// A string value: up to `--text` bytes (64 by default, 32 on the AVR), by value.
#[derive(Clone, Copy)]
pub struct Str {
    n: u8,
    d: [u8; SN],
}

impl PartialEq for Bytes {
    fn eq(&self, o: &Bytes) -> bool {
        self.as_slice() == o.as_slice()
    }
}

impl PartialEq for Str {
    fn eq(&self, o: &Str) -> bool {
        self.as_bytes() == o.as_bytes()
    }
}

impl Str {
    pub const EMPTY: Str = Str { n: 0, d: [0; SN] };

    /// A literal (in flash on the AVR).
    pub fn lit(s: &'static [u8], line: u16) -> Str {
        let mut r = Str::EMPTY;
        let p = s.as_ptr();
        for i in 0..s.len() {
            r.push(pbyte(unsafe { p.add(i) }), line);
        }
        r
    }
    /// `char(n)`: the one character with this code.
    pub fn of_code(n: i32, line: u16) -> Str {
        if !(0..=255).contains(&n) {
            fail(E_BYTE, line)
        }
        let mut r = Str::EMPTY;
        r.push(n as u8, line);
        r
    }
    /// `s.code()`: the code of the first character.
    pub fn code(&self, line: u16) -> i32 {
        if self.n == 0 {
            fail(E_INDEX, line)
        }
        self.d[0] as i32
    }
    /// From received bytes, cut at the capacity (no error).
    pub fn of_lossy(s: &[u8]) -> Str {
        let mut r = Str::EMPTY;
        for &b in s.iter().take(SN) {
            r.d[r.n as usize] = b;
            r.n += 1;
        }
        r
    }
    pub fn push(&mut self, b: u8, line: u16) {
        if self.n as usize >= SN {
            fail(E_STR_FULL, line);
        }
        self.d[self.n as usize] = b;
        self.n += 1;
    }
    pub fn as_bytes(&self) -> &[u8] {
        self.d.split_at(if self.n as usize > SN { SN } else { self.n as usize }).0
    }
    /// Appends what fits (no error at the capacity): for status texts.
    pub fn push_lossy(&mut self, b: u8) {
        if (self.n as usize) < SN {
            self.d[self.n as usize] = b;
            self.n += 1;
        }
    }
    pub fn push_bytes_lossy(&mut self, s: &[u8]) {
        for &b in s {
            self.push_lossy(b);
        }
    }
    pub fn push_int_lossy(&mut self, v: i32) {
        let mut buf = [0u8; 11];
        let mut len = 0;
        let mut n = v.unsigned_abs();
        loop {
            buf[len] = b'0' + (n % 10) as u8;
            len += 1;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        if v < 0 {
            self.push_lossy(b'-');
        }
        while len > 0 {
            len -= 1;
            self.push_lossy(buf[len]);
        }
    }
    pub fn len(&self) -> i32 {
        self.n as i32
    }
    pub fn concat(a: Str, b: Str, line: u16) -> Str {
        let mut r = a;
        for &x in b.as_bytes() {
            r.push(x, line);
        }
        r
    }
    pub fn starts_with(&self, o: &Str) -> bool {
        self.as_bytes().starts_with(o.as_bytes())
    }
    pub fn ends_with(&self, o: &Str) -> bool {
        self.as_bytes().ends_with(o.as_bytes())
    }
    /// Byte index of `o`, or -1.
    pub fn index_of(&self, o: &Str) -> i32 {
        let (h, n) = (self.as_bytes(), o.as_bytes());
        if n.is_empty() {
            return 0;
        }
        if n.len() > h.len() {
            return -1;
        }
        for i in 0..=h.len() - n.len() {
            if &h[i..i + n.len()] == n {
                return i as i32;
            }
        }
        -1
    }
    pub fn contains(&self, o: &Str) -> bool {
        self.index_of(o) >= 0
    }
    /// Bytes `a..b` (clamped).
    pub fn slice(&self, a: i32, b: i32) -> Str {
        let n = self.n as i32;
        let a = a.clamp(0, n) as usize;
        let b = b.clamp(0, n) as usize;
        if a >= b {
            return Str::EMPTY;
        }
        Str::of_lossy(&self.as_bytes()[a..b])
    }
    pub fn trim(&self) -> Str {
        let d = self.as_bytes();
        let mut a = 0;
        let mut b = d.len();
        while a < b && d[a].is_ascii_whitespace() {
            a += 1;
        }
        while b > a && d[b - 1].is_ascii_whitespace() {
            b -= 1;
        }
        Str::of_lossy(&d[a..b])
    }
    pub fn upper(&self) -> Str {
        let mut r = *self;
        for x in r.d.iter_mut() {
            *x = x.to_ascii_uppercase();
        }
        r
    }
    pub fn lower(&self) -> Str {
        let mut r = *self;
        for x in r.d.iter_mut() {
            *x = x.to_ascii_lowercase();
        }
        r
    }
    /// `int(s)`: a decimal integer (spaces around allowed); anything else stops the program.
    pub fn to_int(&self, line: u16) -> i32 {
        match self.parse_int() {
            Some(v) => v,
            None => fail(E_NOT_INT, line),
        }
    }
    pub fn parse_int(&self) -> Option<i32> {
        // a plain index loop (a slice pattern here was miscompiled for the AVR)
        let t = self.trim();
        let n = t.n as usize;
        let mut i = 0;
        let mut neg = false;
        if n > 0 && (t.d[0] == b'-' || t.d[0] == b'+') {
            neg = t.d[0] == b'-';
            i = 1;
        }
        if i >= n {
            return None;
        }
        let mut v: i32 = 0;
        while i < n {
            let c = t.d[i];
            if c < b'0' || c > b'9' {
                return None;
            }
            let d = (c - b'0') as i32;
            if v > (i32::MAX - d) / 10 {
                return None;
            }
            v = v * 10 + d;
            i += 1;
        }
        Some(if neg { -v } else { v })
    }
    pub fn bytes(&self) -> Bytes {
        let mut b = Bytes::EMPTY;
        for &x in self.as_bytes().iter().take(BN) {
            b.d[b.n as usize] = x;
            b.n += 1;
        }
        b
    }
}

impl Bytes {
    /// `b.text()`: the bytes as a str (cut at the str capacity).
    pub fn text(&self) -> Str {
        Str::of_lossy(self.as_slice())
    }
}

/// `mcu.serial.readLine()`: waits for a line (handlers run meanwhile); the
/// line end (LF or CR LF) is not part of it; longer lines are cut.
pub fn read_line() -> Str {
    let mut r = Str::EMPTY;
    loop {
        let c = getc();
        if c < 0 {
            poll();
            console_poll();
            continue;
        }
        let c = c as u8;
        if c == b'\n' {
            if r.n > 0 && r.d[r.n as usize - 1] == b'\r' {
                r.n -= 1;
            }
            return r;
        }
        if (r.n as usize) < SN {
            r.d[r.n as usize] = c;
            r.n += 1;
        }
    }
}

// ---- analog inputs: averaging, resolution, change / threshold events ----------

/// `mcu.adc(pin)` / `mcu.analog(pin, { samples, resolution, reference })`.
#[derive(Clone, Copy)]
pub struct Analog {
    adc: Adc,
    samples: u8,
    bits: u8,
    internal: bool,
}

impl Analog {
    pub const NONE: Analog = Analog { adc: Adc::NONE, samples: 1, bits: 0, internal: false };

    pub fn new(adc: Adc, samples: i32, bits: i32, internal: bool) -> Analog {
        Analog { adc, samples: samples.clamp(1, 255) as u8, bits: bits.clamp(0, 16) as u8, internal }
    }
    /// The reading, averaged over `samples`, scaled to `resolution` bits (the chip's by default).
    pub fn read(self) -> i32 {
        let mut sum: i32 = 0;
        for _ in 0..self.samples {
            sum += self.adc.read_ref(self.internal);
        }
        let v = sum / self.samples as i32;
        if self.bits == 0 || self.bits as u32 == ADC_BITS {
            v
        } else {
            let max_in = (1i32 << ADC_BITS) - 1;
            let max_out = (1i32 << self.bits) - 1;
            ((v as i64 * max_out as i64 + max_in as i64 / 2) / max_in as i64) as i32
        }
    }
    pub fn millivolts(self) -> i32 {
        let mut sum: i32 = 0;
        for _ in 0..self.samples {
            sum += self.adc.millivolts_ref(self.internal);
        }
        sum / self.samples as i32
    }
    /// The resolution of `read()` in bits.
    pub fn bits(self) -> i32 {
        if self.bits == 0 { ADC_BITS as i32 } else { self.bits as i32 }
    }
    /// `onChange(h, { delta, every })`: the handler runs when the reading moved by `delta` or more.
    pub fn on_change(self, slot: u8, delta: i32, every: i32) {
        watch_add(self, 0, delta.max(1), every, slot);
    }
    /// `onAbove(v, h)` / `onBelow(v, h)`: when the reading crosses `v` upwards / downwards.
    pub fn on_above(self, v: i32, slot: u8, every: i32) {
        watch_add(self, 1, v, every, slot);
    }
    pub fn on_below(self, v: i32, slot: u8, every: i32) {
        watch_add(self, 2, v, every, slot);
    }
}

const NWATCH: usize = 8;
#[derive(Clone, Copy)]
struct Watch {
    a: Analog,
    kind: u8,
    param: i32,
    last: i32,
    slot: u8,
    every: i32,
    next: i32,
    value: i32,
    pending: bool,
    armed: bool,
}
const NO_WATCH: Watch = Watch { a: Analog::NONE, kind: 0, param: 0, last: 0, slot: 0xFF, every: 50, next: 0, value: 0, pending: false, armed: false };
static mut WATCHES: [Watch; NWATCH] = [NO_WATCH; NWATCH];
static mut NWATCHES: usize = 0;

fn watch_add(a: Analog, kind: u8, param: i32, every: i32, slot: u8) {
    unsafe {
        if NWATCHES >= NWATCH {
            fail(E_NO_UNIT, 0);
        }
        let v = a.read();
        WATCHES[NWATCHES] = Watch { a, kind, param, last: v, slot, every: every.max(1), next: millis(), value: v, pending: false, armed: true };
        NWATCHES += 1;
    }
}

/// Samples the watched inputs that are due (from poll).
fn analog_poll() {
    unsafe {
        let now = millis();
        for i in 0..NWATCHES {
            let w = &mut WATCHES[i];
            if now.wrapping_sub(w.next) < 0 {
                continue;
            }
            w.next = now.wrapping_add(w.every);
            let v = w.a.read();
            let fire = match w.kind {
                0 => (v - w.last).abs() >= w.param,
                1 => v >= w.param && w.last < w.param,
                _ => v <= w.param && w.last > w.param,
            };
            if fire {
                w.last = v;
                w.value = v;
                w.pending = true;
                event(w.slot);
            } else if w.kind != 0 {
                w.last = v;
            }
        }
    }
}

/// The next watch whose event waits for the handler in `slot`.
pub fn analog_take(slot: u8) -> Option<u8> {
    unsafe {
        for i in 0..NWATCHES {
            if WATCHES[i].pending && WATCHES[i].slot == slot {
                WATCHES[i].pending = false;
                return Some(i as u8);
            }
        }
    }
    None
}

/// The reading that raised watch `i`'s event.
pub fn analog_value(i: u8) -> i32 {
    unsafe { WATCHES.get(i as usize).map(|w| w.value).unwrap_or(0) }
}

// ---- hardware timers: mcu.timer(period, h, { oneShot, immediate }) ------------
// Up to NT software timers on one hardware alarm per chip (hw_alarm_set /
// hw_alarm_stop / timers_isr in the chip part), microsecond periods. The
// alarm interrupt raises the timers' events: an immediate handler runs inside
// it, the others at the next delay / poll.

const NT: usize = 8;
#[derive(Clone, Copy)]
struct Tm {
    period: u32,
    next: u32,
    active: bool,
    one_shot: bool,
    slot: u8,
    fired: u32,
}
const NO_TM: Tm = Tm { period: 0, next: 0, active: false, one_shot: false, slot: 0xFF, fired: 0 };
static mut TIMERS: [Tm; NT] = [NO_TM; NT];
static mut NTIMERS: usize = 0;

/// A timer handle.
#[derive(Clone, Copy)]
pub struct Timer(pub u8);

/// Creates a running timer with `period_us` (at least 10 µs), handler `slot`.
pub fn timer_new(period_us: i32, one_shot: bool, slot: u8) -> Timer {
    let period = if period_us < 10 { 10 } else { period_us as u32 };
    unsafe {
        if NTIMERS >= NT {
            fail(E_NO_UNIT, 0);
        }
        let i = NTIMERS;
        NTIMERS += 1;
        critical(|| {
            TIMERS[i] = Tm { period, next: micros_u32().wrapping_add(period), active: true, one_shot, slot, fired: 0 };
            hw_alarm_update();
        });
        Timer(i as u8)
    }
}

/// Arms the hardware alarm for the nearest active timer (interrupts masked by the caller).
fn hw_alarm_update() {
    unsafe {
        let now = micros_u32();
        let mut best: Option<u32> = None;
        for t in (*(&raw const TIMERS)).iter().take(NTIMERS) {
            if t.active {
                let d = t.next.wrapping_sub(now) as i32;
                let d = if d < 5 { 5 } else { d as u32 };
                best = Some(match best {
                    Some(b) if b <= d => b,
                    _ => d,
                });
            }
        }
        match best {
            Some(d) => hw_alarm_set(now.wrapping_add(d)),
            None => hw_alarm_stop(),
        }
    }
}

/// The alarm interrupt: fires the due timers and re-arms.
pub fn timers_isr() {
    unsafe {
        let now = micros_u32();
        for i in 0..NTIMERS {
            let t = &mut TIMERS[i];
            if t.active && now.wrapping_sub(t.next) as i32 >= 0 {
                t.fired = t.fired.wrapping_add(1);
                if t.one_shot {
                    t.active = false;
                } else {
                    t.next = t.next.wrapping_add(t.period);
                    if now.wrapping_sub(t.next) as i32 >= 0 {
                        t.next = now.wrapping_add(t.period); // fell behind: no burst
                    }
                }
                event(t.slot);
            }
        }
        hw_alarm_update();
    }
}

impl Timer {
    pub const NONE: Timer = Timer(0xFF);
    fn t(self) -> &'static mut Tm {
        match unsafe { (*(&raw mut TIMERS)).get_mut(self.0 as usize) } {
            Some(t) if t.slot != 0xFF => t,
            _ => fail(E_UNSET, 0),
        }
    }
    pub fn cancel(self) {
        critical(|| {
            self.t().active = false;
            hw_alarm_update();
        });
    }
    /// Starts it again, a full period from now.
    pub fn restart(self) {
        critical(|| {
            let t = self.t();
            t.next = micros_u32().wrapping_add(t.period);
            t.active = true;
            hw_alarm_update();
        });
    }
    pub fn running(self) -> bool {
        self.t().active
    }
    /// How many times it has fired.
    pub fn count(self) -> i32 {
        self.t().fired as i32
    }
    pub fn period(self) -> i32 {
        self.t().period as i32
    }
    pub fn set_period(self, us: i32) {
        critical(|| {
            let t = self.t();
            t.period = if us < 10 { 10 } else { us as u32 };
            t.next = micros_u32().wrapping_add(t.period);
            hw_alarm_update();
        });
    }
}

// ---- events: interrupts set bits, poll() calls the Fogu handlers ------------

const NH: usize = crate::NHANDLERS;
static mut PENDING: u32 = 0;
/// Per handler: events run, events lost (a second one before the first ran), and
/// every event seen (`pin.pulseCount()`), counted inside the interrupt.
static mut HANDLED: [u32; NH] = [0; NH];
static mut MISSED: [u32; NH] = [0; NH];
static mut PULSES: [u32; NH] = [0; NH];
static mut DISPATCHING: bool = false;
/// Per handler: bit 0 rising wanted, bit 1 falling wanted, bit 7 debounced.
static mut EDGE_KIND: [u8; NH] = [0; NH];
static mut LAST_EDGE: [u16; NH] = [0; NH];
/// `mcu.every`: period (0 = not a timer) and next due time, in ms.
static mut PERIOD: [i32; NH] = [0; NH];
static mut NEXT: [i32; NH] = [0; NH];

/// Debounce time of `onPress` / `onRelease`.
const DEBOUNCE_MS: u16 = 30;

/// Remembers what an edge handler wants; returns the edges the hardware must
/// report (both for a debounced button: a press only counts after a quiet time).
pub fn edge_register(slot: u8, edge: u8, debounce: bool) -> u8 {
    // a level mode (4 low, 5 high) counts as the edge that reaches that level
    let kind = match edge {
        4 => 2,
        5 => 1,
        e => e & 3,
    };
    if let Some(k) = unsafe { (*(&raw mut EDGE_KIND)).get_mut(slot as usize) } {
        *k = kind | if debounce { 0x80 } else { 0 };
    }
    if debounce { 3 } else { edge }
}

// ---- gestures: a pin that changed, a click, a double click ------------------
//
// `pin.onChange`, `pin.onClick` and `pin.onDblClick` watch a pin either with
// its edge interrupt (the gesture is recognized inside the interrupt, so no
// press is lost while the program is busy) or without one, by sampling the pin
// at every `poll()` (no interrupt line is used: any pin works, and on the STM32
// two pins with the same number can both be watched). Either way the handler
// runs like every other one: at the next `delay` / `poll`, or inside the
// interrupt when it is `{ immediate: true }`.

const NG: usize = crate::NGESTURES;
/// The pin changed · a click (pressed, then released) · two clicks in the window.
const G_CHANGE: u8 = 1;
const G_CLICK: u8 = 2;
/// A watched pin: bit 6 of `EDGE_KIND` marks the slot of one with an interrupt.
const EDGE_GESTURE: u8 = 0x40;

#[derive(Clone, Copy)]
struct Gesture {
    pin: Pin,
    slot: u8,
    kind: u8,
    /// The level the gesture was last recognized at, and the last one sampled.
    level: bool,
    raw: bool,
    /// One click of a double click was seen, at `first` (ms).
    one: bool,
    /// When the level was last accepted (interrupt) / last seen changing (sampling).
    since: u16,
    /// Quiet time before a level counts (debounce) and the double-click window, in ms.
    quiet: u16,
    window: u16,
    first: i32,
}

static mut GESTURES: [Gesture; NG] = [Gesture { pin: Pin::NONE, slot: 0xFF, kind: 0, level: false, raw: false, one: false, since: 0, quiet: 0, window: 0, first: 0 }; NG];
static mut NGEST: u8 = 0;

/// `pin.onChange` (kind 1), `pin.onClick` (2), `pin.onDblClick` (3) for handler `slot`.
pub fn on_gesture(pin: Pin, kind: u8, slot: u8, interrupt: bool, quiet_ms: i32, window_ms: i32) {
    if NG == 0 {
        return;
    }
    let level = pin.read();
    let now = millis() as u16;
    critical(|| unsafe {
        let n = NGEST as usize;
        if n < NG {
            GESTURES[n] = Gesture { pin, slot, kind, level, raw: level, one: false, since: now, quiet: quiet_ms as u16, window: window_ms as u16, first: 0 };
            NGEST += 1;
        }
    });
    if interrupt {
        on_edge(pin, 3, slot, false);
        if let Some(k) = unsafe { (*(&raw mut EDGE_KIND)).get_mut(slot as usize) } {
            *k |= EDGE_GESTURE;
        }
    }
}

/// The pin of gesture `g` is now at `level` (accepted as stable): is that the gesture?
/// Call with interrupts masked (or from the interrupt).
unsafe fn gesture_step(g: usize, level: bool, now: i32) -> bool {
    unsafe {
        let s = &mut (*(&raw mut GESTURES))[g];
        if level == s.level {
            return false;
        }
        s.level = level;
        match s.kind {
            G_CHANGE => true,
            // a button to GND with a pull-up: released (high) after a press
            G_CLICK => level,
            _ => {
                if !level {
                    return false;
                }
                if s.one && now.wrapping_sub(s.first) <= s.window as i32 {
                    s.one = false;
                    true
                } else {
                    s.one = true;
                    s.first = now;
                    false
                }
            }
        }
    }
}

/// An edge on a pin watched with an interrupt (from the interrupt handler).
unsafe fn gesture_edge(slot: u8, level: bool) -> bool {
    unsafe {
        let now = millis();
        for g in 0..NGEST as usize {
            let s = &mut (*(&raw mut GESTURES))[g];
            if s.slot != slot {
                continue;
            }
            // contact bounce: edges right after an accepted one are ignored
            // (`gestures_poll` settles the level if the last one was)
            if (now as u16).wrapping_sub(s.since) < s.quiet {
                return false;
            }
            s.since = now as u16;
            s.raw = level;
            return gesture_step(g, level, now);
        }
        false
    }
}

/// Samples the watched pins: recognizes the gestures of the pins without an
/// interrupt, and settles the others after a bounce. Returns the handlers to run.
unsafe fn gestures_poll() -> u32 {
    let mut bits = 0;
    unsafe {
        let now = millis();
        for g in 0..NGEST as usize {
            let (pin, slot) = {
                let s = &(*(&raw const GESTURES))[g];
                (s.pin, s.slot)
            };
            let raw = pin.read();
            let fired = critical(|| {
                let s = &mut (*(&raw mut GESTURES))[g];
                if raw != s.raw {
                    s.raw = raw;
                    s.since = now as u16;
                    if s.quiet != 0 {
                        return false;
                    }
                }
                if raw == s.level || (now as u16).wrapping_sub(s.since) < s.quiet {
                    return false;
                }
                gesture_step(g, raw, now)
            });
            if fired && (slot as usize) < NH {
                PULSES[slot as usize] = PULSES[slot as usize].wrapping_add(1);
                bits |= 1 << slot;
            }
        }
    }
    bits
}

/// Called by the chip's interrupt handler: an edge on the pin of `slot`,
/// which now reads `level`.
pub fn edge_event(slot: u8, level: bool) {
    let i = slot as usize;
    if i >= NH {
        return;
    }
    unsafe {
        let kind = EDGE_KIND[i];
        if NG > 0 && kind & EDGE_GESTURE != 0 {
            if gesture_edge(slot, level) {
                event(slot);
            }
            return;
        }
        if kind & 0x80 != 0 {
            let now = millis() as u16;
            let quiet = now.wrapping_sub(LAST_EDGE[i]) >= DEBOUNCE_MS;
            LAST_EDGE[i] = now;
            let wanted = if level { kind & 1 != 0 } else { kind & 2 != 0 };
            if !quiet || !wanted {
                return;
            }
        }
    }
    event(slot);
}

/// Set while an immediate handler runs inside an interrupt.
static mut IN_ISR: bool = false;

/// True inside an immediate handler (waits are not possible there).
#[inline(always)]
pub fn in_isr() -> bool {
    unsafe { core::ptr::read_volatile(&raw const IN_ISR) }
}

/// An event for handler `slot` (from an interrupt): an immediate handler
/// (`{ immediate: true }`) runs now, inside the interrupt; the others run at
/// the next `delay` / `poll`.
pub fn event(slot: u8) {
    if slot as usize >= NH {
        return;
    }
    unsafe {
        let i = slot as usize;
        PULSES[i] = PULSES[i].wrapping_add(1);
        if crate::IMMEDIATE & (1 << slot) != 0 && !in_isr() {
            HANDLED[i] = HANDLED[i].wrapping_add(1);
            core::ptr::write_volatile(&raw mut IN_ISR, true);
            crate::dispatch(1 << slot);
            core::ptr::write_volatile(&raw mut IN_ISR, false);
            return;
        }
        let p = &raw mut PENDING;
        let set = || {
            let b = core::ptr::read_volatile(p);
            if b & (1 << slot) != 0 {
                MISSED[i] = MISSED[i].wrapping_add(1); // not run yet: this one merges into it
            }
            core::ptr::write_volatile(p, b | (1 << slot));
        };
        if crate::MULTICORE {
            critical(set);
        } else {
            set();
        }
    }
}

/// `mcu.handled(h)` / `mcu.missed(h)`: how often handler `slot` ran, and how
/// many of its events were lost because the earlier one had not run yet.
pub fn handler_counts(slot: u8) -> (i32, i32) {
    let i = slot as usize;
    if i >= NH {
        return (0, 0);
    }
    critical(|| unsafe { (HANDLED[i] as i32, MISSED[i] as i32) })
}

/// `pin.pulseCount()`: every event the pin's handler slot saw (counted in the interrupt).
pub fn pulse_count(pin: Pin) -> i32 {
    let slot = slot_of_pin(pin) as usize;
    if slot >= NH {
        return 0;
    }
    critical(|| unsafe { core::ptr::read_volatile(&raw const PULSES[slot]) as i32 })
}
pub fn pulse_reset(pin: Pin) {
    let slot = slot_of_pin(pin) as usize;
    if slot < NH {
        critical(|| unsafe { core::ptr::write_volatile(&raw mut PULSES[slot], 0) });
    }
}

/// `mcu.critical(f)`: runs `f` with interrupts masked (an atomic section).
pub fn critical_run(f: fn()) {
    critical(f);
}

/// `mcu.interrupts(false)` / `mcu.interrupts(true)`: masks / unmasks every
/// interrupt (no ticks, no console, no handlers meanwhile; `millis` stands still
/// where the tick is an interrupt).
pub fn interrupts_set(on: bool) {
    irq_set(on);
}

/// `mcu.every(ms, handler)`.
pub fn every(ms: i32, slot: u8) {
    let i = slot as usize;
    if i < NH {
        unsafe {
            PERIOD[i] = if ms < 1 { 1 } else { ms };
            NEXT[i] = millis().wrapping_add(PERIOD[i]);
        }
    }
}

/// Runs the handlers of the events that happened since the last call. Never
/// re-entered: a handler that waits does not run handlers inside itself.
#[inline(always)]
pub fn poll() {
    if crate::MULTICORE && core_id_hw() != 0 {
        return; // handlers run on the main core only
    }
    if crate::TASK_SLOTS > 0 && in_task() {
        yield_now(); // a task's loop turn: let the others run; handlers belong to the main program
        return;
    }
    if NH > 0 {
        console_poll();
        poll_events();
    }
}

#[inline(never)]
fn poll_events() {
    unsafe {
        if DISPATCHING {
            return;
        }
        let p = &raw mut PENDING;
        let mut bits = critical(|| {
            let b = core::ptr::read_volatile(p);
            core::ptr::write_volatile(p, 0);
            b
        });
        if NWATCHES > 0 {
            analog_poll();
            let b = critical(|| {
                let b = core::ptr::read_volatile(p);
                core::ptr::write_volatile(p, 0);
                b
            });
            bits |= b;
        }
        if NG > 0 {
            bits |= gestures_poll();
        }
        let now = millis();
        for i in 0..NH {
            if PERIOD[i] > 0 && now.wrapping_sub(NEXT[i]) >= 0 {
                NEXT[i] = NEXT[i].wrapping_add(PERIOD[i]);
                if now.wrapping_sub(NEXT[i]) >= 0 {
                    // fell behind (a long handler): no burst of catch-up calls
                    NEXT[i] = now.wrapping_add(PERIOD[i]);
                }
                bits |= 1 << i;
            }
        }
        if bits != 0 {
            for i in 0..NH {
                if bits & (1 << i) != 0 {
                    HANDLED[i] = HANDLED[i].wrapping_add(1);
                }
            }
            DISPATCHING = true;
            crate::dispatch(bits);
            DISPATCHING = false;
        }
    }
}

// ---- time -----------------------------------------------------------------

/// Microseconds since start (wraps after about 71 minutes).
pub fn micros() -> i32 {
    micros_u32() as i32
}

fn wait_us(us: u32) {
    let start = micros_u32();
    if crate::TASK_SLOTS > 0 {
        // in a task: sleep it (the others run); in the main program: run the handlers and the tasks
        if in_task() {
            task_sleep_until(start.wrapping_add(us));
            while micros_u32().wrapping_sub(start) < us {
                yield_now();
            }
            return;
        }
        loop {
            let gone = micros_u32().wrapping_sub(start);
            if gone >= us {
                return;
            }
            poll();
            console_poll();
            // the main program sleeps between its polls (1 ms at most, so handlers
            // and the console stay responsive): lower-priority tasks get the CPU
            let step = (us - gone).min(1000);
            task_sleep_until(micros_u32().wrapping_add(step));
        }
    }
    loop {
        let gone = micros_u32().wrapping_sub(start);
        if gone >= us {
            return;
        }
        poll();
        console_poll();
        if us - gone > 1500 {
            idle(); // sleeps until the next tick where the chip has one
        }
    }
}

/// Waits `ms` milliseconds; event handlers run meanwhile.
pub fn delay_ms(ms: i32) {
    let mut left = ms;
    while left > 0 {
        let chunk = if left > 1_000_000 { 1_000_000 } else { left };
        wait_us(chunk as u32 * 1000);
        left -= chunk;
    }
}

/// Waits `us` microseconds (busy wait, no handlers when shorter than 1.5 ms).
pub fn delay_us(us: i32) {
    if us > 0 {
        wait_us(us as u32);
    }
}

// ---- SPI: a device on a bus -------------------------------------------------------
// `mcu.spi({ sck, mosi, miso, freq, mode, bitOrder, cs })`: the chip's unit
// (SpiHw, per chip) plus this device's clock, mode, bit order and chip select.
// Several `mcu.spi` values may share one unit (one per device): the unit is
// reconfigured when a device with other settings transfers. The chip select
// is driven low around each transfer, unless `select()` holds it.

#[derive(Clone, Copy)]
pub struct Spi {
    hw: SpiHw,
    cs: Pin,
    freq: u32,
    mode: u8,
    lsb: bool,
    /// The clock the divider gives.
    actual: u32,
}

/// The settings the unit was last configured with: (freq, mode, lsb) per unit.
static mut SPI_LAST: [(u32, u8, bool); 4] = [(0, 0, false); 4];
/// Chip selects held low by `select()`.
static mut SPI_HELD: [Pin; 4] = [Pin::NONE; 4];

fn rev8(b: u8) -> u8 {
    b.reverse_bits()
}

impl Spi {
    pub const NONE: Spi = Spi { hw: SpiHw::NONE, cs: Pin::NONE, freq: 0, mode: 0, lsb: false, actual: 0 };

    pub fn new(unit: u8, af: u8, sck: (u8, u8), mosi: (u8, u8), miso: (u8, u8), freq: i32, mode: i32, line: u16) -> Spi {
        let hw = SpiHw::new(unit, af, sck, mosi, miso, line);
        let mut s = Spi { hw, cs: Pin::NONE, freq: freq.max(1) as u32, mode: (mode & 3) as u8, lsb: false, actual: 0 };
        s.apply(true);
        s
    }
    /// A chip select (active low), driven high now.
    pub fn with_cs(mut self, cs: Pin) -> Spi {
        cs.output();
        cs.high();
        self.cs = cs;
        self
    }
    pub fn with_lsb(mut self, lsb: bool) -> Spi {
        self.lsb = lsb;
        self.apply(true);
        self
    }
    /// Configures the unit for this device when another device used it last.
    fn apply(&mut self, force: bool) {
        let u = self.hw.unit() & 3;
        let hw_lsb = self.lsb && SpiHw::LSB_IN_HARDWARE;
        unsafe {
            if force || SPI_LAST[u] != (self.freq, self.mode, hw_lsb) {
                self.actual = self.hw.configure(self.freq, self.mode, hw_lsb);
                SPI_LAST[u] = (self.freq, self.mode, hw_lsb);
            }
        }
    }
    fn held(&self) -> bool {
        unsafe { (*(&raw const SPI_HELD)).iter().any(|p| p.port == self.cs.port && p.n == self.cs.n && p.port != NO_PORT) }
    }
    fn begin(&mut self) {
        self.apply(false);
        if self.cs.port != NO_PORT && !self.held() {
            self.cs.low();
        }
    }
    fn end(&self) {
        if self.cs.port != NO_PORT && !self.held() {
            self.cs.high();
        }
    }
    /// Clocks `buf` out and the answer back in (no chip select): the raw unit.
    pub fn xfer(mut self, buf: &mut [u8]) {
        self.apply(false);
        let sw_lsb = self.lsb && !SpiHw::LSB_IN_HARDWARE;
        if sw_lsb {
            for x in buf.iter_mut() {
                *x = rev8(*x);
            }
        }
        self.hw.xfer(buf);
        if sw_lsb {
            for x in buf.iter_mut() {
                *x = rev8(*x);
            }
        }
    }
    /// Sends the bytes and returns the bytes received at the same time.
    pub fn transfer(mut self, data: Bytes) -> Bytes {
        let mut out = data;
        self.begin();
        self.xfer(out.as_mut_slice());
        self.end();
        out
    }
    /// One byte out, the byte that came back.
    pub fn transfer_byte(mut self, x: i32) -> i32 {
        let mut b = [x as u8];
        self.begin();
        self.xfer(&mut b);
        self.end();
        b[0] as i32
    }
    /// `n` bytes clocked in while `fill` goes out.
    pub fn read_fill(mut self, n: i32, fill: i32, line: u16) -> Bytes {
        let mut out = Bytes::zeros(n, line);
        for x in out.as_mut_slice() {
            *x = fill as u8;
        }
        self.begin();
        self.xfer(out.as_mut_slice());
        self.end();
        out
    }
    /// `cmd` out, then `n` bytes in (while `fill` goes out), under one chip select.
    pub fn write_read(mut self, cmd: Bytes, n: i32, fill: i32, line: u16) -> Bytes {
        let mut c = cmd;
        let mut out = Bytes::zeros(n, line);
        for x in out.as_mut_slice() {
            *x = fill as u8;
        }
        self.begin();
        self.xfer(c.as_mut_slice());
        self.xfer(out.as_mut_slice());
        self.end();
        out
    }
    /// Holds the chip select low over the next transfers, until `deselect()`.
    pub fn select(&mut self, line: u16) {
        if self.cs.port == NO_PORT {
            fail(E_UNSET, line);
        }
        self.apply(false);
        self.cs.low();
        unsafe {
            let held = &mut *(&raw mut SPI_HELD);
            if !self.held() {
                if let Some(slot) = held.iter_mut().find(|p| p.port == NO_PORT) {
                    *slot = self.cs;
                }
            }
        }
    }
    pub fn deselect(&self, line: u16) {
        if self.cs.port == NO_PORT {
            fail(E_UNSET, line);
        }
        unsafe {
            for p in (*(&raw mut SPI_HELD)).iter_mut() {
                if p.port == self.cs.port && p.n == self.cs.n {
                    *p = Pin::NONE;
                }
            }
        }
        self.cs.high();
    }
    /// The clock the unit's divider gives for this device's `freq`.
    pub fn freq(&self) -> i32 {
        self.actual as i32
    }
    pub fn mode(&self) -> i32 {
        self.mode as i32
    }
}

// ---- reset, watchdog, sleep --------------------------------------------------------

/// `mcu.resetReason()`: "power-on", "reset-pin", "software", "watchdog", "brown-out", "deep-sleep", "usb" or "unknown".
pub fn reset_reason() -> Str {
    Str::of_lossy(reset_reason_bytes())
}

/// `mcu.watchdog(timeout)`: a hardware watchdog that resets the chip unless fed in time.
#[derive(Clone, Copy)]
pub struct Watchdog {
    ms: u32,
}
impl Watchdog {
    pub const NONE: Watchdog = Watchdog { ms: 0 };
    pub fn new(ms: i32, line: u16) -> Watchdog {
        if ms < 1 {
            fail(E_UNSET, line);
        }
        Watchdog { ms: wdt_start(ms as u32) }
    }
    pub fn feed(self) {
        wdt_feed();
    }
    /// The timeout the hardware gives (ms).
    pub fn timeout(self) -> i32 {
        self.ms as i32
    }
}

/// `mcu.deepSleep(duration, { wake })`.
pub fn sleep_deep(ms: i32, wake: Pin) {
    deep_sleep(ms.max(1) as u32, wake);
}

// ---- console transmit ring (filled by putc, emptied by the TX interrupt) ----
// Sizes from board.rs (--tx-queue / --rx-queue, powers of two). Indices are
// 8-bit on the AVR (read without a lock there, so at most 256), 16-bit elsewhere.

#[cfg(target_arch = "avr")]
type Ix = u8;
#[cfg(not(target_arch = "avr"))]
type Ix = u16;
const TXN: usize = board::TXN;
static mut TXBUF: [u8; TXN] = [0; TXN];
/// Written by the main program only.
static mut TXHEAD: Ix = 0;
/// Written by the interrupt only.
static mut TXTAIL: Ix = 0;
/// After a runtime error: no interrupts, write directly.
static mut TXSYNC: bool = false;

fn txidx(i: Ix) -> usize {
    i as usize & (TXN - 1)
}

/// Queues a byte (waits while the ring is full). False: write it directly.
#[allow(dead_code)]
fn tx_push(b: u8) -> bool {
    unsafe {
        if core::ptr::read_volatile(&raw const TXSYNC) {
            return false;
        }
        loop {
            if tx_try_push(b) {
                return true;
            }
            if in_isr() {
                return true; // an immediate handler cannot wait for the TX interrupt: drop
            }
            core::hint::spin_loop();
        }
    }
}

/// Queues a byte if there is room; false when the ring is full.
#[allow(dead_code)]
fn tx_try_push(b: u8) -> bool {
    let push = || unsafe {
        let head = core::ptr::read_volatile(&raw const TXHEAD);
        if txidx(head.wrapping_add(1)) == txidx(core::ptr::read_volatile(&raw const TXTAIL)) {
            return false;
        }
        TXBUF[txidx(head)] = b;
        core::ptr::write_volatile(&raw mut TXHEAD, txidx(head.wrapping_add(1)) as Ix);
        true
    };
    // two cores printing: the head is claimed under the lock
    if crate::MULTICORE { critical(push) } else { push() }
}

/// Next byte to send (interrupt side).
#[allow(dead_code)]
fn tx_pop() -> Option<u8> {
    unsafe {
        let tail = core::ptr::read_volatile(&raw const TXTAIL);
        if tail == core::ptr::read_volatile(&raw const TXHEAD) {
            return None;
        }
        let b = TXBUF[txidx(tail)];
        core::ptr::write_volatile(&raw mut TXTAIL, txidx(tail.wrapping_add(1)) as Ix);
        Some(b)
    }
}

#[allow(dead_code)]
fn tx_empty() -> bool {
    unsafe { core::ptr::read_volatile(&raw const TXTAIL) == core::ptr::read_volatile(&raw const TXHEAD) }
}

/// From now on putc writes directly (runtime error: interrupts are off).
#[allow(dead_code)]
fn tx_sync() {
    unsafe { core::ptr::write_volatile(&raw mut TXSYNC, true) };
}

// ---- console receive ring (filled by the RX interrupt) -----------------------

const RXN: usize = board::RXN;
static mut RXBUF: [u8; RXN] = [0; RXN];
/// Written by the interrupt only.
static mut RXHEAD: Ix = 0;
/// Written by the main program only.
static mut RXTAIL: Ix = 0;
/// Handler slot of `mcu.serial.onReceive` (0xFF: none).
static mut RX_SLOT: u8 = 0xFF;

#[allow(dead_code)]
fn rx_slot() -> u8 {
    unsafe { core::ptr::read_volatile(&raw const RX_SLOT) }
}

/// `mcu.serial.onReceive(handler)`: the handler runs after bytes arrive.
pub fn on_receive(slot: u8) {
    unsafe { core::ptr::write_volatile(&raw mut RX_SLOT, slot) };
}

/// Interrupt side: a received byte (dropped when the ring is full).
#[allow(dead_code)]
fn rx_push(b: u8) {
    unsafe {
        let head = core::ptr::read_volatile(&raw const RXHEAD);
        let next = ((head as usize + 1) & (RXN - 1)) as Ix;
        if next != core::ptr::read_volatile(&raw const RXTAIL) {
            RXBUF[head as usize & (RXN - 1)] = b;
            core::ptr::write_volatile(&raw mut RXHEAD, next);
        }
        let slot = core::ptr::read_volatile(&raw const RX_SLOT);
        if slot != 0xFF {
            event(slot);
        }
    }
}

/// Next received byte, or -1.
#[allow(dead_code)]
fn rx_pop() -> i32 {
    unsafe {
        let tail = core::ptr::read_volatile(&raw const RXTAIL);
        if tail == core::ptr::read_volatile(&raw const RXHEAD) {
            return -1;
        }
        let b = RXBUF[tail as usize & (RXN - 1)];
        core::ptr::write_volatile(&raw mut RXTAIL, ((tail as usize + 1) & (RXN - 1)) as Ix);
        b as i32
    }
}

#[allow(dead_code)]
fn rx_ready() -> bool {
    unsafe { core::ptr::read_volatile(&raw const RXTAIL) != core::ptr::read_volatile(&raw const RXHEAD) }
}

/// `mcu.serial.readBytes()`: what has been received so far (up to a `bytes` value).
pub fn rx_bytes() -> Bytes {
    let mut b = Bytes::EMPTY;
    while (b.n as usize) < BN {
        let c = rx_pop();
        if c < 0 {
            break;
        }
        b.d[b.n as usize] = c as u8;
        b.n += 1;
    }
    b
}
