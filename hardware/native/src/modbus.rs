//! `hardware/modbus` — Modbus TCP client and server, and Modbus RTU client
//! and server over a `hardware/serial` port. Port of the old `fogu:modbus`.
//!
//! Addresses are 0-based (the PDU address). A Modbus exception or a timeout
//! is an `error` value. Servers answer requests on their own threads from a
//! register map kept in the library; the program reads and writes that map
//! (`setHolding`, `getCoils`…) and polls `changes()` for the clients' writes.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, json};

use crate::serial::{Port, port_of};
use crate::{J, Obj, R, display, duration_arg, get, int_of, max_args, opt_arg, opts_map, put, str_arg, truthy, type_name};

fn lock<T: ?Sized>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn module(name: &str, a: &[J]) -> R {
    match name {
        // modbus.connect("host:port", { unit = 1, timeout = 3s }) → TCP client
        "connect" => {
            max_args(a, 2, "modbus.connect")?;
            let mut addr = str_arg(a, 0, "modbus.connect")?;
            if !addr.contains(':') {
                addr.push_str(":502");
            }
            let (unit, timeout) = client_opts(opt_arg(a, 1), "modbus.connect")?;
            use std::net::ToSocketAddrs;
            let sa = addr
                .to_socket_addrs()
                .map_err(|e| io_err!("modbus.connect: {}: {}", addr, e))?
                .next()
                .ok_or_else(|| io_err!("modbus.connect: {}: no address", addr))?;
            let s = TcpStream::connect_timeout(&sa, timeout).map_err(|e| io_err!("modbus.connect: {}: {}", addr, e))?;
            let _ = s.set_nodelay(true);
            let c = Client { link: Arc::new(Mutex::new(Link::Tcp(s, 0))), timeout };
            Ok(put(Obj::Client(c), vec![("unit", J::from(unit)), ("address", J::from(addr))]))
        }
        // modbus.rtu(serialPort, { unit = 1, timeout = 1s }) → RTU client
        "rtu" => {
            max_args(a, 2, "modbus.rtu")?;
            let port = a.first().and_then(port_of).ok_or("modbus.rtu: expects an open hardware/serial port")?;
            let (unit, timeout) = client_opts(opt_arg(a, 1), "modbus.rtu")?;
            let c = Client { link: Arc::new(Mutex::new(Link::Rtu(port))), timeout };
            Ok(put(Obj::Client(c), vec![("unit", J::from(unit)), ("address", J::from("rtu"))]))
        }
        // modbus.server("host:port", { coils, discrete, holding, inputs, unit }) → a TCP slave
        "server" => {
            max_args(a, 2, "modbus.server")?;
            let addr = str_arg(a, 0, "modbus.server")?;
            let (tables, unit) = new_tables(opt_arg(a, 1), "modbus.server")?;
            let listener = TcpListener::bind(&addr).map_err(|e| io_err!("modbus.server: {}: {}", addr, e))?;
            let local = listener.local_addr().map(|a| a.to_string()).unwrap_or(addr);
            listener.set_nonblocking(true).map_err(|e| io_err!("modbus.server: {}", e))?;
            let stop = Arc::new(AtomicBool::new(false));
            let (t, s) = (Arc::clone(&tables), Arc::clone(&stop));
            std::thread::spawn(move || serve(listener, t, s, unit));
            Ok(server_value(Server { tables, stop }, local))
        }
        // modbus.rtuServer(serialPort, { unit = 1, coils, discrete, holding, inputs }) → an RTU slave
        "rtuServer" => {
            max_args(a, 2, "modbus.rtuServer")?;
            let port = a.first().and_then(port_of).ok_or("modbus.rtuServer: expects an open hardware/serial port")?;
            let (tables, unit) = new_tables(opt_arg(a, 1), "modbus.rtuServer")?;
            let stop = Arc::new(AtomicBool::new(false));
            let (t, s) = (Arc::clone(&tables), Arc::clone(&stop));
            std::thread::spawn(move || serve_rtu(port, t, s, unit.unwrap_or(1)));
            Ok(server_value(Server { tables, stop }, "rtu".into()))
        }
        // register conversions: 32-bit values span two registers (big-endian words; { swap: true } for little-endian word order)
        "toFloat" => {
            let w = words(a, "modbus.toFloat")?;
            Ok(crate::fnum(f32::from_bits(w) as f64))
        }
        "toInt32" => Ok(J::from(words(a, "modbus.toInt32")? as i32 as i64)),
        "toUint32" => Ok(J::from(words(a, "modbus.toUint32")? as i64)),
        "toInt16" => match a.first().and_then(int_of) {
            Some(n) => Ok(J::from(n as u16 as i16 as i64)),
            _ => Err("modbus.toInt16: expects an int register".into()),
        },
        "fromFloat" => {
            let f = match a.first().and_then(crate::num_of) {
                Some(f) => f as f32,
                None => return Err("modbus.fromFloat: expects a number".into()),
            };
            Ok(split(f.to_bits(), swap_opt(a.get(1))))
        }
        "fromInt32" => match a.first().and_then(int_of) {
            Some(n) => Ok(split(n as u32, swap_opt(a.get(1)))),
            _ => Err("modbus.fromInt32: expects an int".into()),
        },
        _ => Err(format!("hardware: unknown operation 'modbus.{}'", name)),
    }
}

