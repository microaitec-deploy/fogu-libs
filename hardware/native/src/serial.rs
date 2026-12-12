//! `hardware/serial` — serial ports (RS-232/RS-485, USB-serial adapters,
//! Arduino, GPS, modems…). Port of the old `fogu:serial` module.
//!
//! Bytes come back as buffers (`{"$b": hex}`); `read` returns the bytes that
//! arrived before the timeout (possibly none), `readLine`/`readUntil` fail
//! with an error value on timeout.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use serialport::{DataBits, FlowControl, Parity, SerialPort, SerialPortType, StopBits};

use crate::{J, Obj, R, bytes_of, bytes_value, display, duration_arg, get, int_of, max_args, opt_arg, opts_map, put, str_arg, truthy, type_name};

pub type Port = Arc<Mutex<Box<dyn SerialPort>>>;

pub struct PortObj {
    pub port: Port,
    timeout: Duration,
    /// bytes read past a line/delimiter, returned by the next read
    pending: Arc<Mutex<Vec<u8>>>,
}

pub fn module(name: &str, a: &[J]) -> R {
    match name {
        // serial.list() → [{ name, type, vid, pid, serialNumber, manufacturer, product }]
        "list" => {
            max_args(a, 0, "serial.list")?;
            let ports = serialport::available_ports().map_err(|e| io_err!("serial.list: {}", e))?;
            Ok(J::Array(
                ports
                    .into_iter()
                    .map(|p| match p.port_type {
                        SerialPortType::UsbPort(u) => json!({
                            "name": p.port_name,
                            "type": "usb",
                            "vid": u.vid,
                            "pid": u.pid,
                            "serialNumber": u.serial_number,
                            "manufacturer": u.manufacturer,
                            "product": u.product,
                        }),
                        other => json!({
                            "name": p.port_name,
                            "type": match other {
                                SerialPortType::PciPort => "pci",
                                SerialPortType::BluetoothPort => "bluetooth",
                                _ => "unknown",
                            },
                        }),
                    })
                    .collect(),
            ))
        }
        // serial.open(path, { baud = 9600, dataBits = 8, parity = "none", stopBits = 1, flow = "none", timeout = 1s })
        "open" => {
            max_args(a, 2, "serial.open")?;
            let path = str_arg(a, 0, "serial.open")?;
            let cfg = Cfg::from(opt_arg(a, 1))?;
            let port = serialport::new(&path, cfg.baud)
                .data_bits(cfg.data_bits)
                .parity(cfg.parity)
                .stop_bits(cfg.stop_bits)
                .flow_control(cfg.flow)
                .timeout(cfg.timeout)
                .open()
                .map_err(|e| io_err!("serial.open: {}: {}", path, e))?;
            Ok(wrap(port, path, cfg.timeout))
        }
        // serial.pair() → [a, b]: two connected virtual ports (pseudo-terminals; Unix only) for tests
        "pair" => {
            max_args(a, 0, "serial.pair")?;
            #[cfg(unix)]
            {
                let (x, y) = serialport::TTYPort::pair().map_err(|e| io_err!("serial.pair: {}", e))?;
                let nx = x.name().unwrap_or_else(|| "pty".into());
                let ny = y.name().unwrap_or_else(|| "pty".into());
                let t = Duration::from_secs(1);
                Ok(J::Array(vec![wrap(Box::new(x), nx, t), wrap(Box::new(y), ny, t)]))
            }
            #[cfg(not(unix))]
            Err(io_err!("serial.pair: virtual port pairs exist only on Unix"))
        }
        _ => Err(format!("hardware: unknown operation 'serial.{}'", name)),
    }
}

fn wrap(port: Box<dyn SerialPort>, name: String, timeout: Duration) -> J {
    let obj = PortObj { port: Arc::new(Mutex::new(port)), timeout, pending: Arc::new(Mutex::new(Vec::new())) };
    put(Obj::Port(obj), vec![("name", J::from(name)), ("open", J::Bool(true))])
}

/// The port behind a `SerialPort` handle (used by Modbus RTU).
pub fn port_of(v: &J) -> Option<Port> {
    match &*get(v)? {
        Obj::Port(p) => Some(Arc::clone(&p.port)),
        _ => None,
    }
}

struct Cfg {
    baud: u32,
    data_bits: DataBits,
    parity: Parity,
    stop_bits: StopBits,
    flow: FlowControl,
    timeout: Duration,
}

