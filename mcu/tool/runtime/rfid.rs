
// ==== RFID / NFC readers (runtime/rfid.rs) =========================================
// `mcu.rfid.mfrc522({ cs, reset, … })`: the MFRC522 over SPI (the 13.56 MHz
// reader of the common RC522 modules); `mcu.rfid.pn532({ sda, scl })`: the
// PN532 over I2C (the Elechouse / Adafruit modules with the switch on I2C).
// Both find ISO 14443A cards (MIFARE Classic / Ultralight, NTAG) and give
// their UID; `readBlock` / `writeBlock` handle MIFARE Classic blocks after
// an authentication with key A (FF FF FF FF FF FF unless given).

const K_MFRC522: u8 = 1;
const K_PN532: u8 = 2;

#[derive(Clone, Copy)]
pub struct Rfid {
    kind: u8,
    spi: Spi,
    i2c: I2c,
    addr: u8,
    reset: Pin,
    /// The UID of the card selected last (for MIFARE authentication).
    uid: [u8; 4],
}

pub const DEFAULT_KEY: [u8; 6] = [0xFF; 6];

impl Rfid {
    pub const NONE: Rfid = Rfid { kind: 0, spi: Spi::NONE, i2c: I2c::NONE, addr: 0, reset: Pin::NONE, uid: [0; 4] };

    pub fn mfrc522(spi: Spi, reset: Pin) -> Rfid {
        let mut r = Rfid { kind: K_MFRC522, spi, i2c: I2c::NONE, addr: 0, reset, uid: [0; 4] };
        if reset.port != NO_PORT {
            reset.output();
            reset.low();
            delay_us(2000);
            reset.high();
            delay_us(50_000);
        }
        r.pcd_init();
        r
    }
    pub fn pn532(i2c: I2c, addr: i32) -> Rfid {
        let mut r = Rfid { kind: K_PN532, spi: Spi::NONE, i2c, addr: addr as u8, reset: Pin::NONE, uid: [0; 4] };
        // wake it up, then the normal mode with its default timeouts
        let _ = r.pn_command(&[0x14, 0x01, 0x14, 0x01], 2);
        r
    }

    /// The chip's version: MFRC522 0x91 / 0x92 (0x88 and 0x12 for clones), the
    /// PN532 as 0x0132 for v1.6 (IC 0x32 and the version byte); 0 when nothing answers.
    pub fn version(&mut self) -> i32 {
        match self.kind {
            K_MFRC522 => {
                let v = self.rd(0x37) as i32;
                if v == 0 || v == 0xFF { 0 } else { v }
            }
            K_PN532 => match self.pn_command(&[0x02], 4) {
                Some(b) if b.len() >= 2 => (b.as_slice()[0] as i32) << 8 | b.as_slice()[1] as i32,
                _ => 0,
            },
            _ => fail(E_UNSET, 0),
        }
    }

    /// The UID of a card in the field (4, 7 or 10 bytes), or no bytes.
    pub fn scan(&mut self) -> Bytes {
        match self.kind {
            K_MFRC522 => self.pcd_scan(),
            K_PN532 => self.pn_scan(),
            _ => fail(E_UNSET, 0),
        }
    }
    pub fn present(&mut self) -> bool {
        self.scan().len() > 0
    }

    /// Reads a 16-byte MIFARE Classic block (key A); no bytes when it fails.
    pub fn read_block(&mut self, block: i32, key: Bytes) -> Bytes {
        let k = key6(key);
        match self.kind {
            K_MFRC522 => {
                if self.uid == [0; 4] && self.pcd_scan().len() == 0 {
                    return Bytes::EMPTY;
                }
                if !self.pcd_auth(block as u8, &k) {
                    return Bytes::EMPTY;
                }
                let mut cmd = [0x30, block as u8, 0, 0];
                let crc = self.crc(&cmd[..2]);
                cmd[2] = crc[0];
                cmd[3] = crc[1];
                let r = self.transceive(&cmd, 0);
                self.pcd_stop_crypto();
                match r {
                    Some((d, n, _)) if n >= 16 => Bytes::of(&d[..16]),
                    _ => Bytes::EMPTY,
                }
            }
            K_PN532 => {
                if !self.pn_auth(block as u8, &k) {
                    return Bytes::EMPTY;
                }
                match self.pn_command(&[0x40, 1, 0x30, block as u8], 17) {
                    Some(b) if b.len() >= 17 && b.as_slice()[0] == 0 => Bytes::of(&b.as_slice()[1..17]),
                    _ => Bytes::EMPTY,
                }
            }
            _ => fail(E_UNSET, 0),
        }
    }

