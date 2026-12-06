//! STM32 system-bootloader protocol over a USART (ST application note AN3155).
//!
//! The port must be 8E1 (8 data bits, even parity, 1 stop bit). Every command
//! is `[cmd, !cmd]`; the bootloader answers ACK (0x79) or NACK (0x1F).
//! Addresses are sent big-endian followed by the XOR of their 4 bytes.

use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

pub const ACK: u8 = 0x79;
pub const NACK: u8 = 0x1F;
pub const SYNC: u8 = 0x7F;

pub const CMD_GET: u8 = 0x00;
pub const CMD_GET_ID: u8 = 0x02;
pub const CMD_READ: u8 = 0x11;
pub const CMD_GO: u8 = 0x21;
pub const CMD_WRITE: u8 = 0x31;
pub const CMD_ERASE: u8 = 0x43;
pub const CMD_EXT_ERASE: u8 = 0x44;
pub const CMD_WRITE_UNPROTECT: u8 = 0x73;
pub const CMD_READOUT_UNPROTECT: u8 = 0x92;

/// XOR of all bytes (the AN3155 checksum).
pub fn xor(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |a, b| a ^ b)
}

/// `[cmd, cmd ^ 0xFF]`.
pub fn command_frame(cmd: u8) -> [u8; 2] {
    [cmd, cmd ^ 0xFF]
}

/// Big-endian address followed by its XOR checksum.
pub fn address_frame(addr: u32) -> [u8; 5] {
    let b = addr.to_be_bytes();
    [b[0], b[1], b[2], b[3], xor(&b)]
}

/// Write Memory payload: `N-1`, the data (1..=256 bytes), XOR of all of it.
pub fn write_frame(data: &[u8]) -> Vec<u8> {
    assert!(!data.is_empty() && data.len() <= 256);
    let mut v = Vec::with_capacity(data.len() + 2);
    v.push((data.len() - 1) as u8);
    v.extend_from_slice(data);
    v.push(xor(&v));
    v
}

/// Erase (0x43) payload for a page list: `N-1`, pages, XOR.
pub fn erase_frame(pages: &[u16]) -> Vec<u8> {
    assert!(!pages.is_empty() && pages.len() <= 255);
    let mut v = vec![(pages.len() - 1) as u8];
    v.extend(pages.iter().map(|&p| p as u8));
    v.push(xor(&v));
    v
}

/// Extended Erase (0x44) payload: 16-bit `N-1`, 16-bit pages, XOR.
pub fn ext_erase_frame(pages: &[u16]) -> Vec<u8> {
    assert!(!pages.is_empty() && pages.len() <= 0xFFF0);
    let mut v = ((pages.len() - 1) as u16).to_be_bytes().to_vec();
    for p in pages {
        v.extend_from_slice(&p.to_be_bytes());
    }
    v.push(xor(&v));
    v
}

#[derive(Debug, Clone, Default)]
pub struct BootInfo {
    /// Bootloader version, e.g. 0x31 = v3.1.
    pub version: u8,
    pub commands: Vec<u8>,
}

impl BootInfo {
    pub fn version_str(&self) -> String {
        format!("{}.{}", self.version >> 4, self.version & 0xF)
    }
    pub fn has(&self, cmd: u8) -> bool {
        self.commands.contains(&cmd)
    }
}

pub struct Bootloader<P: Read + Write> {
    port: P,
    /// How long to wait for an answer to an ordinary command.
    pub timeout: Duration,
}

fn err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

impl<P: Read + Write> Bootloader<P> {
    pub fn new(port: P) -> Self {
        Bootloader { port, timeout: Duration::from_secs(1) }
    }

    #[allow(dead_code)]
    pub fn into_inner(self) -> P {
        self.port
    }

