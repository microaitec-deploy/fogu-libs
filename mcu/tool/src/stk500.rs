//! STK500 version 1: the protocol of the Arduino bootloaders (Optiboot on the
//! Uno and new Nanos, ATmegaBOOT on old Nanos), as `avrdude -c arduino` uses it.
//!
//! Every command ends with CRC_EOP (0x20, a fixed byte, not a CRC); the
//! bootloader answers INSYNC (0x14), the reply bytes, then OK (0x10).
//! Addresses are **word** addresses (byte address / 2), little-endian; page
//! sizes are big-endian. The bootloader runs for about a second after a reset,
//! which the host triggers by pulsing DTR (the board's auto-reset capacitor).

use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

pub const CRC_EOP: u8 = 0x20;
pub const INSYNC: u8 = 0x14;
pub const OK: u8 = 0x10;
pub const NOSYNC: u8 = 0x15;

pub const GET_SYNC: u8 = 0x30;
pub const GET_PARAMETER: u8 = 0x41;
pub const ENTER_PROGMODE: u8 = 0x50;
pub const LEAVE_PROGMODE: u8 = 0x51;
pub const LOAD_ADDRESS: u8 = 0x55;
pub const PROG_PAGE: u8 = 0x64;
pub const READ_PAGE: u8 = 0x74;
pub const READ_SIGN: u8 = 0x75;

pub const PARM_SW_MAJOR: u8 = 0x81;
pub const PARM_SW_MINOR: u8 = 0x82;

/// ATmega328P device signature.
pub const SIG_ATMEGA328P: [u8; 3] = [0x1E, 0x95, 0x0F];
/// Flash page size of the ATmega328P, in bytes.
pub const PAGE_SIZE: usize = 128;

pub fn load_address_frame(byte_addr: u32) -> [u8; 4] {
    let w = (byte_addr / 2) as u16;
    [LOAD_ADDRESS, w as u8, (w >> 8) as u8, CRC_EOP]
}

pub fn prog_page_frame(data: &[u8]) -> Vec<u8> {
    let n = data.len() as u16;
    let mut v = vec![PROG_PAGE, (n >> 8) as u8, n as u8, b'F'];
    v.extend_from_slice(data);
    v.push(CRC_EOP);
    v
}

pub fn read_page_frame(len: usize) -> [u8; 5] {
    let n = len as u16;
    [READ_PAGE, (n >> 8) as u8, n as u8, b'F', CRC_EOP]
}

fn err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

pub struct Programmer<P: Read + Write> {
    port: P,
    pub timeout: Duration,
}

impl<P: Read + Write> Programmer<P> {
    pub fn new(port: P) -> Self {
        Programmer { port, timeout: Duration::from_millis(500) }
    }