impl Cfg {
    fn from(v: Option<&J>) -> Result<Cfg, String> {
        let mut c = Cfg {
            baud: 9600,
            data_bits: DataBits::Eight,
            parity: Parity::None,
            stop_bits: StopBits::One,
            flow: FlowControl::None,
            timeout: Duration::from_secs(1),
        };
        let Some(v) = v else { return Ok(c) };
        let Some(m) = opts_map(Some(v)) else {
            return Err(format!("serial.open: options must be a map, got '{}'", type_name(v)));
        };
        for (k, v) in m.iter() {
            let s = display(v).to_ascii_lowercase();
            match k.as_str() {
                "baud" => match int_of(v) {
                    Some(n) if n > 0 && n <= u32::MAX as i64 => c.baud = n as u32,
                    _ => return Err("serial.open: 'baud' must be a positive int".into()),
                },
                "dataBits" => {
                    c.data_bits = match s.as_str() {
                        "5" => DataBits::Five,
                        "6" => DataBits::Six,
                        "7" => DataBits::Seven,
                        "8" => DataBits::Eight,
                        _ => return Err("serial.open: 'dataBits' must be 5, 6, 7 or 8".into()),
                    }
                }
                "parity" => {
                    c.parity = match s.as_str() {
                        "none" | "n" => Parity::None,
                        "even" | "e" => Parity::Even,
                        "odd" | "o" => Parity::Odd,
                        _ => return Err("serial.open: 'parity' must be none, even or odd".into()),
                    }
                }
                "stopBits" => {
                    c.stop_bits = match s.as_str() {
                        "1" => StopBits::One,
                        "2" => StopBits::Two,
                        _ => return Err("serial.open: 'stopBits' must be 1 or 2".into()),
                    }
                }
                "flow" => {
                    c.flow = match s.as_str() {
                        "none" => FlowControl::None,
                        "software" | "xonxoff" => FlowControl::Software,
                        "hardware" | "rtscts" => FlowControl::Hardware,
                        _ => return Err("serial.open: 'flow' must be none, software or hardware".into()),
                    }
                }
                "timeout" => c.timeout = duration_arg(v, "serial.open timeout")?,
                other => return Err(format!("serial.open: unknown option '{}' (baud dataBits parity stopBits flow timeout)", other)),
            }
        }
        Ok(c)
    }
}

fn lock<T: ?Sized>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reads until `stop(buffer)` gives a split position, or the deadline.
fn read_until(port: &Port, pending: &Mutex<Vec<u8>>, timeout: Duration, stop: impl Fn(&[u8]) -> Option<usize>) -> Result<Option<Vec<u8>>, String> {
    let deadline = Instant::now() + timeout;
    let mut buf = std::mem::take(&mut *lock(pending));
    let mut chunk = [0u8; 512];
    loop {
        if let Some(i) = stop(&buf) {
            let rest = buf.split_off(i);
            *lock(pending) = rest;
            return Ok(Some(buf));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            *lock(pending) = buf;
            return Ok(None);
        }
        let mut p = lock(port);
        let _ = p.set_timeout(left.min(Duration::from_millis(100)));
        match p.read(&mut chunk) {
            Ok(0) => {}
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => {
                *lock(pending) = buf;
                return Err(io_err!("serial: read failed: {}", e));
            }
        }
    }
}

