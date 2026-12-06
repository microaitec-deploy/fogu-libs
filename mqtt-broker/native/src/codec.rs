//! MQTT 3.1, 3.1.1 and 5.0 packets: parsing (client → broker) and encoding
//! (broker → client). Only what a broker needs: the broker never sends
//! CONNECT, SUBSCRIBE or UNSUBSCRIBE and never receives CONNACK, SUBACK…

use std::fmt;

pub const CONNECT: u8 = 1;
pub const CONNACK: u8 = 2;
pub const PUBLISH: u8 = 3;
pub const PUBACK: u8 = 4;
pub const PUBREC: u8 = 5;
pub const PUBREL: u8 = 6;
pub const PUBCOMP: u8 = 7;
pub const SUBSCRIBE: u8 = 8;
pub const SUBACK: u8 = 9;
pub const UNSUBSCRIBE: u8 = 10;
pub const UNSUBACK: u8 = 11;
pub const PINGREQ: u8 = 12;
pub const PINGRESP: u8 = 13;
pub const DISCONNECT: u8 = 14;
pub const AUTH: u8 = 15;

/// A malformed packet (the connection is closed; MQTT 5 clients get a
/// DISCONNECT with `code` first).
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub code: u8,
    pub msg: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

fn malformed(msg: &str) -> Error {
    Error { code: 0x81, msg: format!("malformed packet: {}", msg) }
}

fn protocol(msg: &str) -> Error {
    Error { code: 0x82, msg: format!("protocol error: {}", msg) }
}

/// MQTT 5 properties (every one a broker reads or writes).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Props {
    pub payload_format: Option<u8>,
    pub expiry: Option<u32>,
    pub content_type: Option<String>,
    pub response_topic: Option<String>,
    pub correlation: Option<Vec<u8>>,
    pub sub_ids: Vec<u32>,
    pub session_expiry: Option<u32>,
    pub assigned_id: Option<String>,
    pub server_keep_alive: Option<u16>,
    pub auth_method: Option<String>,
    pub auth_data: Option<Vec<u8>>,
    pub request_problem: Option<u8>,
    pub will_delay: Option<u32>,
    pub request_response: Option<u8>,
    pub response_info: Option<String>,
    pub server_ref: Option<String>,
    pub reason: Option<String>,
    pub receive_max: Option<u16>,
    pub topic_alias_max: Option<u16>,
    pub topic_alias: Option<u16>,
    pub max_qos: Option<u8>,
    pub retain_available: Option<u8>,
    pub user: Vec<(String, String)>,
    pub max_packet: Option<u32>,
    pub wildcard_available: Option<u8>,
    pub sub_id_available: Option<u8>,
    pub shared_available: Option<u8>,
}

