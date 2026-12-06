//! `hardware/hdmi` — HDMI-CEC: control TVs, receivers and players over the
//! HDMI cable (power, input, volume, remote keys, device discovery). Port of
//! the old `fogu:hdmi` module.
//!
//! Backends: the Linux kernel CEC API (`/dev/cecN`, e.g. Raspberry Pi,
//! many ARM boards and some GPUs) and, elsewhere or with `{ backend:
//! "cec-client" }`, libCEC's `cec-client` program (Pulse-Eight USB adapter).
//! Logical addresses: 0 TV, 4 playback, 5 audio system, 15 broadcast.
//!
//! There are no callbacks: incoming messages are polled with `receive(timeout)`.

use std::sync::Mutex;
use std::time::Duration;

use serde_json::json;

use crate::{J, Obj, R, duration_arg, get, int_of, max_args, opt_arg, opts_map, put, str_list};

// CEC opcodes (HDMI 1.4b, CEC 2.0)
const OP_IMAGE_VIEW_ON: u8 = 0x04;
const OP_STANDBY: u8 = 0x36;
const OP_ACTIVE_SOURCE: u8 = 0x82;
const OP_SET_STREAM_PATH: u8 = 0x86;
const OP_USER_CONTROL_PRESSED: u8 = 0x44;
const OP_USER_CONTROL_RELEASED: u8 = 0x45;
const OP_GIVE_POWER_STATUS: u8 = 0x8F;
const OP_REPORT_POWER_STATUS: u8 = 0x90;
const OP_GIVE_OSD_NAME: u8 = 0x46;
const OP_SET_OSD_NAME: u8 = 0x47;
const OP_GIVE_VENDOR_ID: u8 = 0x8C;
const OP_DEVICE_VENDOR_ID: u8 = 0x87;
const OP_GIVE_PHYSICAL_ADDR: u8 = 0x83;
const OP_REPORT_PHYSICAL_ADDR: u8 = 0x84;
const OP_INACTIVE_SOURCE: u8 = 0x9D;

/// Remote-control keys (User Control codes).
pub const KEYS: &[(&str, u8)] = &[
    ("select", 0x00), ("up", 0x01), ("down", 0x02), ("left", 0x03), ("right", 0x04), ("menu", 0x09), ("back", 0x0D),
    ("exit", 0x0D), ("0", 0x20), ("1", 0x21), ("2", 0x22), ("3", 0x23), ("4", 0x24), ("5", 0x25), ("6", 0x26), ("7", 0x27),
    ("8", 0x28), ("9", 0x29), ("enter", 0x2B), ("channelUp", 0x30), ("channelDown", 0x31), ("input", 0x34), ("info", 0x35),
    ("power", 0x40), ("volumeUp", 0x41), ("volumeDown", 0x42), ("mute", 0x43), ("play", 0x44), ("stop", 0x45),
    ("pause", 0x46), ("record", 0x47), ("rewind", 0x48), ("forward", 0x49), ("eject", 0x4A), ("next", 0x4B),
    ("previous", 0x4C), ("powerToggle", 0x6B), ("powerOff", 0x6C), ("powerOn", 0x6D), ("red", 0x72), ("green", 0x73),
    ("yellow", 0x74), ("blue", 0x71),
];

const DEVICES: &[&str] = &[
    "TV", "Recorder 1", "Recorder 2", "Tuner 1", "Playback 1", "Audio system", "Tuner 2", "Tuner 3", "Playback 2",
    "Recorder 3", "Tuner 4", "Playback 3", "Reserved 1", "Reserved 2", "Specific use", "Broadcast",
];