pub fn method(this: &J, method: &str, args: &[J]) -> R {
    let obj = get(this).ok_or_else(|| io_err!("serial: the port is closed"))?;
    let Obj::Port(po) = &*obj else {
        return Err(format!("{}: expects a SerialPort", method));
    };
    let port = &po.port;
    let level = || args.first().is_none_or(truthy);
    let timeout_at = |i: usize| -> Result<Duration, String> {
        match opt_arg(args, i) {
            Some(v) => duration_arg(v, method),
            None => Ok(po.timeout),
        }
    };
    match method {
        "setRts" => lock(port).write_request_to_send(level()).map_err(|e| io_err!("serial: {}", e))?,
        "setDtr" => lock(port).write_data_terminal_ready(level()).map_err(|e| io_err!("serial: {}", e))?,
        "setBaud" => match args.first().and_then(int_of) {
            Some(n) if n > 0 && n <= u32::MAX as i64 => lock(port).set_baud_rate(n as u32).map_err(|e| io_err!("serial: {}", e))?,
            _ => return Err("setBaud: expects a positive int".into()),
        },
        "available" => {
            let extra = lock(&po.pending).len() as u64;
            let n = lock(port).bytes_to_read().map_err(|e| io_err!("serial: {}", e))? as u64;
            return Ok(J::from(n + extra));
        }
        "clear" => {
            lock(&po.pending).clear();
            lock(port).clear(serialport::ClearBuffer::All).map_err(|e| io_err!("serial: {}", e))?
        }
        "signals" => {
            let mut p = lock(port);
            return Ok(json!({
                "cts": p.read_clear_to_send().unwrap_or(false),
                "dsr": p.read_data_set_ready().unwrap_or(false),
                "ri": p.read_ring_indicator().unwrap_or(false),
                "cd": p.read_carrier_detect().unwrap_or(false),
            }));
        }
        // write(str | bytes) → number of bytes written
        "write" => {
            max_args(args, 1, "write")?;
            let data = bytes_of(args.first().unwrap_or(&J::Null), "write")?;
            let mut p = lock(port);
            let limit = p.timeout();
            p.write_all(&data).and_then(|_| drain(&mut **p, limit)).map_err(|e| io_err!("serial: write failed: {}", e))?;
            return Ok(J::from(data.len()));
        }
        "flush" => {
            let mut p = lock(port);
            let limit = p.timeout();
            drain(&mut **p, limit).map_err(|e| io_err!("serial: {}", e))?
        }
        // read(max = 4096, timeout) → bytes (what arrived; waits for at least one byte)
        // readText(max, timeout) → str
        "read" | "readText" => {
            max_args(args, 2, method)?;
            let max = match opt_arg(args, 0) {
                Some(v) => match int_of(v) {
                    Some(n) if n > 0 => n as usize,
                    _ => return Err(format!("{}: max must be a positive int, got {}", method, display(v))),
                },
                None => 4096,
            };
            let tm = timeout_at(1)?;
            let got = read_until(port, &po.pending, tm, |b| if b.is_empty() { None } else { Some(b.len().min(max)) })?.unwrap_or_default();
            return Ok(if method == "readText" { J::from(String::from_utf8_lossy(&got).into_owned()) } else { bytes_value(&got) });
        }
        // readLine(timeout) → str without the "\n" / "\r\n"
        "readLine" => {
            max_args(args, 1, "readLine")?;
            let tm = timeout_at(0)?;
            return match read_until(port, &po.pending, tm, |b| b.iter().position(|&c| c == b'\n').map(|i| i + 1))? {
                Some(line) => {
                    let s = String::from_utf8_lossy(&line).into_owned();
                    Ok(J::from(s.trim_end_matches('\n').trim_end_matches('\r').to_string()))
                }
                None => Err(io_err!("serial: timed out waiting for a line")),
            };
        }
        // readUntil(delimiter: str | bytes, timeout) → bytes including the delimiter
        "readUntil" => {
            max_args(args, 2, "readUntil")?;
            let delim = bytes_of(args.first().unwrap_or(&J::Null), "readUntil")?;
            if delim.is_empty() {
                return Err("readUntil: empty delimiter".into());
            }
            let tm = timeout_at(1)?;
            let found = read_until(port, &po.pending, tm, |b| b.windows(delim.len()).position(|w| w == delim.as_slice()).map(|i| i + delim.len()))?;
            return found.map(|b| bytes_value(&b)).ok_or_else(|| io_err!("serial: timed out waiting for the delimiter"));
        }
        other => {
            return Err(format!(
                "method '{}' does not exist on SerialPort (write read readText readLine readUntil flush available clear setRts setDtr setBaud signals close)",
                other
            ));
        }
    }
    Ok(J::Null)
}

#[cfg(all(test, unix))]
mod tests {
    use crate::tests::{LOCK, call};
    use serde_json::json;

    #[test]
    fn virtual_pair_lines_and_delimiters() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let before = crate::fhw_count();
        let p = call(r#"{"op":"serial.pair","args":[]}"#);
        let a = p["ok"][0]["$h"].as_u64().unwrap();
        let b = p["ok"][1]["$h"].as_u64().unwrap();
        assert_eq!(p["ok"][0]["open"], json!(true));
        let w = call(&format!(r#"{{"op":"port.write","args":[{{"$h":{}}},"hello\r\nwor"]}}"#, a));
        assert_eq!(w, json!({ "ok": 10 }));
        let l = call(&format!(r#"{{"op":"port.readLine","args":[{{"$h":{}}},1000]}}"#, b));
        assert_eq!(l, json!({ "ok": "hello" }));
        call(&format!(r#"{{"op":"port.write","args":[{{"$h":{}}},{{"$b":"6c647c"}}]}}"#, a));
        let u = call(&format!(r#"{{"op":"port.readUntil","args":[{{"$h":{}}},"|",{{"$d":1000000000}}]}}"#, b));
        assert_eq!(u, json!({ "ok": { "$b": "776f726c647c" }, "s": 1 }));
        let t = call(&format!(r#"{{"op":"port.readLine","args":[{{"$h":{}}},30]}}"#, b));
        assert_eq!(t, json!({ "err": "serial: timed out waiting for a line" }));
        let bad = call(&format!(r#"{{"op":"port.read","args":[{{"$h":{}}},0]}}"#, b));
        assert!(bad["fatal"].as_str().unwrap().starts_with("read: max must be"));
        crate::fhw_release(a);
        let closed = call(&format!(r#"{{"op":"port.write","args":[{{"$h":{}}},"x"]}}"#, a));
        assert_eq!(closed, json!({ "err": "serial: the port is closed" }));
        crate::fhw_release(b);
        assert_eq!(crate::fhw_count(), before);
    }
}

/// Waits until what was written has left the port, for at most `limit`. `flush()` (tcdrain)
/// has no limit: with a peer that does not take the bytes (flow control held, a pty nobody
/// reads) it never returns, and the timeout of the operation was never reached. A port that
/// cannot say how much is still queued is flushed as before.
pub(crate) fn drain(p: &mut dyn serialport::SerialPort, limit: std::time::Duration) -> std::io::Result<()> {
    let start = std::time::Instant::now();
    loop {
        match p.bytes_to_write() {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(_) => return std::io::Write::flush(p),
        }
        if start.elapsed() >= limit {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out: the other end is not taking the data"));
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}