    /// Writes 16 bytes to a MIFARE Classic block (never a sector trailer: blocks 3, 7, 11, …).
    pub fn write_block(&mut self, block: i32, data: Bytes, key: Bytes) -> bool {
        if data.len() != 16 || block % 4 == 3 || block == 0 {
            return false;
        }
        let k = key6(key);
        match self.kind {
            K_MFRC522 => {
                if self.uid == [0; 4] && self.pcd_scan().len() == 0 {
                    return false;
                }
                if !self.pcd_auth(block as u8, &k) {
                    return false;
                }
                let mut cmd = [0xA0, block as u8, 0, 0];
                let crc = self.crc(&cmd[..2]);
                cmd[2] = crc[0];
                cmd[3] = crc[1];
                let ok = match self.transceive(&cmd, 0) {
                    Some((d, _, bits)) if bits == 4 && d[0] & 0x0F == 0x0A => {
                        let mut buf = [0u8; 18];
                        buf[..16].copy_from_slice(data.as_slice());
                        let crc = self.crc(&buf[..16]);
                        buf[16] = crc[0];
                        buf[17] = crc[1];
                        matches!(self.transceive(&buf, 0), Some((d, _, bits)) if bits == 4 && d[0] & 0x0F == 0x0A)
                    }
                    _ => false,
                };
                self.pcd_stop_crypto();
                ok
            }
            K_PN532 => {
                if !self.pn_auth(block as u8, &k) {
                    return false;
                }
                let mut cmd = [0u8; 20];
                cmd[0] = 0x40;
                cmd[1] = 1;
                cmd[2] = 0xA0;
                cmd[3] = block as u8;
                cmd[4..20].copy_from_slice(data.as_slice());
                matches!(self.pn_command(&cmd, 1), Some(b) if b.len() >= 1 && b.as_slice()[0] == 0)
            }
            _ => fail(E_UNSET, 0),
        }
    }

    /// Puts the selected card to sleep until it leaves the field and comes back.
    pub fn halt(&mut self) {
        if self.kind == K_MFRC522 {
            let mut cmd = [0x50, 0x00, 0, 0];
            let crc = self.crc(&cmd[..2]);
            cmd[2] = crc[0];
            cmd[3] = crc[1];
            let _ = self.transceive(&cmd, 0);
            self.pcd_stop_crypto();
        } else if self.kind == K_PN532 {
            let _ = self.pn_command(&[0x44, 1], 1); // InRelease
        }
        self.uid = [0; 4];
    }

    // ---- MFRC522 -------------------------------------------------------------------