fn server_value(s: Server, addr: String) -> J {
    let port = addr.rsplit(':').next().and_then(|p| p.parse::<i64>().ok()).unwrap_or(0);
    put(Obj::Server(s), vec![("address", J::from(addr)), ("port", J::from(port))])
}

fn client_opts(v: Option<&J>, what: &str) -> Result<(u8, Duration), String> {
    let (mut unit, mut timeout) = (1u8, Duration::from_secs(3));
    if let Some(v) = v {
        let Some(m) = opts_map(Some(v)) else { return Err(format!("{}: options must be a map", what)) };
        for (k, v) in m.iter() {
            match (k.as_str(), int_of(v)) {
                ("unit", Some(n)) if (0..=255).contains(&n) => unit = n as u8,
                ("timeout", _) => timeout = duration_arg(v, what)?,
                (k, _) => return Err(format!("{}: invalid option '{}' (unit: 0..255, timeout)", what, k)),
            }
        }
    }
    Ok((unit, timeout))
}

fn swap_opt(v: Option<&J>) -> bool {
    opts_map(v).is_some_and(|m| m.get("swap").is_some_and(truthy))
}

fn words(a: &[J], what: &str) -> Result<u32, String> {
    let regs = match a.first() {
        Some(J::Array(l)) => l.clone(),
        _ => return Err(format!("{}: expects a list of two registers", what)),
    };
    let r = |i: usize| match regs.get(i).and_then(int_of) {
        Some(n) if (0..=65535).contains(&n) => Ok(n as u32),
        _ => Err(format!("{}: expects a list of two registers (ints 0..65535)", what)),
    };
    let (hi, lo) = if swap_opt(a.get(1)) { (r(1)?, r(0)?) } else { (r(0)?, r(1)?) };
    Ok(hi << 16 | lo)
}

fn split(w: u32, swap: bool) -> J {
    let (hi, lo) = (J::from(w >> 16), J::from(w & 0xffff));
    J::Array(if swap { vec![lo, hi] } else { vec![hi, lo] })
}

// ================= PROTOCOL =================

fn exception_name(code: u8) -> &'static str {
    match code {
        1 => "illegal function",
        2 => "illegal data address",
        3 => "illegal data value",
        4 => "server device failure",
        5 => "acknowledge",
        6 => "server device busy",
        8 => "memory parity error",
        10 => "gateway path unavailable",
        11 => "gateway target device failed to respond",
        _ => "unknown exception",
    }
}

pub fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xA001 } else { crc >> 1 };
        }
    }
    crc
}

fn pack_bits(bits: &[bool]) -> Vec<u8> {
    let mut out = vec![0u8; bits.len().div_ceil(8)];
    for (i, &b) in bits.iter().enumerate() {
        if b {
            out[i / 8] |= 1 << (i % 8);
        }
    }
    out
}

