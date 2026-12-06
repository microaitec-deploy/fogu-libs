
// ==== Zigbee through a Digi XBee module (runtime/zigbee.rs) ========================
// `mcu.zigbee.xbee({ tx, rx, baud, … })`: an XBee (Series 2 / 3, Zigbee or
// 802.15.4 firmware) on a second UART, in API mode (ATAP 1: escape-free
// frames 7E len type … checksum). Transmit Request (0x10), Receive Packet
// (0x90 — also 0x80 / 0x81 of the 802.15.4 firmware), AT commands (0x08 /
// 0x88) and Transmit Status (0x8B). The module must be set to API mode once
// (ATAP 1, with XCTU or `+++` / `ATAP1` / `ATWR`); `at("AP")` tells.

#[derive(Clone, Copy)]
pub struct Zigbee {
    port: UartPort,
    /// The 64-bit address of the last packet's sender.
    from: [u8; 8],
    from16: u16,
    rssi: u8,
    frame_id: u8,
    /// A receive packet that came while waiting for another frame.
    pending: Option<Bytes>,
    last_ok: bool,
}

const BROADCAST: [u8; 8] = [0, 0, 0, 0, 0, 0, 0xFF, 0xFF];

impl Zigbee {
    pub const NONE: Zigbee = Zigbee { port: UartPort::NONE, from: [0; 8], from16: 0xFFFE, rssi: 0, frame_id: 0, pending: None, last_ok: false };

    pub fn new(port: UartPort) -> Zigbee {
        let mut z = Zigbee { port, from: [0; 8], from16: 0xFFFE, rssi: 0, frame_id: 0, pending: None, last_ok: false };
        // drain what the module sent before
        while z.port.read() >= 0 {}
        z
    }

    fn next_id(&mut self) -> u8 {
        self.frame_id = if self.frame_id == 255 { 1 } else { self.frame_id + 1 };
        self.frame_id
    }

    /// Sends an API frame: 7E, length, `body`, checksum.
    fn send_frame(&self, body: &[u8]) {
        let mut f = Bytes::EMPTY;
        f.push_lossy(0x7E);
        f.push_lossy((body.len() >> 8) as u8);
        f.push_lossy(body.len() as u8);
        let mut sum: u8 = 0;
        for &b in body {
            f.push_lossy(b);
            sum = sum.wrapping_add(b);
        }
        f.push_lossy(0xFF - sum);
        self.port.write_bytes(f);
    }

    /// Reads one frame's body (type first) within `ms`; frames that are not
    /// `want` (0 = any) are handled (receive packets kept) and skipped.
    fn read_frame(&mut self, want: u8, ms: u32) -> Option<Bytes> {
        let t = micros_u32();
        let deadline = ms * 1000;
        let mut body = Bytes::EMPTY;
        loop {
            // the start byte
            let mut c = self.port.read();
            let _ = &body;
            while c != 0x7E {
                if c < 0 {
                    if micros_u32().wrapping_sub(t) > deadline {
                        return None;
                    }
                    poll();
                    console_poll();
                    c = self.port.read();
                    continue;
                }
                c = self.port.read();
            }
            let Some(hi) = self.read_byte(t, deadline) else { return None };
            let Some(lo) = self.read_byte(t, deadline) else { return None };
            let len = ((hi as usize) << 8) | lo as usize;
            body = Bytes::EMPTY;
            let mut sum: u8 = 0;
            let mut ok = true;
            for _ in 0..len {
                let Some(b) = self.read_byte(t, deadline) else { return None };
                sum = sum.wrapping_add(b);
                if (body.len() as usize) < BN {
                    body.push_lossy(b);
                } else {
                    ok = false; // longer than a bytes value: dropped
                }
            }
            let Some(ck) = self.read_byte(t, deadline) else { return None };
            if !ok || sum.wrapping_add(ck) != 0xFF {
                continue;
            }
            let kind = body.as_slice().first().copied().unwrap_or(0);
            if want == 0 || kind == want {
                return Some(body);
            }
            if kind == 0x90 || kind == 0x80 || kind == 0x81 {
                self.pending = Some(body); // a packet that arrived while waiting for something else
            }
        }
    }
    fn read_byte(&mut self, t: u32, deadline: u32) -> Option<u8> {
        loop {
            let c = self.port.read();
            if c >= 0 {
                return Some(c as u8);
            }
            if micros_u32().wrapping_sub(t) > deadline {
                return None;
            }
        }
    }