    /// One byte, or `None` after `timeout`. The port's own read timeout
    /// should be short (tens of ms); this loops until the deadline.
    fn read_byte(&mut self, timeout: Duration) -> io::Result<Option<u8>> {
        let deadline = Instant::now() + timeout;
        let mut b = [0u8; 1];
        loop {
            match self.port.read(&mut b) {
                Ok(1) => return Ok(Some(b[0])),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::TimedOut || e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
        }
    }

    fn read_exact_t(&mut self, n: usize, timeout: Duration) -> io::Result<Vec<u8>> {
        let mut v = Vec::with_capacity(n);
        while v.len() < n {
            match self.read_byte(timeout)? {
                Some(b) => v.push(b),
                None => return Err(err(format!("timeout: got {} of {} bytes", v.len(), n))),
            }
        }
        Ok(v)
    }

    fn wait_ack(&mut self, what: &str, timeout: Duration) -> io::Result<()> {
        match self.read_byte(timeout)? {
            Some(ACK) => Ok(()),
            Some(NACK) => Err(err(format!("{}: NACK from the bootloader", what))),
            Some(b) => Err(err(format!("{}: unexpected byte 0x{:02X}", what, b))),
            None => Err(err(format!("{}: no answer (timeout)", what))),
        }
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.port.write_all(bytes)?;
        self.port.flush()
    }

    fn command(&mut self, cmd: u8, what: &str) -> io::Result<()> {
        self.send(&command_frame(cmd))?;
        let t = self.timeout;
        self.wait_ack(what, t)
    }

    /// Sends 0x7F so the bootloader measures the baud rate. Tries `attempts`
    /// times, waiting `wait` for each answer. A NACK also means "already
    /// synchronised" (the 0x7F was taken as a command byte).
    pub fn sync(&mut self, attempts: u32, wait: Duration) -> io::Result<()> {
        for _ in 0..attempts {
            self.send(&[SYNC])?;
            // other bytes (a running program printing on the same line) are ignored
            let deadline = Instant::now() + wait;
            while let Some(left) = deadline.checked_duration_since(Instant::now()) {
                match self.read_byte(left)? {
                    Some(ACK) | Some(NACK) => return Ok(()),
                    Some(_) => {}
                    None => break,
                }
            }
        }
        Err(err(
            "no answer from the STM32 bootloader (is BOOT0 = 1 and was the board reset? right port? TX/RX crossed?)",
        ))
    }

    /// Get (0x00): bootloader version and supported commands.
    pub fn get(&mut self) -> io::Result<BootInfo> {
        self.command(CMD_GET, "Get")?;
        let t = self.timeout;
        let n = self.read_exact_t(1, t)?[0] as usize;
        let rest = self.read_exact_t(n + 1, t)?;
        self.wait_ack("Get (end)", t)?;
        Ok(BootInfo { version: rest[0], commands: rest[1..].to_vec() })
    }

    /// Get ID (0x02): the product ID (e.g. 0x433 for an STM32F401xE).
    pub fn get_id(&mut self) -> io::Result<u16> {
        self.command(CMD_GET_ID, "Get ID")?;
        let t = self.timeout;
        let n = self.read_exact_t(1, t)?[0] as usize;
        let id = self.read_exact_t(n + 1, t)?;
        self.wait_ack("Get ID (end)", t)?;
        if id.len() < 2 {
            return Err(err("Get ID: short answer"));
        }
        Ok(u16::from_be_bytes([id[0], id[1]]))
    }

    /// Read Memory (0x11): up to 256 bytes.
    pub fn read_memory(&mut self, addr: u32, len: usize) -> io::Result<Vec<u8>> {
        assert!(len > 0 && len <= 256);
        self.command(CMD_READ, "Read Memory (read protection active?)")?;
        self.send(&address_frame(addr))?;
        let t = self.timeout;
        self.wait_ack("Read Memory (address)", t)?;
        let n = (len - 1) as u8;
        self.send(&[n, n ^ 0xFF])?;
        self.wait_ack("Read Memory (length)", t)?;
        self.read_exact_t(len, t)
    }

    /// Write Memory (0x31): up to 256 bytes (padded with 0xFF to a multiple of 4).
    pub fn write_memory(&mut self, addr: u32, data: &[u8]) -> io::Result<()> {
        let mut buf = data.to_vec();
        while buf.len() % 4 != 0 {
            buf.push(0xFF);
        }
        self.command(CMD_WRITE, "Write Memory (read protection active?)")?;
        self.send(&address_frame(addr))?;
        let t = self.timeout;
        self.wait_ack("Write Memory (address)", t)?;
        self.send(&write_frame(&buf))?;
        self.wait_ack(&format!("Write Memory at 0x{:08X}", addr), Duration::from_secs(2))
    }

    /// Erases the given pages/sectors with Erase (0x43) or Extended Erase (0x44).
    pub fn erase(&mut self, extended: bool, pages: &[u16]) -> io::Result<()> {
        if pages.is_empty() {
            return Ok(());
        }
        // a 128 KB F4 sector takes up to ~2 s to erase
        let wait = Duration::from_secs(5 + 3 * pages.len() as u64);
        if extended {
            self.command(CMD_EXT_ERASE, "Extended Erase")?;
            self.send(&ext_erase_frame(pages))?;
        } else {
            self.command(CMD_ERASE, "Erase")?;
            self.send(&erase_frame(pages))?;
        }
        self.wait_ack("Erase", wait)
    }

    /// Erases the whole user flash.
    pub fn mass_erase(&mut self, extended: bool) -> io::Result<()> {
        if extended {
            self.command(CMD_EXT_ERASE, "Extended Erase")?;
            self.send(&[0xFF, 0xFF, 0x00])?;
        } else {
            self.command(CMD_ERASE, "Erase")?;
            self.send(&[0xFF, 0x00])?;
        }
        self.wait_ack("Mass erase", Duration::from_secs(40))
    }

    /// Readout Unprotect (0x92): removes read protection (level 1 → 0). The
    /// chip erases its whole flash first (that is what makes it safe) and then
    /// resets: sync again afterwards.
    pub fn readout_unprotect(&mut self) -> io::Result<()> {
        self.command(CMD_READOUT_UNPROTECT, "Readout Unprotect")?;
        self.wait_ack("Readout Unprotect (mass erase)", Duration::from_secs(40))
    }

    /// Write Unprotect (0x73): clears the write protection of every flash
    /// page/sector; the chip then resets: sync again afterwards.
    pub fn write_unprotect(&mut self) -> io::Result<()> {
        self.command(CMD_WRITE_UNPROTECT, "Write Unprotect")?;
        self.wait_ack("Write Unprotect", Duration::from_secs(5))
    }

    /// Go (0x21): jump to the program whose vector table is at `addr`.
    pub fn go(&mut self, addr: u32) -> io::Result<()> {
        self.command(CMD_GO, "Go")?;
        self.send(&address_frame(addr))?;
        let t = self.timeout;
        self.wait_ack("Go (address)", t)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Scripted port: answers are queued; everything written is recorded.
    #[derive(Default)]
    pub struct Mock {
        pub rx: VecDeque<u8>,
        pub tx: Vec<u8>,
    }
    impl Read for Mock {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.rx.pop_front() {
                Some(b) => {
                    buf[0] = b;
                    Ok(1)
                }
                None => Err(io::Error::new(io::ErrorKind::TimedOut, "t")),
            }
        }
    }
    impl Write for Mock {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.tx.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn bl(answers: &[u8]) -> Bootloader<Mock> {
        let mut b = Bootloader::new(Mock { rx: answers.iter().copied().collect(), tx: vec![] });
        b.timeout = Duration::from_millis(20);
        b
    }

    #[test]
    fn frames() {
        assert_eq!(command_frame(CMD_GET), [0x00, 0xFF]);
        assert_eq!(command_frame(CMD_GET_ID), [0x02, 0xFD]);
        assert_eq!(command_frame(CMD_READ), [0x11, 0xEE]);
        assert_eq!(command_frame(CMD_GO), [0x21, 0xDE]);
        assert_eq!(command_frame(CMD_WRITE), [0x31, 0xCE]);
        assert_eq!(command_frame(CMD_ERASE), [0x43, 0xBC]);
        assert_eq!(command_frame(CMD_EXT_ERASE), [0x44, 0xBB]);
        assert_eq!(address_frame(0x0800_0000), [0x08, 0x00, 0x00, 0x00, 0x08]);
        assert_eq!(address_frame(0x1FFF_7A22), [0x1F, 0xFF, 0x7A, 0x22, 0x1F ^ 0xFF ^ 0x7A ^ 0x22]);
        assert_eq!(write_frame(&[1, 2, 3, 4]), vec![3, 1, 2, 3, 4, 3 ^ 1 ^ 2 ^ 3 ^ 4]);
        assert_eq!(erase_frame(&[0, 1, 2]), vec![2, 0, 1, 2, 2 ^ 1 ^ 2]);
        assert_eq!(ext_erase_frame(&[0, 1]), vec![0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00]);
        assert_eq!(write_frame(&[0xAB; 256])[0], 0xFF);
    }

    #[test]
    fn sync_and_get_id() {
        let mut b = bl(&[ACK, ACK, 0x01, 0x04, 0x33, ACK]);
        b.sync(3, Duration::from_millis(20)).unwrap();
        assert_eq!(b.get_id().unwrap(), 0x433);
        assert_eq!(b.into_inner().tx, vec![SYNC, 0x02, 0xFD]);
    }

    #[test]
    fn sync_gives_up() {
        let mut b = bl(&[]);
        assert!(b.sync(3, Duration::from_millis(10)).is_err());
        assert_eq!(b.into_inner().tx, vec![SYNC, SYNC, SYNC]);
    }

    #[test]
    fn sync_skips_noise() {
        let mut b = bl(b"tick 1\r\n");
        b.port.rx.push_back(ACK);
        b.sync(1, Duration::from_millis(50)).unwrap();
        assert_eq!(b.into_inner().tx, vec![SYNC]);
    }

    #[test]
    fn get_commands() {
        let mut b = bl(&[ACK, 11, 0x31, 0x00, 0x01, 0x02, 0x11, 0x21, 0x31, 0x44, 0x63, 0x73, 0x82, 0x92, ACK]);
        let info = b.get().unwrap();
        assert_eq!(info.version_str(), "3.1");
        assert!(info.has(CMD_EXT_ERASE) && !info.has(CMD_ERASE));
    }

    #[test]
    fn write_and_read() {
        let mut b = bl(&[ACK, ACK, ACK]);
        b.write_memory(0x0800_0000, &[1, 2, 3, 4, 5]).unwrap();
        let tx = b.into_inner().tx;
        let mut want = vec![0x31, 0xCE, 0x08, 0, 0, 0, 0x08];
        want.extend(write_frame(&[1, 2, 3, 4, 5, 0xFF, 0xFF, 0xFF]));
        assert_eq!(tx, want);

        let mut b = bl(&[ACK, ACK, ACK, 0xDE, 0xAD]);
        assert_eq!(b.read_memory(0x1FFF_F7E0, 2).unwrap(), vec![0xDE, 0xAD]);
        assert_eq!(b.into_inner().tx, vec![0x11, 0xEE, 0x1F, 0xFF, 0xF7, 0xE0, 0x1F ^ 0xFF ^ 0xF7 ^ 0xE0, 0x01, 0xFE]);
    }

    #[test]
    fn nack_is_an_error() {
        let mut b = bl(&[NACK]);
        let e = b.read_memory(0x0800_0000, 4).unwrap_err();
        assert!(e.to_string().contains("NACK"));
    }

    #[test]
    fn unprotect_commands() {
        let mut b = bl(&[ACK, ACK]);
        b.readout_unprotect().unwrap();
        assert_eq!(b.into_inner().tx, vec![0x92, 0x6D]);
        let mut b = bl(&[ACK, ACK]);
        b.write_unprotect().unwrap();
        assert_eq!(b.into_inner().tx, vec![0x73, 0x8C]);
        let mut b = bl(&[NACK]);
        assert!(b.readout_unprotect().unwrap_err().to_string().contains("NACK"));
    }

    #[test]
    fn erase_and_go() {
        let mut b = bl(&[ACK, ACK]);
        b.erase(true, &[0, 1]).unwrap();
        assert_eq!(b.into_inner().tx, vec![0x44, 0xBB, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00]);
        let mut b = bl(&[ACK, ACK]);
        b.mass_erase(false).unwrap();
        assert_eq!(b.into_inner().tx, vec![0x43, 0xBC, 0xFF, 0x00]);
        let mut b = bl(&[ACK, ACK]);
        b.go(0x0800_0000).unwrap();
        assert_eq!(b.into_inner().tx, vec![0x21, 0xDE, 0x08, 0, 0, 0, 0x08]);
    }
}