fn unpack_bits(bytes: &[u8], count: usize) -> Vec<bool> {
    (0..count).map(|i| bytes.get(i / 8).is_some_and(|b| b & (1 << (i % 8)) != 0)).collect()
}

enum Link {
    /// stream and the last transaction id
    Tcp(TcpStream, u16),
    Rtu(Port),
}

fn read_exact_timeout(r: &mut dyn Read, buf: &mut [u8]) -> Result<(), String> {
    r.read_exact(buf).map_err(|e| match e.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => io_err!("modbus: timed out waiting for the response"),
        std::io::ErrorKind::UnexpectedEof => io_err!("modbus: the connection was closed"),
        _ => io_err!("modbus: {}", e),
    })
}

impl Link {
    /// Sends a request PDU and returns the response PDU.
    fn transact(&mut self, unit: u8, pdu: &[u8], timeout: Duration) -> Result<Vec<u8>, String> {
        let resp = match self {
            Link::Tcp(s, tid) => {
                *tid = tid.wrapping_add(1);
                let mut adu = Vec::with_capacity(7 + pdu.len());
                adu.extend_from_slice(&tid.to_be_bytes());
                adu.extend_from_slice(&[0, 0]);
                adu.extend_from_slice(&((pdu.len() + 1) as u16).to_be_bytes());
                adu.push(unit);
                adu.extend_from_slice(pdu);
                s.set_read_timeout(Some(timeout)).ok();
                s.write_all(&adu).map_err(|e| io_err!("modbus: send failed: {}", e))?;
                loop {
                    let mut head = [0u8; 7];
                    read_exact_timeout(s, &mut head)?;
                    let len = u16::from_be_bytes([head[4], head[5]]) as usize;
                    if !(2..=260).contains(&len) {
                        return Err(io_err!("modbus: invalid response length {}", len));
                    }
                    let mut body = vec![0u8; len - 1];
                    read_exact_timeout(s, &mut body)?;
                    // a stale answer to an earlier (timed out) request
                    if u16::from_be_bytes([head[0], head[1]]) == *tid {
                        break body;
                    }
                }
            }
            Link::Rtu(port) => {
                let mut p = lock(port);
                let mut adu = vec![unit];
                adu.extend_from_slice(pdu);
                let crc = crc16(&adu);
                adu.extend_from_slice(&crc.to_le_bytes());
                let _ = p.clear(serialport::ClearBuffer::Input);
                p.set_timeout(timeout).ok();
                p.write_all(&adu).and_then(|_| crate::serial::drain(&mut **p, timeout)).map_err(|e| io_err!("modbus: send failed: {}", e))?;
                let mut head = [0u8; 3];
                read_exact_timeout(&mut *p, &mut head)?;
                let fc = head[1];
                let rest = if fc & 0x80 != 0 {
                    2
                } else {
                    match fc {
                        1..=4 => head[2] as usize + 2,
                        5 | 6 | 15 | 16 => 5,
                        _ => return Err(io_err!("modbus: unexpected function code {} in the response", fc)),
                    }
                };
                let mut tail = vec![0u8; rest];
                read_exact_timeout(&mut *p, &mut tail)?;
                let mut frame = head.to_vec();
                frame.extend_from_slice(&tail);
                let n = frame.len();
                if crc16(&frame[..n - 2]) != u16::from_le_bytes([frame[n - 2], frame[n - 1]]) {
                    return Err(io_err!("modbus: CRC error in the response"));
                }
                frame[1..n - 2].to_vec()
            }
        };
        if resp.is_empty() {
            return Err(io_err!("modbus: empty response"));
        }
        if resp[0] & 0x80 != 0 {
            let code = resp.get(1).copied().unwrap_or(0);
            return Err(io_err!("modbus: exception {} ({})", code, exception_name(code)));
        }
        if resp[0] != pdu[0] {
            return Err(io_err!("modbus: response for function {} to a request for {}", resp[0], pdu[0]));
        }
        Ok(resp)
    }
}