pub fn module(name: &str, a: &[J]) -> R {
    match name {
        // hdmi.open(device = "/dev/cec0", { backend: "kernel" | "cec-client", name = "Fogu", type = "playback" })
        "open" => {
            max_args(a, 2, "hdmi.open")?;
            let device = opt_arg(a, 0).and_then(J::as_str).map(str::to_string);
            let o = a.iter().find_map(|v| opts_map(Some(v)));
            let s = |k: &str| o.and_then(|m| m.get(k)).map(crate::display);
            let name = s("name").unwrap_or_else(|| "Fogu".into());
            let kind = s("type").unwrap_or_else(|| "playback".into());
            let backend = s("backend");
            let b = Backend::open(device, backend, &name, &kind)?;
            let (la, pa, kind) = b.info();
            Ok(put(
                Obj::Cec(Cec { b: Mutex::new(b) }),
                vec![("logicalAddress", J::from(la)), ("physicalAddress", J::from(phys_str(pa))), ("backend", J::from(kind))],
            ))
        }
        // hdmi.devices() → the CEC adapters (/dev/cec*) on this machine
        "devices" => {
            let mut v: Vec<String> = std::fs::read_dir("/dev")
                .map(|rd| {
                    rd.flatten()
                        .map(|e| e.file_name().to_string_lossy().to_string())
                        .filter(|n| n.starts_with("cec"))
                        .map(|n| format!("/dev/{}", n))
                        .collect()
                })
                .unwrap_or_default();
            v.sort();
            Ok(str_list(v))
        }
        "keys" => Ok(str_list(KEYS.iter().map(|k| k.0.to_string()))),
        _ => Err(format!("hardware: unknown operation 'hdmi.{}'", name)),
    }
}

/// "1.0.0.0" ↔ 0x1000
fn parse_phys(s: &str) -> Result<u16, String> {
    let parts: Vec<u16> = s
        .split('.')
        .map(|p| p.parse::<u16>().map_err(|_| ()))
        .collect::<Result<_, _>>()
        .map_err(|_| format!("hdmi: invalid physical address '{}' (e.g. \"1.0.0.0\")", s))?;
    if parts.len() != 4 || parts.iter().any(|p| *p > 15) {
        return Err(format!("hdmi: invalid physical address '{}' (e.g. \"1.0.0.0\")", s));
    }
    Ok(parts[0] << 12 | parts[1] << 8 | parts[2] << 4 | parts[3])
}

fn phys_str(p: u16) -> String {
    format!("{}.{}.{}.{}", p >> 12, (p >> 8) & 0xf, (p >> 4) & 0xf, p & 0xf)
}

fn power_name(b: u8) -> &'static str {
    match b {
        0 => "on",
        1 => "standby",
        2 => "turning on",
        3 => "turning off",
        _ => "unknown",
    }
}

/// A received or replied CEC frame: header, opcode, operands.
#[derive(Clone, Debug)]
struct Frame {
    from: u8,
    to: u8,
    opcode: Option<u8>,
    params: Vec<u8>,
}

enum Backend {
    #[cfg(target_os = "linux")]
    Kernel(kernel::Dev),
    Client(client::Proc),
}

impl Backend {
    fn open(device: Option<String>, backend: Option<String>, name: &str, kind: &str) -> Result<Backend, String> {
        let want_client = backend.as_deref() == Some("cec-client");
        #[cfg(target_os = "linux")]
        if !want_client {
            let dev = device.clone().unwrap_or_else(|| "/dev/cec0".into());
            if std::path::Path::new(&dev).exists() || backend.as_deref() == Some("kernel") {
                return kernel::Dev::open(&dev, name, kind).map(Backend::Kernel);
            }
        }
        if let Some(b) = &backend
            && b != "cec-client" && b != "kernel" {
                return Err(format!("hdmi.open: 'backend' must be \"kernel\" or \"cec-client\", got '{}'", b));
            }
        let _ = want_client;
        client::Proc::open(device.as_deref(), name, kind).map(Backend::Client)
    }