    fn rd(&self, reg: u8) -> u8 {
        let b = self.spi.transfer(Bytes::of(&[0x80 | (reg << 1), 0]));
        b.as_slice().get(1).copied().unwrap_or(0)
    }
    fn wr(&self, reg: u8, v: u8) {
        let _ = self.spi.transfer(Bytes::of(&[(reg << 1) & 0x7E, v]));
    }
    fn set_bits(&self, reg: u8, m: u8) {
        let v = self.rd(reg);
        self.wr(reg, v | m);
    }
    fn clr_bits(&self, reg: u8, m: u8) {
        let v = self.rd(reg);
        self.wr(reg, v & !m);
    }
    fn pcd_init(&mut self) {
        self.wr(0x01, 0x0F); // CommandReg: soft reset
        delay_us(50_000);
        self.wr(0x2A, 0x8D); // TModeReg: auto start, prescaler high bits
        self.wr(0x2B, 0x3E); // TPrescalerReg: ~40 kHz timer
        self.wr(0x2D, 30); // TReloadReg: 25 ms
        self.wr(0x2C, 0);
        self.wr(0x15, 0x40); // TxASKReg: 100 % ASK
        self.wr(0x11, 0x3D); // ModeReg: CRC preset 0x6363
        self.set_bits(0x14, 0x03); // TxControlReg: antenna on
    }
    fn crc(&self, data: &[u8]) -> [u8; 2] {
        self.wr(0x01, 0x00); // idle
        self.wr(0x05, 0x04); // DivIrqReg: clear CRCIRq
        self.wr(0x0A, 0x80); // flush the FIFO
        for &b in data {
            self.wr(0x09, b);
        }
        self.wr(0x01, 0x03); // CalcCRC
        let t = micros_u32();
        while self.rd(0x05) & 0x04 == 0 {
            if micros_u32().wrapping_sub(t) > 90_000 {
                break;
            }
        }
        self.wr(0x01, 0x00);
        [self.rd(0x22), self.rd(0x21)]
    }
    /// Sends `data` (`tx_bits` valid bits in the last byte, 0 = all) and returns
    /// (the answer, its length, the valid bits of its last byte).
    fn transceive(&self, data: &[u8], tx_bits: u8) -> Option<([u8; 18], usize, u8)> {
        self.wr(0x01, 0x00);
        self.wr(0x04, 0x7F); // ComIrqReg: clear
        self.wr(0x0A, 0x80); // FIFOLevelReg: flush
        for &b in data {
            self.wr(0x09, b);
        }
        self.wr(0x0D, tx_bits & 0x07); // BitFramingReg
        self.wr(0x01, 0x0C); // Transceive
        self.set_bits(0x0D, 0x80); // StartSend
        let t = micros_u32();
        loop {
            let irq = self.rd(0x04);
            if irq & 0x30 != 0 {
                break; // RxIRq or IdleIRq
            }
            if irq & 0x01 != 0 || micros_u32().wrapping_sub(t) > 40_000 {
                return None; // the timer ran out: no card
            }
        }
        self.clr_bits(0x0D, 0x80);
        if self.rd(0x06) & 0x13 != 0 {
            return None; // ErrorReg: buffer overflow, parity, protocol
        }
        let n = (self.rd(0x0A) as usize).min(18);
        let mut out = [0u8; 18];
        for x in out.iter_mut().take(n) {
            *x = self.rd(0x09);
        }
        let bits = self.rd(0x0C) & 0x07;
        Some((out, n, bits))
    }
    fn pcd_scan(&mut self) -> Bytes {
        self.pcd_stop_crypto();
        // REQA (7 bits) → ATQA; WUPA wakes a halted card too
        if self.transceive(&[0x52], 7).is_none() {
            self.uid = [0; 4];
            return Bytes::EMPTY;
        }
        let mut uid = Bytes::EMPTY;
        let mut last4 = [0u8; 4];
        for level in 0..3u8 {
            let sel = 0x93 + 2 * level;
            // anticollision: the card sends its 4 bytes + BCC
            let Some((d, n, _)) = self.transceive(&[sel, 0x20], 0) else { return Bytes::EMPTY };
            if n < 5 || d[0] ^ d[1] ^ d[2] ^ d[3] != d[4] {
                return Bytes::EMPTY;
            }
            // select it: SEL, NVB 0x70, the 4 bytes, BCC, CRC → SAK
            let mut cmd = [sel, 0x70, d[0], d[1], d[2], d[3], d[4], 0, 0];
            let crc = self.crc(&cmd[..7]);
            cmd[7] = crc[0];
            cmd[8] = crc[1];
            let Some((s, m, _)) = self.transceive(&cmd, 0) else { return Bytes::EMPTY };
            if m < 1 {
                return Bytes::EMPTY;
            }
            last4 = [d[0], d[1], d[2], d[3]];
            let cascade = s[0] & 0x04 != 0;
            let start = if cascade { 1 } else { 0 }; // 0x88 is the cascade tag, not part of the UID
            for &x in &d[start..4] {
                uid.push_lossy(x);
            }
            if !cascade {
                break;
            }
        }
        self.uid = last4;
        uid
    }
    fn pcd_auth(&mut self, block: u8, key: &[u8; 6]) -> bool {
        self.wr(0x01, 0x00);
        self.wr(0x04, 0x7F);
        self.wr(0x0A, 0x80);
        for &b in [0x60, block].iter().chain(key.iter()).chain(self.uid.iter()) {
            self.wr(0x09, b);
        }
        self.wr(0x01, 0x0E); // MFAuthent
        let t = micros_u32();
        loop {
            let irq = self.rd(0x04);
            if irq & 0x10 != 0 {
                break; // IdleIRq: done
            }
            if irq & 0x01 != 0 || micros_u32().wrapping_sub(t) > 40_000 {
                return false;
            }
        }
        self.rd(0x08) & 0x08 != 0 // Status2Reg: MFCrypto1On
    }
    fn pcd_stop_crypto(&self) {
        if self.kind == K_MFRC522 {
            self.clr_bits(0x08, 0x08);
        }
    }