    /// `at("SH")`: an AT command's value (no bytes when the module does not answer or says error).
    pub fn at(&mut self, cmd: &Str) -> Bytes {
        self.at_set(cmd, Bytes::EMPTY)
    }
    /// `setAt("NI", bytes)`: sets a parameter; the answer's value (often none) — check `atOk()` for success.
    pub fn at_set(&mut self, cmd: &Str, value: Bytes) -> Bytes {
        let c = cmd.as_bytes();
        if c.len() != 2 {
            return Bytes::EMPTY;
        }
        let id = self.next_id();
        let mut body = [0u8; 4 + BN];
        body[0] = 0x08;
        body[1] = id;
        body[2] = c[0];
        body[3] = c[1];
        let n = value.len() as usize;
        body[4..4 + n].copy_from_slice(value.as_slice());
        self.send_frame(&body[..4 + n]);
        self.last_ok = false;
        match self.read_frame(0x88, 1000) {
            Some(r) if r.len() >= 5 && r.as_slice()[1] == id => {
                let d = r.as_slice();
                self.last_ok = d[4] == 0;
                if d[4] == 0 { Bytes::of(&d[5..]) } else { Bytes::EMPTY }
            }
            _ => Bytes::EMPTY,
        }
    }
    pub fn at_ok(&self) -> bool {
        self.last_ok
    }
    /// The module's 64-bit address (ATSH + ATSL), as 16 hex digits.
    pub fn address(&mut self) -> Str {
        let sh = self.at(&Str::of_lossy(b"SH"));
        let sl = self.at(&Str::of_lossy(b"SL"));
        let mut s = Str::EMPTY;
        if sh.len() == 4 && sl.len() == 4 {
            for &b in sh.as_slice().iter().chain(sl.as_slice()) {
                s.push_lossy(HEX16[(b >> 4) as usize]);
                s.push_lossy(HEX16[(b & 15) as usize]);
            }
        }
        s
    }
    /// Sends `data` to a 64-bit address given as 16 hex digits ("0013A20040XXXXXX"; "" or "FFFF" broadcasts); waits for the Transmit Status.
    pub fn send(&mut self, to: &Str, data: Bytes) -> bool {
        let mut dest = BROADCAST;
        let h = to.as_bytes();
        if h.len() == 16 {
            for i in 0..8 {
                dest[i] = (hex(h[2 * i]) << 4) | hex(h[2 * i + 1]);
            }
        } else if !h.is_empty() && h != b"FFFF" {
            return false;
        }
        self.send_to(dest, data)
    }
    pub fn broadcast(&mut self, data: Bytes) -> bool {
        self.send_to(BROADCAST, data)
    }
    /// Answers the last packet's sender.
    pub fn reply(&mut self, data: Bytes) -> bool {
        let to = self.from;
        self.send_to(to, data)
    }
    fn send_to(&mut self, dest: [u8; 8], data: Bytes) -> bool {
        let id = self.next_id();
        let mut body = [0u8; 14 + BN];
        body[0] = 0x10;
        body[1] = id;
        body[2..10].copy_from_slice(&dest);
        body[10] = 0xFF;
        body[11] = 0xFE; // 16-bit address unknown
        body[12] = 0; // broadcast radius
        body[13] = 0; // options
        let n = data.len() as usize;
        body[14..14 + n].copy_from_slice(data.as_slice());
        self.send_frame(&body[..14 + n]);
        match self.read_frame(0x8B, 3000) {
            Some(r) if r.len() >= 6 && r.as_slice()[1] == id => r.as_slice()[5] == 0, // delivery status
            Some(_) => true, // another frame id: counted as sent
            None => false,
        }
    }
    /// A packet received within `ms` (its data); `from()` tells who sent it.
    pub fn receive(&mut self, ms: i32) -> Bytes {
        let body = match self.pending.take() {
            Some(b) => Some(b),
            None => self.read_frame(0, ms.max(0) as u32).filter(|b| matches!(b.as_slice().first(), Some(0x90 | 0x80 | 0x81))),
        };
        let Some(b) = body else { return Bytes::EMPTY };
        let d = b.as_slice();
        match d[0] {
            0x90 if d.len() >= 12 => {
                self.from.copy_from_slice(&d[1..9]);
                self.from16 = ((d[9] as u16) << 8) | d[10] as u16;
                Bytes::of(&d[12..])
            }
            0x80 if d.len() >= 11 => {
                self.from.copy_from_slice(&d[1..9]);
                self.rssi = d[9];
                Bytes::of(&d[11..])
            }
            0x81 if d.len() >= 5 => {
                self.from = [0, 0, 0, 0, 0, 0, d[1], d[2]];
                self.rssi = d[3];
                Bytes::of(&d[5..])
            }
            _ => Bytes::EMPTY,
        }
    }
    /// The last packet's sender, as 16 hex digits.
    pub fn from(&self) -> Str {
        let mut s = Str::EMPTY;
        for &b in &self.from {
            s.push_lossy(HEX16[(b >> 4) as usize]);
            s.push_lossy(HEX16[(b & 15) as usize]);
        }
        s
    }
    /// The last packet's signal (802.15.4 firmware: -dBm; 0 on Zigbee firmware, which does not report it per packet).
    pub fn rssi(&self) -> i32 {
        -(self.rssi as i32)
    }
}

const HEX16: &[u8; 16] = b"0123456789ABCDEF";
fn hex(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        b'A'..=b'F' => c - b'A' + 10,
        _ => 0,
    }
}