    /// Sends `[opcode, params…]` to `to`; with `reply`, waits for that opcode from `to`.
    fn send(&mut self, to: u8, op: Option<(u8, &[u8])>, reply: Option<u8>) -> Result<Option<Frame>, String> {
        match self {
            #[cfg(target_os = "linux")]
            Backend::Kernel(d) => d.send(to, op, reply),
            Backend::Client(p) => p.send(to, op, reply),
        }
    }

    fn receive(&mut self, timeout: Duration) -> Result<Option<Frame>, String> {
        match self {
            #[cfg(target_os = "linux")]
            Backend::Kernel(d) => d.receive(timeout),
            Backend::Client(p) => p.receive(timeout),
        }
    }

    fn info(&self) -> (u8, u16, &'static str) {
        match self {
            #[cfg(target_os = "linux")]
            Backend::Kernel(d) => (d.logical, d.physical, "kernel"),
            Backend::Client(p) => (p.logical, p.physical, "cec-client"),
        }
    }

    fn key(&mut self, to: u8, code: u8) -> Result<(), String> {
        self.send(to, Some((OP_USER_CONTROL_PRESSED, &[code])), None)?;
        std::thread::sleep(Duration::from_millis(80));
        self.send(to, Some((OP_USER_CONTROL_RELEASED, &[])), None)?;
        Ok(())
    }

    fn query(&mut self, to: u8, ask: u8, answer: u8) -> Result<Option<Frame>, String> {
        self.send(to, Some((ask, &[])), Some(answer))
    }
}

pub struct Cec {
    b: Mutex<Backend>,
}

fn addr_arg(v: Option<&J>, default: u8, what: &str) -> Result<u8, String> {
    let bad = || format!("{}: a logical address is 0..15, \"tv\", \"audio\" or \"broadcast\"", what);
    match v {
        None | Some(J::Null) => Ok(default),
        Some(J::String(s)) => match s.as_str() {
            "tv" => Ok(0),
            "audio" => Ok(5),
            "broadcast" | "all" => Ok(15),
            _ => Err(bad()),
        },
        Some(v) => match int_of(v) {
            Some(n) if (0..=15).contains(&n) => Ok(n as u8),
            _ => Err(bad()),
        },
    }
}

fn frame_value(f: &Frame) -> J {
    json!({ "from": f.from, "to": f.to, "opcode": f.opcode, "params": f.params })
}