// ================= CLIENT =================

pub struct Client {
    link: Arc<Mutex<Link>>,
    timeout: Duration,
}

fn u16_arg(a: &[J], i: usize, what: &str, max: i64) -> Result<u16, String> {
    match a.get(i) {
        Some(v) => match int_of(v) {
            Some(n) if (0..=max).contains(&n) => Ok(n as u16),
            _ => Err(format!("{}: argument {} must be an int in 0..{}, got {}", what, i + 1, max, display(v))),
        },
        None => Err(format!("{}: missing argument {}", what, i + 1)),
    }
}

fn reg_list(v: Option<&J>, what: &str) -> Result<Vec<u16>, String> {
    match v {
        Some(J::Array(l)) => l
            .iter()
            .map(|x| match int_of(x) {
                Some(n) if (-32768..=65535).contains(&n) => Ok(n as u16),
                _ => Err(format!("{}: registers must be ints in -32768..65535, got {}", what, display(x))),
            })
            .collect(),
        _ => Err(format!("{}: expects a list of registers", what)),
    }
}

fn bool_list(v: Option<&J>, what: &str) -> Result<Vec<bool>, String> {
    match v {
        Some(J::Array(l)) => Ok(l.iter().map(truthy).collect()),
        _ => Err(format!("{}: expects a list of bools", what)),
    }
}

enum Decode {
    Bits(usize),
    Regs,
    Nil,
}

/// `client.<method>`: args are `[unit, …the method's arguments]` (the unit is
/// the wrapper's `unit` field, which programs may change).
pub fn client_method(this: &J, method: &str, args: &[J]) -> R {
    const METHODS: &[&str] = &["readCoils", "readDiscrete", "readHolding", "readInputs", "writeCoil", "writeCoils", "writeRegister", "writeRegisters"];
    if !METHODS.contains(&method) {
        return Err(format!("method '{}' does not exist on ModbusClient ({} close)", method, METHODS.join(" ")));
    }
    let obj = get(this).ok_or_else(|| io_err!("modbus: the client is closed"))?;
    let Obj::Client(c) = &*obj else {
        return Err(format!("{}: expects a ModbusClient", method));
    };
    let unit = match args.first().and_then(int_of) {
        Some(n) if (0..=255).contains(&n) => n as u8,
        _ => return Err("ModbusClient: only 'unit' (0..255) can be set".into()),
    };
    let a = &args[1..];
    let addr = u16_arg(a, 0, method, 65535)?;
    let (pdu, decode) = match method {
        "readCoils" | "readDiscrete" | "readHolding" | "readInputs" => {
            max_args(a, 2, method)?;
            let bits = matches!(method, "readCoils" | "readDiscrete");
            let count = u16_arg(a, 1, method, if bits { 2000 } else { 125 })?;
            let fc = match method {
                "readCoils" => 1,
                "readDiscrete" => 2,
                "readHolding" => 3,
                _ => 4,
            };
            let mut p = vec![fc];
            p.extend_from_slice(&addr.to_be_bytes());
            p.extend_from_slice(&count.to_be_bytes());
            (p, if bits { Decode::Bits(count as usize) } else { Decode::Regs })
        }
        "writeCoil" => {
            max_args(a, 2, method)?;
            let on = a.get(1).is_some_and(truthy);
            let mut p = vec![5];
            p.extend_from_slice(&addr.to_be_bytes());
            p.extend_from_slice(if on { &[0xFF, 0x00] } else { &[0x00, 0x00] });
            (p, Decode::Nil)
        }
        "writeRegister" => {
            max_args(a, 2, method)?;
            let v = reg_list(Some(&J::Array(vec![a.get(1).cloned().unwrap_or(J::Null)])), method)?[0];
            let mut p = vec![6];
            p.extend_from_slice(&addr.to_be_bytes());
            p.extend_from_slice(&v.to_be_bytes());
            (p, Decode::Nil)
        }
        "writeCoils" => {
            max_args(a, 2, method)?;
            let bits = bool_list(a.get(1), method)?;
            if bits.is_empty() || bits.len() > 1968 {
                return Err(format!("{}: 1..1968 coils per request", method));
            }
            let packed = pack_bits(&bits);
            let mut p = vec![15];
            p.extend_from_slice(&addr.to_be_bytes());
            p.extend_from_slice(&(bits.len() as u16).to_be_bytes());
            p.push(packed.len() as u8);
            p.extend_from_slice(&packed);
            (p, Decode::Nil)
        }
        _ => {
            // writeRegisters
            max_args(a, 2, method)?;
            let regs = reg_list(a.get(1), method)?;
            if regs.is_empty() || regs.len() > 123 {
                return Err(format!("{}: 1..123 registers per request", method));
            }
            let mut p = vec![16];
            p.extend_from_slice(&addr.to_be_bytes());
            p.extend_from_slice(&(regs.len() as u16).to_be_bytes());
            p.push((regs.len() * 2) as u8);
            for r in &regs {
                p.extend_from_slice(&r.to_be_bytes());
            }
            (p, Decode::Nil)
        }
    };
    let resp = lock(&c.link).transact(unit, &pdu, c.timeout)?;
    Ok(match decode {
        Decode::Nil => J::Null,
        Decode::Bits(n) => J::Array(unpack_bits(resp.get(2..).unwrap_or(&[]), n).into_iter().map(J::Bool).collect()),
        Decode::Regs => J::Array(resp.get(2..).unwrap_or(&[]).as_chunks::<2>().0.iter().map(|c| J::from(u16::from_be_bytes([c[0], c[1]]))).collect()),
    })
}