impl Props {
    /// Only the properties a PUBLISH carries from the publisher to subscribers.
    pub fn message_only(&self) -> Props {
        Props {
            payload_format: self.payload_format,
            expiry: self.expiry,
            content_type: self.content_type.clone(),
            response_topic: self.response_topic.clone(),
            correlation: self.correlation.clone(),
            user: self.user.clone(),
            ..Props::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Props::default()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Will {
    pub topic: String,
    pub payload: Vec<u8>,
    pub qos: u8,
    pub retain: bool,
    pub props: Props,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Connect {
    /// 3 (MQTT 3.1, "MQIsdp"), 4 (3.1.1) or 5
    pub level: u8,
    pub client_id: String,
    pub clean: bool,
    pub keep_alive: u16,
    pub username: Option<String>,
    pub password: Option<Vec<u8>>,
    pub will: Option<Will>,
    pub props: Props,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Publish {
    pub dup: bool,
    pub qos: u8,
    pub retain: bool,
    pub topic: String,
    pub pid: u16,
    pub payload: Vec<u8>,
    pub props: Props,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SubOpts {
    pub qos: u8,
    pub no_local: bool,
    pub retain_as_published: bool,
    /// 0 send retained at subscribe, 1 only if the subscription is new, 2 never
    pub retain_handling: u8,
}

impl Default for SubOpts {
    fn default() -> Self {
        SubOpts { qos: 0, no_local: false, retain_as_published: false, retain_handling: 0 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Packet {
    Connect(Box<Connect>),
    Publish(Publish),
    /// PUBACK, PUBREC, PUBREL, PUBCOMP: (kind, packet id, reason code)
    Ack(u8, u16, u8),
    Subscribe { pid: u16, filters: Vec<(String, SubOpts)>, sub_id: Option<u32>, user: Vec<(String, String)> },
    Unsubscribe { pid: u16, filters: Vec<String> },
    PingReq,
    Disconnect { code: u8, session_expiry: Option<u32> },
    Auth,
}

// ===================================================================
// reading
// ===================================================================

struct Rd<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Rd<'a> {
    fn left(&self) -> usize {
        self.b.len() - self.i
    }
    fn u8(&mut self) -> Result<u8, Error> {
        let v = *self.b.get(self.i).ok_or_else(|| malformed("truncated"))?;
        self.i += 1;
        Ok(v)
    }
    fn u16(&mut self) -> Result<u16, Error> {
        Ok(((self.u8()? as u16) << 8) | self.u8()? as u16)
    }
    fn u32(&mut self) -> Result<u32, Error> {
        Ok(((self.u16()? as u32) << 16) | self.u16()? as u32)
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if self.left() < n {
            return Err(malformed("truncated"));
        }
        let s = &self.b[self.i..self.i + n];
        self.i += n;
        Ok(s)
    }
    fn bin(&mut self) -> Result<Vec<u8>, Error> {
        let n = self.u16()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn string(&mut self) -> Result<String, Error> {
        let n = self.u16()? as usize;
        let s = self.take(n)?;
        let s = std::str::from_utf8(s).map_err(|_| malformed("invalid UTF-8 string"))?;
        if s.contains('\0') {
            return Err(malformed("NUL in a string"));
        }
        Ok(s.to_string())
    }
    fn varint(&mut self) -> Result<u32, Error> {
        let mut v: u32 = 0;
        for i in 0..4 {
            let b = self.u8()?;
            v |= ((b & 0x7f) as u32) << (7 * i);
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(malformed("variable byte integer too long"))
    }
    fn props(&mut self) -> Result<Props, Error> {
        let n = self.varint()? as usize;
        let end = self.i + n;
        if end > self.b.len() {
            return Err(malformed("properties longer than the packet"));
        }
        let mut p = Props::default();
        while self.i < end {
            let id = self.varint()?;
            match id {
                0x01 => p.payload_format = Some(self.u8()?),
                0x02 => p.expiry = Some(self.u32()?),
                0x03 => p.content_type = Some(self.string()?),
                0x08 => p.response_topic = Some(self.string()?),
                0x09 => p.correlation = Some(self.bin()?),
                0x0B => {
                    let v = self.varint()?;
                    if v == 0 {
                        return Err(protocol("subscription identifier 0"));
                    }
                    p.sub_ids.push(v)
                }
                0x11 => p.session_expiry = Some(self.u32()?),
                0x12 => p.assigned_id = Some(self.string()?),
                0x13 => p.server_keep_alive = Some(self.u16()?),
                0x15 => p.auth_method = Some(self.string()?),
                0x16 => p.auth_data = Some(self.bin()?),
                0x17 => p.request_problem = Some(self.u8()?),
                0x18 => p.will_delay = Some(self.u32()?),
                0x19 => p.request_response = Some(self.u8()?),
                0x1A => p.response_info = Some(self.string()?),
                0x1C => p.server_ref = Some(self.string()?),
                0x1F => p.reason = Some(self.string()?),
                0x21 => p.receive_max = Some(self.u16()?),
                0x22 => p.topic_alias_max = Some(self.u16()?),
                0x23 => p.topic_alias = Some(self.u16()?),
                0x24 => p.max_qos = Some(self.u8()?),
                0x25 => p.retain_available = Some(self.u8()?),
                0x26 => {
                    let k = self.string()?;
                    let v = self.string()?;
                    p.user.push((k, v))
                }
                0x27 => p.max_packet = Some(self.u32()?),
                0x28 => p.wildcard_available = Some(self.u8()?),
                0x29 => p.sub_id_available = Some(self.u8()?),
                0x2A => p.shared_available = Some(self.u8()?),
                _ => return Err(protocol(&format!("unknown property 0x{:02x}", id))),
            }
        }
        if self.i != end {
            return Err(malformed("properties length"));
        }
        Ok(p)
    }
}

/// The length of the next packet in `buf` (header included) once its fixed
/// header is complete: `Ok(None)` means more bytes are needed.
pub fn frame_len(buf: &[u8], max: usize) -> Result<Option<usize>, Error> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let mut len: usize = 0;
    for i in 0..4 {
        let Some(&b) = buf.get(1 + i) else {
            return Ok(None);
        };
        len |= ((b & 0x7f) as usize) << (7 * i);
        if b & 0x80 == 0 {
            let total = 2 + i + len;
            if total > max {
                return Err(Error { code: 0x95, msg: format!("packet too large ({} bytes, the limit is {})", total, max) });
            }
            return Ok(if buf.len() >= total { Some(total) } else { None });
        }
    }
    Err(malformed("remaining length too long"))
}

/// Parses one complete frame (see `frame_len`). `level` is the protocol level
/// of the connection (0 before CONNECT).
pub fn parse(frame: &[u8], level: u8) -> Result<Packet, Error> {
    let h = frame[0];
    let kind = h >> 4;
    let flags = h & 0x0f;
    let mut hdr = 1;
    while frame[hdr] & 0x80 != 0 {
        hdr += 1;
    }
    let mut r = Rd { b: &frame[hdr + 1..], i: 0 };
    let v5 = level == 5;
    let fixed = |want: u8| -> Result<(), Error> {
        if flags != want { Err(malformed("bad fixed header flags")) } else { Ok(()) }
    };
    match kind {
        CONNECT => {
            fixed(0)?;
            parse_connect(&mut r).map(|c| Packet::Connect(Box::new(c)))
        }
        PUBLISH => {
            let qos = (flags >> 1) & 3;
            if qos == 3 {
                return Err(malformed("QoS 3"));
            }
            let dup = flags & 8 != 0;
            if qos == 0 && dup {
                return Err(malformed("DUP on QoS 0"));
            }
            let topic = r.string()?;
            let pid = if qos > 0 { r.u16()? } else { 0 };
            if qos > 0 && pid == 0 {
                return Err(malformed("packet id 0"));
            }
            let props = if v5 { r.props()? } else { Props::default() };
            let payload = r.b[r.i..].to_vec();
            Ok(Packet::Publish(Publish { dup, qos, retain: flags & 1 != 0, topic, pid, payload, props }))
        }
        PUBACK | PUBREC | PUBREL | PUBCOMP => {
            fixed(if kind == PUBREL { 2 } else { 0 })?;
            let pid = r.u16()?;
            let code = if v5 && r.left() > 0 { r.u8()? } else { 0 };
            if v5 && r.left() > 0 {
                r.props()?;
            }
            Ok(Packet::Ack(kind, pid, code))
        }
        SUBSCRIBE => {
            fixed(2)?;
            let pid = r.u16()?;
            let props = if v5 { r.props()? } else { Props::default() };
            let mut filters = Vec::new();
            while r.left() > 0 {
                let f = r.string()?;
                let o = r.u8()?;
                let opts = SubOpts {
                    qos: o & 3,
                    no_local: v5 && o & 4 != 0,
                    retain_as_published: v5 && o & 8 != 0,
                    retain_handling: if v5 { (o >> 4) & 3 } else { 0 },
                };
                if opts.qos == 3 || opts.retain_handling == 3 || (if v5 { o & 0xc0 } else { o & 0xfc }) != 0 {
                    return Err(malformed("bad subscription options"));
                }
                filters.push((f, opts));
            }
            if filters.is_empty() {
                return Err(protocol("SUBSCRIBE without filters"));
            }
            Ok(Packet::Subscribe { pid, filters, sub_id: props.sub_ids.first().copied(), user: props.user })
        }
        UNSUBSCRIBE => {
            fixed(2)?;
            let pid = r.u16()?;
            if v5 {
                r.props()?;
            }
            let mut filters = Vec::new();
            while r.left() > 0 {
                filters.push(r.string()?);
            }
            if filters.is_empty() {
                return Err(protocol("UNSUBSCRIBE without filters"));
            }
            Ok(Packet::Unsubscribe { pid, filters })
        }
        PINGREQ => {
            fixed(0)?;
            Ok(Packet::PingReq)
        }
        DISCONNECT => {
            fixed(0)?;
            let code = if v5 && r.left() > 0 { r.u8()? } else { 0 };
            let props = if v5 && r.left() > 0 { r.props()? } else { Props::default() };
            Ok(Packet::Disconnect { code, session_expiry: props.session_expiry })
        }
        AUTH if v5 => Ok(Packet::Auth),
        _ => Err(protocol(&format!("unexpected packet type {}", kind))),
    }
}

fn parse_connect(r: &mut Rd) -> Result<Connect, Error> {
    let name = r.string()?;
    let level = r.u8()?;
    match (name.as_str(), level) {
        ("MQTT", 4) | ("MQTT", 5) | ("MQIsdp", 3) => {}
        _ => {
            return Err(Error { code: 0x84, msg: format!("unsupported protocol {} level {}", name, level) });
        }
    }
    let f = r.u8()?;
    if f & 1 != 0 {
        return Err(malformed("reserved CONNECT flag"));
    }
    let keep_alive = r.u16()?;
    let props = if level == 5 { r.props()? } else { Props::default() };
    let client_id = r.string()?;
    let will_flag = f & 4 != 0;
    let will_qos = (f >> 3) & 3;
    if will_qos == 3 || (!will_flag && (will_qos != 0 || f & 0x20 != 0)) {
        return Err(malformed("bad will flags"));
    }
    let will = if will_flag {
        let wprops = if level == 5 { r.props()? } else { Props::default() };
        let topic = r.string()?;
        let payload = r.bin()?;
        Some(Will { topic, payload, qos: will_qos, retain: f & 0x20 != 0, props: wprops })
    } else {
        None
    };
    let username = if f & 0x80 != 0 { Some(r.string()?) } else { None };
    let password = if f & 0x40 != 0 { Some(r.bin()?) } else { None };
    Ok(Connect { level, client_id, clean: f & 2 != 0, keep_alive, username, password, will, props })
}

// ===================================================================
// writing
// ===================================================================

fn put_varint(out: &mut Vec<u8>, mut v: usize) {
    loop {
        let mut b = (v % 128) as u8;
        v /= 128;
        if v > 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn varint_len(v: usize) -> usize {
    match v {
        0..=127 => 1,
        128..=16383 => 2,
        16384..=2097151 => 3,
        _ => 4,
    }
}

fn put_str(out: &mut Vec<u8>, s: &[u8]) {
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s);
}

fn props_body(p: &Props) -> Vec<u8> {
    let mut o = Vec::new();
    if let Some(v) = p.payload_format {
        o.extend_from_slice(&[0x01, v]);
    }
    if let Some(v) = p.expiry {
        o.push(0x02);
        o.extend_from_slice(&v.to_be_bytes());
    }
    if let Some(v) = &p.content_type {
        o.push(0x03);
        put_str(&mut o, v.as_bytes());
    }
    if let Some(v) = &p.response_topic {
        o.push(0x08);
        put_str(&mut o, v.as_bytes());
    }
    if let Some(v) = &p.correlation {
        o.push(0x09);
        put_str(&mut o, v);
    }
    for id in &p.sub_ids {
        o.push(0x0B);
        put_varint(&mut o, *id as usize);
    }
    if let Some(v) = p.session_expiry {
        o.push(0x11);
        o.extend_from_slice(&v.to_be_bytes());
    }
    if let Some(v) = &p.assigned_id {
        o.push(0x12);
        put_str(&mut o, v.as_bytes());
    }
    if let Some(v) = p.server_keep_alive {
        o.push(0x13);
        o.extend_from_slice(&v.to_be_bytes());
    }
    if let Some(v) = &p.reason {
        o.push(0x1F);
        put_str(&mut o, v.as_bytes());
    }
    if let Some(v) = p.receive_max {
        o.push(0x21);
        o.extend_from_slice(&v.to_be_bytes());
    }
    if let Some(v) = p.topic_alias_max {
        o.push(0x22);
        o.extend_from_slice(&v.to_be_bytes());
    }
    if let Some(v) = p.max_qos {
        o.extend_from_slice(&[0x24, v]);
    }
    if let Some(v) = p.retain_available {
        o.extend_from_slice(&[0x25, v]);
    }
    for (k, v) in &p.user {
        o.push(0x26);
        put_str(&mut o, k.as_bytes());
        put_str(&mut o, v.as_bytes());
    }
    if let Some(v) = p.max_packet {
        o.push(0x27);
        o.extend_from_slice(&v.to_be_bytes());
    }
    if let Some(v) = p.wildcard_available {
        o.extend_from_slice(&[0x28, v]);
    }
    if let Some(v) = p.sub_id_available {
        o.extend_from_slice(&[0x29, v]);
    }
    if let Some(v) = p.shared_available {
        o.extend_from_slice(&[0x2A, v]);
    }
    o
}

fn put_props(out: &mut Vec<u8>, p: &Props) {
    let b = props_body(p);
    put_varint(out, b.len());
    out.extend_from_slice(&b);
}

fn frame(out: &mut Vec<u8>, header: u8, body: &[u8]) {
    out.push(header);
    put_varint(out, body.len());
    out.extend_from_slice(body);
}

pub fn connack(out: &mut Vec<u8>, v5: bool, session_present: bool, code: u8, props: &Props) {
    let mut b = vec![session_present as u8, code];
    if v5 {
        put_props(&mut b, props);
    }
    frame(out, CONNACK << 4, &b);
}

/// One PUBLISH, written straight into `out` (no intermediate body buffer).
#[allow(clippy::too_many_arguments)]
pub fn publish(out: &mut Vec<u8>, v5: bool, topic: &str, payload: &[u8], qos: u8, retain: bool, dup: bool, pid: u16, props: Option<&Props>) {
    let pb = if v5 { props.map(props_body).unwrap_or_default() } else { Vec::new() };
    let mut len = 2 + topic.len() + payload.len() + if qos > 0 { 2 } else { 0 };
    if v5 {
        len += varint_len(pb.len()) + pb.len();
    }
    out.push((PUBLISH << 4) | ((dup as u8) << 3) | (qos << 1) | retain as u8);
    put_varint(out, len);
    put_str(out, topic.as_bytes());
    if qos > 0 {
        out.extend_from_slice(&pid.to_be_bytes());
    }
    if v5 {
        put_varint(out, pb.len());
        out.extend_from_slice(&pb);
    }
    out.extend_from_slice(payload);
}

/// PUBACK / PUBREC / PUBREL / PUBCOMP
pub fn ack(out: &mut Vec<u8>, v5: bool, kind: u8, pid: u16, code: u8) {
    let flags = if kind == PUBREL { 2 } else { 0 };
    if v5 && code != 0 {
        frame(out, (kind << 4) | flags, &[(pid >> 8) as u8, pid as u8, code]);
    } else {
        frame(out, (kind << 4) | flags, &pid.to_be_bytes());
    }
}

pub fn suback(out: &mut Vec<u8>, v5: bool, kind: u8, pid: u16, codes: &[u8]) {
    let mut b = pid.to_be_bytes().to_vec();
    if v5 {
        b.push(0);
    }
    if kind == SUBACK || v5 {
        b.extend_from_slice(codes);
    }
    frame(out, kind << 4, &b);
}

pub fn pingresp(out: &mut Vec<u8>) {
    out.extend_from_slice(&[PINGRESP << 4, 0]);
}

pub fn disconnect(out: &mut Vec<u8>, code: u8, reason: Option<&str>) {
    let mut b = vec![code];
    let p = Props { reason: reason.map(String::from), ..Props::default() };
    put_props(&mut b, &p);
    frame(out, DISCONNECT << 4, &b);
}

// ===================================================================
// topics
// ===================================================================

/// A topic name a client may publish to (no wildcards, not empty).
pub fn valid_topic(t: &str) -> bool {
    !t.is_empty() && t.len() <= 65535 && !t.contains(['+', '#', '\0'])
}

/// A subscription filter: `+` and `#` only as whole levels, `#` last.
pub fn valid_filter(f: &str) -> bool {
    if f.is_empty() || f.contains('\0') {
        return false;
    }
    let levels: Vec<&str> = f.split('/').collect();
    for (i, l) in levels.iter().enumerate() {
        if l.contains('#') && (*l != "#" || i != levels.len() - 1) {
            return false;
        }
        if l.contains('+') && *l != "+" {
            return false;
        }
    }
    true
}

/// Whether `topic` matches `filter` (topics starting with `$` are not matched
/// by a wildcard in the first level).
pub fn matches(filter: &str, topic: &str) -> bool {
    if topic.starts_with('$') && (filter.starts_with('+') || filter.starts_with('#')) {
        return false;
    }
    let mut f = filter.split('/');
    let mut t = topic.split('/');
    loop {
        match (f.next(), t.next()) {
            (Some("#"), _) => return true,
            (Some("+"), Some(_)) => {}
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// Whether every topic matched by `filter` is also matched by `pattern`
/// (an ACL rule allowing `pattern` allows subscribing to `filter`).
pub fn covers(pattern: &str, filter: &str) -> bool {
    let mut p = pattern.split('/');
    let mut f = filter.split('/');
    loop {
        match (p.next(), f.next()) {
            (Some("#"), _) => return true,
            (Some("+"), Some(x)) if x != "#" => {}
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// `$share/<group>/<filter>` → (group, filter)
pub fn split_shared(f: &str) -> Result<(Option<String>, String), ()> {
    match f.strip_prefix("$share/") {
        None => Ok((None, f.to_string())),
        Some(rest) => match rest.split_once('/') {
            Some((g, real)) if !g.is_empty() && !g.contains(['+', '#']) && valid_filter(real) => Ok((Some(g.to_string()), real.to_string())),
            _ => Err(()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topic_matching() {
        assert!(matches("a/+/c", "a/b/c"));
        assert!(matches("a/#", "a"));
        assert!(matches("a/#", "a/b/c"));
        assert!(matches("#", "x/y"));
        assert!(!matches("#", "$SYS/x"));
        assert!(matches("$SYS/#", "$SYS/x"));
        assert!(!matches("a/+", "a/b/c"));
        assert!(matches("+/+", "/x"));
        assert!(!matches("a/b", "a/b/c"));
        assert!(valid_filter("a/+/#"));
        assert!(!valid_filter("a/#/b"));
        assert!(!valid_filter("a/b+"));
        assert!(!valid_topic("a/+"));
        assert!(covers("sensors/#", "sensors/+/t"));
        assert!(covers("sensors/+", "sensors/x"));
        assert!(!covers("sensors/+", "sensors/#"));
        assert!(!covers("sensors/x", "sensors/+"));
        assert_eq!(split_shared("$share/g/a/#"), Ok((Some("g".into()), "a/#".into())));
        assert!(split_shared("$share/g").is_err());
    }

    #[test]
    fn publish_round_trip() {
        let props = Props { content_type: Some("text/plain".into()), user: vec![("k".into(), "v".into())], ..Props::default() };
        for v5 in [false, true] {
            let mut out = Vec::new();
            publish(&mut out, v5, "a/b", b"hello", 1, true, false, 7, Some(&props));
            let n = frame_len(&out, 1 << 20).unwrap().unwrap();
            assert_eq!(n, out.len());
            match parse(&out, if v5 { 5 } else { 4 }).unwrap() {
                Packet::Publish(p) => {
                    assert_eq!((p.topic.as_str(), p.payload.as_slice(), p.qos, p.retain, p.pid), ("a/b", &b"hello"[..], 1, true, 7));
                    assert_eq!(p.props.content_type.is_some(), v5);
                }
                other => panic!("{:?}", other),
            }
        }
    }

    #[test]
    fn connect_parsing() {
        // MQTT 3.1.1, clean, keep-alive 60, id "c1", user "u", password "p", will "w"/"bye" qos 1
        let mut body = Vec::new();
        put_str(&mut body, b"MQTT");
        body.push(4);
        body.push(0x80 | 0x40 | 0x08 | 0x04 | 0x02);
        body.extend_from_slice(&60u16.to_be_bytes());
        put_str(&mut body, b"c1");
        put_str(&mut body, b"w");
        put_str(&mut body, b"bye");
        put_str(&mut body, b"u");
        put_str(&mut body, b"p");
        let mut pkt = Vec::new();
        frame(&mut pkt, CONNECT << 4, &body);
        match parse(&pkt, 0).unwrap() {
            Packet::Connect(c) => {
                assert_eq!(c.client_id, "c1");
                assert_eq!(c.username.as_deref(), Some("u"));
                assert_eq!(c.password.as_deref(), Some(&b"p"[..]));
                let w = c.will.unwrap();
                assert_eq!((w.topic.as_str(), w.qos), ("w", 1));
                assert!(c.clean);
            }
            other => panic!("{:?}", other),
        }
        assert!(frame_len(&[0x30, 0x80], 100).unwrap().is_none());
        assert!(frame_len(&[0x30, 0xff, 0xff, 0x7f], 100).is_err());
    }
}