pub fn method(this: &J, method: &str, a: &[J]) -> R {
    let obj = get(this).ok_or_else(|| io_err!("hdmi: the adapter is closed"))?;
    let Obj::Cec(c) = &*obj else {
        return Err(format!("{}: expects a Cec", method));
    };
    let mut b = c.b.lock().unwrap_or_else(|e| e.into_inner());
    let (me, pa, _) = b.info();
    let pa_bytes = [(pa >> 8) as u8, pa as u8];
    match method {
        // on(address = TV): Image View On
        "on" => {
            let to = addr_arg(a.first(), 0, method)?;
            b.send(to, Some((OP_IMAGE_VIEW_ON, &[])), None)?;
        }
        // standby(address = broadcast)
        "standby" | "off" => {
            let to = addr_arg(a.first(), 15, method)?;
            b.send(to, Some((OP_STANDBY, &[])), None)?;
        }
        // activeSource(): the TV switches to this device's input
        "activeSource" => {
            b.send(0, Some((OP_IMAGE_VIEW_ON, &[])), None)?;
            b.send(15, Some((OP_ACTIVE_SOURCE, &pa_bytes)), None)?;
        }
        "inactiveSource" => {
            b.send(0, Some((OP_INACTIVE_SOURCE, &pa_bytes)), None)?;
        }
        // setInput("2.0.0.0" | 2): switch the TV to that HDMI input
        "setInput" => {
            let p = match a.first() {
                Some(J::String(s)) => parse_phys(s)?,
                Some(v) => match int_of(v) {
                    Some(n) if (1..=15).contains(&n) => (n as u16) << 12,
                    _ => return Err("setInput: expects an input number (1, 2…) or a physical address \"2.0.0.0\"".into()),
                },
                None => return Err("setInput: expects an input number (1, 2…) or a physical address \"2.0.0.0\"".into()),
            };
            b.send(15, Some((OP_SET_STREAM_PATH, &[(p >> 8) as u8, p as u8])), None)?;
        }
        // volumeUp/volumeDown/mute(address = audio system, falls back to the TV)
        "volumeUp" | "volumeDown" | "mute" => {
            let code = match method {
                "volumeUp" => 0x41,
                "volumeDown" => 0x42,
                _ => 0x43,
            };
            let to = addr_arg(a.first(), 5, method)?;
            if b.key(to, code).is_err() && to == 5 {
                b.key(0, code)?;
            }
        }
        // key(name | code, address = TV)
        "key" => {
            let code = match a.first() {
                Some(J::String(k)) => KEYS.iter().find(|x| x.0 == k).map(|x| x.1).ok_or_else(|| format!("key: unknown key '{}' (see hdmi.keys)", k))?,
                Some(v) => match int_of(v) {
                    Some(n) if (0..=255).contains(&n) => n as u8,
                    _ => return Err("key(name | code, address)".into()),
                },
                None => return Err("key(name | code, address)".into()),
            };
            let to = addr_arg(a.get(1), 0, method)?;
            b.key(to, code)?;
        }
        "powerStatus" => {
            let to = addr_arg(a.first(), 0, method)?;
            return Ok(match b.query(to, OP_GIVE_POWER_STATUS, OP_REPORT_POWER_STATUS)? {
                Some(f) => J::from(power_name(f.params.first().copied().unwrap_or(255))),
                None => J::Null,
            });
        }
        "osdName" => {
            let to = addr_arg(a.first(), 0, method)?;
            return Ok(b.query(to, OP_GIVE_OSD_NAME, OP_SET_OSD_NAME)?.map_or(J::Null, |f| J::from(String::from_utf8_lossy(&f.params).into_owned())));
        }
        "vendor" => {
            let to = addr_arg(a.first(), 0, method)?;
            return Ok(b.query(to, OP_GIVE_VENDOR_ID, OP_DEVICE_VENDOR_ID)?.map_or(J::Null, |f| {
                let id = f.params.iter().take(3).fold(0u32, |v, b| v << 8 | *b as u32);
                J::from(format!("{:06x}", id))
            }));
        }
        "physicalAddressOf" => {
            let to = addr_arg(a.first(), 0, method)?;
            return Ok(b.query(to, OP_GIVE_PHYSICAL_ADDR, OP_REPORT_PHYSICAL_ADDR)?.map_or(J::Null, |f| {
                J::from(phys_str((*f.params.first().unwrap_or(&0) as u16) << 8 | *f.params.get(1).unwrap_or(&0) as u16))
            }));
        }
        // scan() → [{ address, device, name, power }] of the devices that answer a poll
        "scan" => {
            let mut out = Vec::new();
            for la in 0u8..15 {
                if la == me {
                    continue;
                }
                let present = b.send(la, None, None).is_ok();
                if !present {
                    continue;
                }
                let name = b.query(la, OP_GIVE_OSD_NAME, OP_SET_OSD_NAME).ok().flatten().map(|f| String::from_utf8_lossy(&f.params).into_owned());
                let power = b.query(la, OP_GIVE_POWER_STATUS, OP_REPORT_POWER_STATUS).ok().flatten().and_then(|f| f.params.first().copied());
                out.push(json!({
                    "address": la,
                    "device": DEVICES[la as usize],
                    "name": name,
                    "power": power.map(power_name),
                }));
            }
            return Ok(J::Array(out));
        }
        // send(address, opcode, [params], { reply: opcode }) → reply frame or nil
        "send" => {
            let to = addr_arg(a.first(), 0, method)?;
            let op = match a.get(1).and_then(int_of) {
                Some(n) if (0..=255).contains(&n) => n as u8,
                _ => return Err("send(address, opcode, params, { reply })".into()),
            };
            let params: Vec<u8> = match a.get(2) {
                Some(J::Array(l)) => l
                    .iter()
                    .map(|v| match int_of(v) {
                        Some(n) if (0..=255).contains(&n) => Ok(n as u8),
                        _ => Err("send: params are bytes".to_string()),
                    })
                    .collect::<Result<_, _>>()?,
                _ => Vec::new(),
            };
            if params.len() > 14 {
                return Err("send: at most 14 parameter bytes".into());
            }
            let reply = a.iter().find_map(|v| opts_map(Some(v))).and_then(|m| m.get("reply")).and_then(int_of).map(|n| n as u8);
            return Ok(b.send(to, Some((op, &params)), reply)?.map_or(J::Null, |f| frame_value(&f)));
        }
        // receive(timeout = 1s) → the next message sent to us (or broadcast), or nil
        "receive" => {
            let t = match opt_arg(a, 0) {
                Some(v) => duration_arg(v, "receive")?,
                None => Duration::from_secs(1),
            };
            return Ok(b.receive(t)?.map_or(J::Null, |f| frame_value(&f)));
        }
        other => {
            return Err(format!(
                "method '{}' does not exist on Cec (on standby off activeSource inactiveSource setInput volumeUp volumeDown mute key powerStatus osdName vendor physicalAddressOf scan send receive close)",
                other
            ));
        }
    }
    Ok(J::Null)
}