// ================= SERVER =================

struct Tables {
    coils: Vec<bool>,
    discrete: Vec<bool>,
    holding: Vec<u16>,
    inputs: Vec<u16>,
    /// writes made by clients: (table, address, values)
    changes: Vec<(&'static str, usize, Written)>,
}

enum Written {
    Bits(Vec<bool>),
    Regs(Vec<u16>),
}

/// Answers one request PDU.
fn handle(t: &mut Tables, pdu: &[u8]) -> Vec<u8> {
    let fc = pdu.first().copied().unwrap_or(0);
    let ex = |code: u8| vec![fc | 0x80, code];
    let word = |i: usize| pdu.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize);
    let (Some(addr), Some(qty)) = (word(1), word(3)) else { return ex(3) };
    match fc {
        1 | 2 => {
            let table = if fc == 1 { &t.coils } else { &t.discrete };
            if qty == 0 || qty > 2000 {
                return ex(3);
            }
            let Some(bits) = table.get(addr..addr + qty) else { return ex(2) };
            let packed = pack_bits(bits);
            let mut out = vec![fc, packed.len() as u8];
            out.extend_from_slice(&packed);
            out
        }
        3 | 4 => {
            let table = if fc == 3 { &t.holding } else { &t.inputs };
            if qty == 0 || qty > 125 {
                return ex(3);
            }
            let Some(regs) = table.get(addr..addr + qty) else { return ex(2) };
            let mut out = vec![fc, (qty * 2) as u8];
            for r in regs {
                out.extend_from_slice(&r.to_be_bytes());
            }
            out
        }
        5 => {
            let on = match qty {
                0xFF00 => true,
                0x0000 => false,
                _ => return ex(3),
            };
            let Some(c) = t.coils.get_mut(addr) else { return ex(2) };
            *c = on;
            t.changes.push(("coils", addr, Written::Bits(vec![on])));
            pdu[..5].to_vec()
        }
        6 => {
            let Some(r) = t.holding.get_mut(addr) else { return ex(2) };
            *r = qty as u16;
            t.changes.push(("holding", addr, Written::Regs(vec![qty as u16])));
            pdu[..5].to_vec()
        }
        15 => {
            let data = pdu.get(6..).unwrap_or(&[]);
            if qty == 0 || data.len() < qty.div_ceil(8) {
                return ex(3);
            }
            if addr + qty > t.coils.len() {
                return ex(2);
            }
            let bits = unpack_bits(data, qty);
            t.coils[addr..addr + qty].copy_from_slice(&bits);
            t.changes.push(("coils", addr, Written::Bits(bits)));
            pdu[..5].to_vec()
        }
        16 => {
            let data = pdu.get(6..).unwrap_or(&[]);
            if qty == 0 || data.len() < qty * 2 {
                return ex(3);
            }
            if addr + qty > t.holding.len() {
                return ex(2);
            }
            let regs: Vec<u16> = data.as_chunks::<2>().0.iter().take(qty).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            t.holding[addr..addr + qty].copy_from_slice(&regs);
            t.changes.push(("holding", addr, Written::Regs(regs)));
            pdu[..5].to_vec()
        }
        _ => ex(1),
    }
}