    #[allow(dead_code)]
    pub fn into_inner(self) -> P {
        self.port
    }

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

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.port.write_all(bytes)?;
        self.port.flush()
    }

    /// Sends a frame and reads INSYNC, `n` reply bytes, OK.
    fn transact(&mut self, frame: &[u8], n: usize, what: &str) -> io::Result<Vec<u8>> {
        self.send(frame)?;
        let t = self.timeout;
        match self.read_byte(t)? {
            Some(INSYNC) => {}
            Some(NOSYNC) => return Err(err(format!("{}: the bootloader lost sync", what))),
            Some(b) => return Err(err(format!("{}: unexpected byte 0x{:02X}", what, b))),
            None => return Err(err(format!("{}: no answer (timeout)", what))),
        }
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            match self.read_byte(t)? {
                Some(b) => out.push(b),
                None => return Err(err(format!("{}: timeout after {} of {} bytes", what, out.len(), n))),
            }
        }
        match self.read_byte(t)? {
            Some(OK) => Ok(out),
            Some(b) => Err(err(format!("{}: expected OK (0x10), got 0x{:02X}", what, b))),
            None => Err(err(format!("{}: no OK (timeout)", what))),
        }
    }

    /// GET_SYNC until the bootloader answers INSYNC OK. Stray bytes (the old
    /// program printing, or answers to earlier attempts) are skipped.
    pub fn sync(&mut self, attempts: u32) -> io::Result<()> {
        for _ in 0..attempts {
            self.send(&[GET_SYNC, CRC_EOP])?;
            let deadline = Instant::now() + Duration::from_millis(200);
            let mut prev = 0u8;
            while let Some(left) = deadline.checked_duration_since(Instant::now()) {
                match self.read_byte(left)? {
                    Some(OK) if prev == INSYNC => {
                        // swallow the answers to earlier attempts still on the line
                        while self.read_byte(Duration::from_millis(50))?.is_some() {}
                        return Ok(());
                    }
                    Some(b) => prev = b,
                    None => break,
                }
            }
        }
        Err(err("no answer from the Arduino bootloader"))
    }

    /// Bootloader software version (major, minor).
    pub fn version(&mut self) -> io::Result<(u8, u8)> {
        let major = self.transact(&[GET_PARAMETER, PARM_SW_MAJOR, CRC_EOP], 1, "Get parameter")?[0];
        let minor = self.transact(&[GET_PARAMETER, PARM_SW_MINOR, CRC_EOP], 1, "Get parameter")?[0];
        Ok((major, minor))
    }

    pub fn signature(&mut self) -> io::Result<[u8; 3]> {
        let s = self.transact(&[READ_SIGN, CRC_EOP], 3, "Read signature")?;
        Ok([s[0], s[1], s[2]])
    }

    pub fn enter(&mut self) -> io::Result<()> {
        self.transact(&[ENTER_PROGMODE, CRC_EOP], 0, "Enter programming mode").map(|_| ())
    }

    /// Leaving programming mode makes Optiboot start the program.
    pub fn leave(&mut self) -> io::Result<()> {
        self.transact(&[LEAVE_PROGMODE, CRC_EOP], 0, "Leave programming mode").map(|_| ())
    }

    /// Writes one flash page (`data` at most one page, `addr` page-aligned).
    pub fn write_page(&mut self, addr: u32, data: &[u8]) -> io::Result<()> {
        self.transact(&load_address_frame(addr), 0, "Load address")?;
        // erasing + writing a page takes about 4.5 ms; give it time
        let t = self.timeout;
        self.timeout = t.max(Duration::from_millis(1000));
        let r = self.transact(&prog_page_frame(data), 0, "Program page");
        self.timeout = t;
        r.map(|_| ())
    }

    pub fn read_page(&mut self, addr: u32, len: usize) -> io::Result<Vec<u8>> {
        self.transact(&load_address_frame(addr), 0, "Load address")?;
        self.transact(&read_page_frame(len), len, "Read page")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::an3155::tests::Mock;

    fn prog(answers: &[u8]) -> Programmer<Mock> {
        let mut p = Programmer::new(Mock { rx: answers.iter().copied().collect(), tx: vec![] });
        p.timeout = Duration::from_millis(20);
        p
    }

    #[test]
    fn frames() {
        // byte address 0x0100 = word address 0x0080, little-endian
        assert_eq!(load_address_frame(0x0100), [0x55, 0x80, 0x00, 0x20]);
        assert_eq!(load_address_frame(0x7E00), [0x55, 0x00, 0x3F, 0x20]);
        let f = prog_page_frame(&[1, 2, 3]);
        assert_eq!(f, vec![0x64, 0x00, 0x03, b'F', 1, 2, 3, 0x20]);
        assert_eq!(prog_page_frame(&[0; 128])[1..3], [0x00, 0x80]);
        assert_eq!(read_page_frame(128), [0x74, 0x00, 0x80, b'F', 0x20]);
    }

    #[test]
    fn sync_skips_noise() {
        // the old program's output is still arriving when the bootloader answers
        let mut p = prog(b"tick 1\r\n\x14\x10");
        p.sync(3).unwrap();
        assert_eq!(p.into_inner().tx, vec![GET_SYNC, CRC_EOP]);
    }

    #[test]
    fn signature() {
        let mut p = prog(&[0x14, 0x1E, 0x95, 0x0F, 0x10]);
        assert_eq!(p.signature().unwrap(), SIG_ATMEGA328P);
        assert_eq!(p.into_inner().tx, vec![READ_SIGN, CRC_EOP]);
    }

    #[test]
    fn sync_gives_up() {
        let mut p = prog(&[]);
        assert!(p.sync(2).is_err());
        assert_eq!(p.into_inner().tx, vec![0x30, 0x20, 0x30, 0x20]);
    }

    #[test]
    fn write_and_read_page() {
        let data: Vec<u8> = (0..128).collect();
        let mut answers = vec![0x14, 0x10, 0x14, 0x10]; // load address, program page
        answers.extend([0x14, 0x10, 0x14]); // load address, read page
        answers.extend(&data);
        answers.push(0x10);
        let mut p = prog(&answers);
        p.write_page(0x80, &data).unwrap();
        assert_eq!(p.read_page(0x80, 128).unwrap(), data);
        let tx = p.into_inner().tx;
        assert_eq!(&tx[..4], &[0x55, 0x40, 0x00, 0x20]);
        assert_eq!(&tx[4..8], &[0x64, 0x00, 0x80, b'F']);
        assert_eq!(tx[8 + 128], 0x20);
        assert_eq!(&tx[9 + 128..], &[0x55, 0x40, 0x00, 0x20, 0x74, 0x00, 0x80, b'F', 0x20]);
    }

    #[test]
    fn version_enter_leave() {
        let mut p = prog(&[0x14, 8, 0x10, 0x14, 3, 0x10, 0x14, 0x10, 0x14, 0x10]);
        assert_eq!(p.version().unwrap(), (8, 3));
        p.enter().unwrap();
        p.leave().unwrap();
        let tx = p.into_inner().tx;
        assert_eq!(tx, vec![0x41, 0x81, 0x20, 0x41, 0x82, 0x20, 0x50, 0x20, 0x51, 0x20]);
    }

    #[test]
    fn errors() {
        assert!(prog(&[0x15]).enter().unwrap_err().to_string().contains("lost sync"));
        assert!(prog(&[0x14, 0x11]).enter().unwrap_err().to_string().contains("expected OK"));
        assert!(prog(&[]).enter().unwrap_err().to_string().contains("no answer"));
    }
}