// ================= LINUX KERNEL CEC API =================

#[cfg(target_os = "linux")]
mod kernel {
    use super::Frame;
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    #[repr(C)]
    #[derive(Default)]
    struct CecMsg {
        tx_ts: u64,
        rx_ts: u64,
        len: u32,
        timeout: u32,
        sequence: u32,
        flags: u32,
        msg: [u8; 16],
        reply: u8,
        rx_status: u8,
        tx_status: u8,
        tx_arb_lost_cnt: u8,
        tx_nack_cnt: u8,
        tx_low_drive_cnt: u8,
        tx_error_cnt: u8,
    }

    #[repr(C)]
    struct CecLogAddrs {
        log_addr: [u8; 4],
        log_addr_mask: u16,
        cec_version: u8,
        num_log_addrs: u8,
        vendor_id: u32,
        flags: u32,
        osd_name: [u8; 15],
        primary_device_type: [u8; 4],
        log_addr_type: [u8; 4],
        all_device_types: [u8; 4],
        features: [[u8; 12]; 4],
    }

    const fn ioc(dir: u32, nr: u32, size: usize) -> libc::c_ulong {
        ((dir << 30) | ((size as u32) << 16) | ((b'a' as u32) << 8) | nr) as libc::c_ulong
    }
    const R: u32 = 2;
    const W: u32 = 1;
    pub(super) const G_PHYS: libc::c_ulong = ioc(R, 1, 2);
    pub(super) const G_LOG: libc::c_ulong = ioc(R, 3, std::mem::size_of::<CecLogAddrs>());
    pub(super) const S_LOG: libc::c_ulong = ioc(R | W, 4, std::mem::size_of::<CecLogAddrs>());
    pub(super) const TRANSMIT: libc::c_ulong = ioc(R | W, 5, std::mem::size_of::<CecMsg>());
    pub(super) const RECEIVE: libc::c_ulong = ioc(R | W, 6, std::mem::size_of::<CecMsg>());
    pub(super) const S_MODE: libc::c_ulong = ioc(W, 9, 4);
    const TX_OK: u8 = 0x01;

    pub struct Dev {
        f: std::fs::File,
        pub logical: u8,
        pub physical: u16,
    }

    fn err(what: &str) -> String {
        io_err!("hdmi: {}: {}", what, std::io::Error::last_os_error())
    }