fn new_tables(v: Option<&J>, what: &str) -> Result<(Arc<Mutex<Tables>>, Option<u8>), String> {
    let empty = Map::new();
    let o = match v {
        None => &empty,
        Some(v) => opts_map(Some(v)).ok_or_else(|| format!("{}: options must be a map, got '{}'", what, type_name(v)))?,
    };
    let size = |k: &str| -> Result<usize, String> {
        match o.get(k) {
            None => Ok(10000),
            Some(v) => match int_of(v) {
                Some(n) if (1..=65536).contains(&n) => Ok(n as usize),
                _ => Err(format!("{}: '{}' must be an int in 1..65536", what, k)),
            },
        }
    };
    let unit = match o.get("unit") {
        None | Some(J::Null) => None,
        Some(v) => match int_of(v) {
            Some(n) if (0..=255).contains(&n) => Some(n as u8),
            _ => return Err(format!("{}: 'unit' must be an int in 0..255", what)),
        },
    };
    let tables = Tables {
        coils: vec![false; size("coils")?],
        discrete: vec![false; size("discrete")?],
        holding: vec![0; size("holding")?],
        inputs: vec![0; size("inputs")?],
        changes: Vec::new(),
    };
    Ok((Arc::new(Mutex::new(tables)), unit))
}

/// RTU slave loop: reads request frames from the port and answers those for `unit`.
fn serve_rtu(port: Port, tables: Arc<Mutex<Tables>>, stop: Arc<AtomicBool>, unit: u8) {
    let read = |n: usize, buf: &mut Vec<u8>| -> std::io::Result<bool> {
        let mut chunk = vec![0u8; n];
        let mut got = 0;
        while got < n {
            if stop.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let mut p = lock(&port);
            let _ = p.set_timeout(Duration::from_millis(100));
            match p.read(&mut chunk[got..]) {
                Ok(0) => {}
                Ok(k) => got += k,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock) => {
                    // a partial frame followed by silence is dropped
                    if got > 0 && buf.is_empty() {
                        return Ok(false);
                    }
                }
                Err(e) => return Err(e),
            }
        }
        buf.extend_from_slice(&chunk);
        Ok(true)
    };
    while !stop.load(Ordering::Relaxed) {
        let mut frame = Vec::new();
        match read(2, &mut frame) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => return,
        }
        let more = match frame[1] {
            1..=6 => 6,
            15 | 16 => {
                if !matches!(read(5, &mut frame), Ok(true)) {
                    continue;
                }
                frame[6] as usize + 2
            }
            _ => 6,
        };
        if !matches!(read(more, &mut frame), Ok(true)) {
            continue;
        }
        let n = frame.len();
        if crc16(&frame[..n - 2]) != u16::from_le_bytes([frame[n - 2], frame[n - 1]]) || frame[0] != unit {
            continue;
        }
        let resp = handle(&mut lock(&tables), &frame[1..n - 2]);
        let mut out = vec![unit];
        out.extend_from_slice(&resp);
        let crc = crc16(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        let mut p = lock(&port);
        let limit = p.timeout();
        if p.write_all(&out).and_then(|_| crate::serial::drain(&mut **p, limit)).is_err() {
            return;
        }
    }
}