    // ---- PN532 (I2C) ----------------------------------------------------------------

    /// Sends a command (its code first) and returns the data after the response code, up to `n` bytes.
    fn pn_command(&mut self, cmd: &[u8], n: usize) -> Option<Bytes> {
        let mut f = Bytes::EMPTY;
        let len = (cmd.len() + 1) as u8;
        for &b in [0x00, 0x00, 0xFF, len, (!len).wrapping_add(1), 0xD4].iter() {
            f.push_lossy(b);
        }
        let mut sum: u8 = 0xD4;
        for &b in cmd {
            f.push_lossy(b);
            sum = sum.wrapping_add(b);
        }
        f.push_lossy((!sum).wrapping_add(1));
        f.push_lossy(0x00);
        if !self.i2c.write(self.addr as i32, f, 0) {
            return None;
        }
        // the ACK frame (a status byte first), then the response when the chip is ready
        let ack = self.pn_wait(7, 30)?;
        let a = ack.as_slice();
        if a.len() < 7 || a[3] != 0x00 || a[4] != 0xFF {
            return None;
        }
        let want = 1 + 7 + n + 2; // status, preamble/len/lcs/tfi/code, data, dcs/postamble
        let r = self.pn_wait(want.min(BN), 1000)?;
        let r = r.as_slice();
        if r.len() < 9 || r[1] != 0x00 || r[2] != 0x00 || r[3] != 0xFF || r[6] != 0xD5 || r[7] != cmd[0] + 1 {
            return None;
        }
        let data_len = (r[4] as usize).saturating_sub(2).min(r.len() - 8);
        Some(Bytes::of(&r[8..8 + data_len]))
    }
    /// Reads `n` bytes once the chip's ready bit (the first byte, 0x01) is set, within `ms`.
    fn pn_wait(&self, n: usize, ms: u32) -> Option<Bytes> {
        let t = micros_u32();
        loop {
            let b = self.i2c.write_read(self.addr as i32, Bytes::EMPTY, n as i32, 0);
            if b.len() as usize == n && b.as_slice()[0] & 1 == 1 {
                return Some(b);
            }
            if micros_u32().wrapping_sub(t) > ms * 1000 {
                return None;
            }
            delay_us(2000);
        }
    }
    fn pn_scan(&mut self) -> Bytes {
        // InListPassiveTarget: one target, 106 kbps type A → NbTg, Tg, ATQA(2), SAK, len, UID
        match self.pn_command(&[0x4A, 0x01, 0x00], 16) {
            Some(b) if b.len() >= 6 && b.as_slice()[0] >= 1 => {
                let d = b.as_slice();
                let n = (d[5] as usize).min(10).min(d.len() - 6);
                let uid = Bytes::of(&d[6..6 + n]);
                self.uid = [0; 4];
                for (k, &x) in d[6..6 + n.min(4)].iter().enumerate() {
                    self.uid[k] = x;
                }
                uid
            }
            _ => Bytes::EMPTY,
        }
    }
    fn pn_auth(&mut self, block: u8, key: &[u8; 6]) -> bool {
        if self.uid == [0; 4] && self.pn_scan().len() == 0 {
            return false;
        }
        let mut cmd = [0u8; 14];
        cmd[0] = 0x40; // InDataExchange
        cmd[1] = 1;
        cmd[2] = 0x60; // MIFARE authenticate with key A
        cmd[3] = block;
        cmd[4..10].copy_from_slice(key);
        cmd[10..14].copy_from_slice(&self.uid);
        matches!(self.pn_command(&cmd, 1), Some(b) if b.len() >= 1 && b.as_slice()[0] == 0)
    }
}

fn key6(key: Bytes) -> [u8; 6] {
    let mut k = DEFAULT_KEY;
    if key.len() == 6 {
        k.copy_from_slice(key.as_slice());
    }
    k
}