    impl Dev {
        pub fn open(path: &str, name: &str, kind: &str) -> Result<Dev, String> {
            let f = std::fs::OpenOptions::new().read(true).write(true).open(path).map_err(|e| io_err!("hdmi.open: {}: {}", path, e))?;
            let fd = f.as_raw_fd();
            // initiator + follower: we send and receive messages
            let mode: u32 = 0x01 | 0x10;
            if unsafe { libc::ioctl(fd, S_MODE, &mode) } < 0 {
                return Err(err("set mode"));
            }
            let mut la: CecLogAddrs = unsafe { std::mem::zeroed() };
            if unsafe { libc::ioctl(fd, G_LOG, &mut la) } < 0 {
                return Err(err("get logical addresses"));
            }
            if la.num_log_addrs == 0 {
                // claim one: playback (4), recording (1), tuner (3) or audio system (5)
                let (prim, ltype, all) = match kind {
                    "recorder" | "recording" => (1u8, 1u8, 0x40u8),
                    "tuner" => (3, 2, 0x20),
                    "audio" => (5, 4, 0x08),
                    _ => (4, 3, 0x10),
                };
                let mut set: CecLogAddrs = unsafe { std::mem::zeroed() };
                set.cec_version = 6;
                set.num_log_addrs = 1;
                set.vendor_id = 0xffffffff;
                for (i, b) in name.bytes().take(14).enumerate() {
                    set.osd_name[i] = b;
                }
                set.primary_device_type[0] = prim;
                set.log_addr_type[0] = ltype;
                set.all_device_types[0] = all;
                if unsafe { libc::ioctl(fd, S_LOG, &mut set) } < 0 {
                    return Err(err("claim a logical address"));
                }
                la = set;
            }
            let mut phys: u16 = 0xffff;
            unsafe { libc::ioctl(fd, G_PHYS, &mut phys) };
            let logical = if la.log_addr[0] == 0xff { 15 } else { la.log_addr[0] };
            Ok(Dev { f, logical, physical: phys })
        }

        pub fn send(&mut self, to: u8, op: Option<(u8, &[u8])>, reply: Option<u8>) -> Result<Option<Frame>, String> {
            let mut m = CecMsg::default();
            m.msg[0] = (self.logical << 4) | (to & 0x0f);
            m.len = 1;
            if let Some((opcode, params)) = op {
                m.msg[1] = opcode;
                m.msg[2..2 + params.len()].copy_from_slice(params);
                m.len = 2 + params.len() as u32;
            }
            if let Some(r) = reply {
                m.reply = r;
                m.timeout = 1000;
            }
            if unsafe { libc::ioctl(self.f.as_raw_fd(), TRANSMIT, &mut m) } < 0 {
                return Err(err("transmit"));
            }
            if m.tx_status & TX_OK == 0 {
                return Err(io_err!("hdmi: no acknowledgement from device {} (status 0x{:02x})", to, m.tx_status));
            }
            if reply.is_some() {
                if m.rx_status & 0x01 == 0 {
                    return Ok(None);
                }
                return Ok(Some(to_frame(&m)));
            }
            Ok(None)
        }

        pub fn receive(&mut self, timeout: Duration) -> Result<Option<Frame>, String> {
            let mut m = CecMsg { timeout: timeout.as_millis().min(u32::MAX as u128) as u32, ..Default::default() };
            if unsafe { libc::ioctl(self.f.as_raw_fd(), RECEIVE, &mut m) } < 0 {
                let e = std::io::Error::last_os_error();
                if e.raw_os_error() == Some(libc::ETIMEDOUT) {
                    return Ok(None);
                }
                return Err(io_err!("hdmi: receive: {}", e));
            }
            Ok(Some(to_frame(&m)))
        }
    }