fn serve(listener: TcpListener, tables: Arc<Mutex<Tables>>, stop: Arc<AtomicBool>, unit: Option<u8>) {
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((mut s, _)) => {
                let (t, st) = (Arc::clone(&tables), Arc::clone(&stop));
                std::thread::spawn(move || {
                    let _ = s.set_nonblocking(false);
                    let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
                    let _ = s.set_nodelay(true);
                    let mut head = [0u8; 7];
                    while !st.load(Ordering::Relaxed) {
                        match s.read_exact(&mut head) {
                            Ok(()) => {}
                            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
                            Err(_) => return,
                        }
                        let len = u16::from_be_bytes([head[4], head[5]]) as usize;
                        if !(2..=260).contains(&len) {
                            return;
                        }
                        let mut pdu = vec![0u8; len - 1];
                        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                        if s.read_exact(&mut pdu).is_err() {
                            return;
                        }
                        let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
                        // a server with a unit id ignores requests for other units
                        if unit.is_some_and(|u| u != head[6]) {
                            continue;
                        }
                        let resp = handle(&mut lock(&t), &pdu);
                        let mut adu = head[..4].to_vec();
                        adu.extend_from_slice(&((resp.len() + 1) as u16).to_be_bytes());
                        adu.push(head[6]);
                        adu.extend_from_slice(&resp);
                        if s.write_all(&adu).is_err() {
                            return;
                        }
                    }
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

pub struct Server {
    tables: Arc<Mutex<Tables>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub fn server_method(this: &J, method: &str, a: &[J]) -> R {
    let obj = get(this).ok_or_else(|| io_err!("modbus: the server is closed"))?;
    let Obj::Server(s) = &*obj else {
        return Err(format!("{}: expects a ModbusServer", method));
    };
    let mut t = lock(&s.tables);
    let range = |len: usize, addr: usize, n: usize| -> Result<(), String> {
        if addr + n > len {
            return Err(format!("{}: {}..{} is outside the table (size {})", method, addr, addr + n, len));
        }
        Ok(())
    };
    match method {
        // setHolding(addr, [values]) · setInputs · setCoils(addr, [bools]) · setDiscrete
        "setHolding" | "setInputs" => {
            max_args(a, 2, method)?;
            let addr = u16_arg(a, 0, method, 65535)? as usize;
            let regs = reg_list(a.get(1), method)?;
            let table = if method == "setHolding" { &mut t.holding } else { &mut t.inputs };
            range(table.len(), addr, regs.len())?;
            table[addr..addr + regs.len()].copy_from_slice(&regs);
            Ok(J::Null)
        }
        "setCoils" | "setDiscrete" => {
            max_args(a, 2, method)?;
            let addr = u16_arg(a, 0, method, 65535)? as usize;
            let bits = bool_list(a.get(1), method)?;
            let table = if method == "setCoils" { &mut t.coils } else { &mut t.discrete };
            range(table.len(), addr, bits.len())?;
            table[addr..addr + bits.len()].copy_from_slice(&bits);
            Ok(J::Null)
        }
        // getHolding(addr, count) · getInputs · getCoils · getDiscrete
        "getHolding" | "getInputs" | "getCoils" | "getDiscrete" => {
            max_args(a, 2, method)?;
            let addr = u16_arg(a, 0, method, 65535)? as usize;
            let n = u16_arg(a, 1, method, 65535)? as usize;
            Ok(match method {
                "getHolding" | "getInputs" => {
                    let table = if method == "getHolding" { &t.holding } else { &t.inputs };
                    range(table.len(), addr, n)?;
                    J::Array(table[addr..addr + n].iter().map(|r| J::from(*r)).collect())
                }
                _ => {
                    let table = if method == "getCoils" { &t.coils } else { &t.discrete };
                    range(table.len(), addr, n)?;
                    J::Array(table[addr..addr + n].iter().map(|b| J::Bool(*b)).collect())
                }
            })
        }
        // changes() → the writes clients made since the last call
        "changes" => {
            let ch = std::mem::take(&mut t.changes);
            Ok(J::Array(
                ch.into_iter()
                    .map(|(table, addr, vals)| {
                        let values = match vals {
                            Written::Bits(b) => J::Array(b.into_iter().map(J::Bool).collect()),
                            Written::Regs(r) => J::Array(r.into_iter().map(J::from).collect()),
                        };
                        json!({ "table": table, "address": addr, "values": values })
                    })
                    .collect(),
            ))
        }
        other => Err(format!(
            "method '{}' does not exist on ModbusServer (setHolding setInputs setCoils setDiscrete getHolding getInputs getCoils getDiscrete changes close)",
            other
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{LOCK, call};

    #[test]
    fn crc_matches_the_spec_example() {
        // 01 03 00 00 00 0A → CRC C5 CD (low byte first)
        assert_eq!(crc16(&[0x01, 0x03, 0x00, 0x00, 0x00, 0x0A]).to_le_bytes(), [0xC5, 0xCD]);
    }

    #[test]
    fn bits_round_trip() {
        let b = vec![true, false, true, true, false, false, false, false, true];
        assert_eq!(unpack_bits(&pack_bits(&b), b.len()), b);
    }

    #[test]
    fn conversions() {
        assert_eq!(call(r#"{"op":"modbus.fromFloat","args":[21.5]}"#), json!({ "ok": [16812, 0] }));
        assert_eq!(call(r#"{"op":"modbus.toFloat","args":[[0, 16256], {"swap": true}]}"#), json!({ "ok": 1.0 }));
        assert_eq!(call(r#"{"op":"modbus.toInt32","args":[[65535, 65535]]}"#), json!({ "ok": -1 }));
        assert_eq!(call(r#"{"op":"modbus.fromInt32","args":[-1]}"#), json!({ "ok": [65535, 65535] }));
        assert!(call(r#"{"op":"modbus.toFloat","args":[[1]]}"#).get("fatal").is_some());
    }

    #[test]
    fn tcp_client_and_server() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let before = crate::fhw_count();
        let srv = call(r#"{"op":"modbus.server","args":["127.0.0.1:0",{"holding":100}]}"#);
        let (sh, port) = (srv["ok"]["$h"].as_u64().unwrap(), srv["ok"]["port"].as_i64().unwrap());
        call(&format!(r#"{{"op":"server.setHolding","args":[{{"$h":{}}},0,[100,200,300]]}}"#, sh));
        let c = call(&format!(r#"{{"op":"modbus.connect","args":["127.0.0.1:{}",{{"timeout":{{"$d":2000000000}}}}]}}"#, port));
        let ch = c["ok"]["$h"].as_u64().unwrap();
        assert_eq!(c["ok"]["unit"], json!(1));
        let r = call(&format!(r#"{{"op":"client.readHolding","args":[{{"$h":{}}},1,0,3]}}"#, ch));
        assert_eq!(r, json!({ "ok": [100, 200, 300] }));
        let w = call(&format!(r#"{{"op":"client.writeRegister","args":[{{"$h":{}}},1,50,-2]}}"#, ch));
        assert_eq!(w, json!({ "ok": null }));
        let e = call(&format!(r#"{{"op":"client.readHolding","args":[{{"$h":{}}},1,99,5]}}"#, ch));
        assert_eq!(e, json!({ "err": "modbus: exception 2 (illegal data address)" }));
        let bad_unit = call(&format!(r#"{{"op":"client.readHolding","args":[{{"$h":{}}},300,0,1]}}"#, ch));
        assert!(bad_unit.get("fatal").is_some());
        let changes = call(&format!(r#"{{"op":"server.changes","args":[{{"$h":{}}}]}}"#, sh));
        assert_eq!(changes, json!({ "ok": [{ "table": "holding", "address": 50, "values": [65534] }] }));
        crate::fhw_release(ch);
        let closed = call(&format!(r#"{{"op":"client.readHolding","args":[{{"$h":{}}},1,0,3]}}"#, ch));
        assert_eq!(closed, json!({ "err": "modbus: the client is closed" }));
        crate::fhw_release(sh);
        assert_eq!(crate::fhw_count(), before);
    }
}