    fn to_frame(m: &CecMsg) -> Frame {
        let len = (m.len as usize).min(16);
        Frame {
            from: m.msg[0] >> 4,
            to: m.msg[0] & 0x0f,
            opcode: if len > 1 { Some(m.msg[1]) } else { None },
            params: if len > 2 { m.msg[2..len].to_vec() } else { Vec::new() },
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn struct_sizes_and_ioctl_numbers_match_linux_cec_h() {
            assert_eq!(std::mem::size_of::<CecMsg>(), 56);
            assert_eq!(std::mem::size_of::<CecLogAddrs>(), 92);
            // values from <linux/cec.h> on x86_64
            assert_eq!(TRANSMIT, 0xc0386105);
            assert_eq!(RECEIVE, 0xc0386106);
            assert_eq!(S_MODE, 0x40046109);
            assert_eq!(G_PHYS, 0x80026101);
            assert_eq!(S_LOG, 0xc05c6104);
        }
    }
}

// ================= libCEC cec-client =================

mod client {
    use super::Frame;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::mpsc::{Receiver, channel};
    use std::time::{Duration, Instant};

    pub struct Proc {
        child: Child,
        stdin: ChildStdin,
        lines: Receiver<String>,
        pub logical: u8,
        pub physical: u16,
    }

    impl Drop for Proc {
        fn drop(&mut self) {
            let _ = writeln!(self.stdin, "q");
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl Proc {
        pub fn open(port: Option<&str>, name: &str, kind: &str) -> Result<Proc, String> {
            let t = match kind {
                "recorder" | "recording" => "r",
                "tuner" => "t",
                "audio" => "a",
                _ => "p",
            };
            let mut c = Command::new("cec-client");
            c.args(["-t", t, "-o", name, "-d", "8"]);
            if let Some(p) = port {
                c.arg(p);
            }
            let mut child = c
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| io_err!("hdmi.open: no /dev/cec device and cannot run 'cec-client' (libCEC): {}", e))?;
            let stdin = child.stdin.take().expect("piped");
            let stdout = child.stdout.take().expect("piped");
            let (tx, lines) = channel();
            std::thread::spawn(move || {
                for l in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if tx.send(l).is_err() {
                        break;
                    }
                }
            });
            let mut p = Proc { child, stdin, lines, logical: 15, physical: 0xffff };
            // wait for the adapter: "... logical address(es) = Playback 1 (4)" and "physical address: 1.0.0.0"
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut opened = false;
            while Instant::now() < deadline {
                let Ok(l) = p.lines.recv_timeout(Duration::from_millis(200)) else {
                    if matches!(p.child.try_wait(), Ok(Some(_))) {
                        return Err(io_err!("hdmi.open: cec-client exited (no CEC adapter found?)"));
                    }
                    continue;
                };
                if l.contains("unable to open") || l.contains("could not open") || l.contains("autodetect FAILED") {
                    return Err(io_err!("hdmi.open: cec-client: {}", l.trim()));
                }
                if let Some(n) = logical_from(&l) {
                    p.logical = n;
                }
                if let Some(i) = l.to_lowercase().find("physical address")
                    && let Some(addr) = l[i..].split_whitespace().find(|w| w.matches('.').count() == 3)
                        && let Ok(v) = super::parse_phys(addr.trim_end_matches(',')) {
                            p.physical = v;
                        }
                if l.contains("waiting for input") {
                    opened = true;
                    break;
                }
            }
            if !opened {
                return Err(io_err!("hdmi.open: cec-client did not become ready"));
            }
            Ok(p)
        }

        fn drain(&self) {
            while self.lines.try_recv().is_ok() {}
        }

        pub fn send(&mut self, to: u8, op: Option<(u8, &[u8])>, reply: Option<u8>) -> Result<Option<Frame>, String> {
            self.drain();
            let mut bytes = vec![(self.logical << 4) | (to & 0x0f)];
            if let Some((o, params)) = op {
                bytes.push(o);
                bytes.extend_from_slice(params);
            }
            let hex: Vec<String> = bytes.iter().map(|b| format!("{:02X}", b)).collect();
            writeln!(self.stdin, "tx {}", hex.join(":")).map_err(|e| io_err!("hdmi: cec-client: {}", e))?;
            let deadline = Instant::now() + Duration::from_millis(if reply.is_some() { 1500 } else { 600 });
            while Instant::now() < deadline {
                let Ok(l) = self.lines.recv_timeout(Duration::from_millis(50)) else { continue };
                if l.contains("not acked") || l.contains("NACK") {
                    return Err(io_err!("hdmi: no acknowledgement from device {}", to));
                }
                if let (Some(want), Some(f)) = (reply, parse_traffic(&l))
                    && f.from == (to & 0x0f) && f.opcode == Some(want) {
                        return Ok(Some(f));
                    }
            }
            Ok(None)
        }

        pub fn receive(&mut self, timeout: Duration) -> Result<Option<Frame>, String> {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                let Ok(l) = self.lines.recv_timeout(Duration::from_millis(50)) else { continue };
                if let Some(f) = parse_traffic(&l) {
                    return Ok(Some(f));
                }
            }
            Ok(None)
        }
    }

    /// "logical address(es) = Playback 1 (4)" → 4 (the first address when there are several).
    /// The old `fogu:hdmi` split at the first '(' — the one of "(es)" — and never found it.
    fn logical_from(l: &str) -> Option<u8> {
        const MARK: &str = "logical address(es) = ";
        let rest = &l[l.find(MARK)? + MARK.len()..];
        let open = rest.find('(')?;
        let close = rest[open..].find(')')? + open;
        rest[open + 1..close].trim().parse::<u8>().ok().filter(|n| *n <= 15)
    }

    /// "TRAFFIC: [  1234] >> 04:90:00" → frame (received messages only).
    fn parse_traffic(l: &str) -> Option<Frame> {
        let data = l.split(">>").nth(1)?.trim();
        let bytes: Vec<u8> = data.split(':').map(|h| u8::from_str_radix(h.trim(), 16)).collect::<Result<_, _>>().ok()?;
        let head = *bytes.first()?;
        Some(Frame { from: head >> 4, to: head & 0x0f, opcode: bytes.get(1).copied(), params: bytes.get(2..).unwrap_or(&[]).to_vec() })
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn parses_cec_client_traffic() {
            let f = super::parse_traffic("TRAFFIC: [          3561]\t>> 04:90:00").unwrap();
            assert_eq!((f.from, f.to, f.opcode, f.params), (0, 4, Some(0x90), vec![0]));
            assert!(super::parse_traffic("TRAFFIC: [ 1]\t<< 40:04").is_none());
            assert_eq!(super::logical_from("DEBUG:   [  100]\tlogical address(es) = Playback 1 (4)"), Some(4));
            assert_eq!(super::logical_from("logical address(es) = Recorder 1 (1), Playback 1 (4) "), Some(1));
            assert_eq!(super::logical_from("physical address: 1.0.0.0"), None);
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_addresses() {
        assert_eq!(parse_phys("1.2.0.0").unwrap(), 0x1200);
        assert_eq!(phys_str(0x2100), "2.1.0.0");
        assert!(parse_phys("1.2.3").is_err());
    }

    #[test]
    fn addresses_and_keys() {
        assert_eq!(addr_arg(Some(&json!("tv")), 5, "t").unwrap(), 0);
        assert_eq!(addr_arg(Some(&json!("broadcast")), 0, "t").unwrap(), 15);
        assert_eq!(addr_arg(None, 5, "t").unwrap(), 5);
        assert!(addr_arg(Some(&json!(16)), 0, "t").is_err());
        assert!(addr_arg(Some(&json!(1.0)), 0, "t").is_err());
        assert_eq!(KEYS.len(), 43);
        let f = frame_value(&Frame { from: 0, to: 4, opcode: Some(0x90), params: vec![0] });
        assert_eq!(f, json!({ "from": 0, "to": 4, "opcode": 144, "params": [0] }));
    }
}
