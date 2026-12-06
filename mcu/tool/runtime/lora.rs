
// ==== LoRa: Semtech SX1276 / SX1278 modules over SPI (runtime/lora.rs) ===========
// `mcu.lora({ cs, reset, dio0, freq, sf, bw, cr, power, syncWord })`: the
// RFM95 / RFM96 / Ra-01 / Ra-02 / Ra-02H modules. LoRa modem, explicit header,
// CRC on; packets of up to the `bytes` capacity. `send` waits for TxDone,
// `receive` listens (continuous mode) until a packet or its timeout; the
// RSSI and SNR of the last packet are kept.

#[derive(Clone, Copy)]
pub struct Lora {
    spi: Spi,
    reset: Pin,
    dio0: Pin,
    freq: u32,
    sf: u8,
    bw: u8,
    cr: u8,
    power: u8,
    sync: u8,
    pa_boost: bool,
    rssi: i32,
    snr: i32,
}

const OPMODE: u8 = 0x01;
const MODE_LORA: u8 = 0x80;
const MODE_SLEEP: u8 = 0x00;
const MODE_STDBY: u8 = 0x01;
const MODE_TX: u8 = 0x03;
const MODE_RXCONT: u8 = 0x05;
const IRQ_TXDONE: u8 = 0x08;
const IRQ_RXDONE: u8 = 0x40;
const IRQ_CRCERR: u8 = 0x20;

impl Lora {
    pub const NONE: Lora = Lora { spi: Spi::NONE, reset: Pin::NONE, dio0: Pin::NONE, freq: 0, sf: 7, bw: 7, cr: 1, power: 17, sync: 0x12, pa_boost: true, rssi: 0, snr: 0 };

    /// Starts the module: `freq` in Hz, `sf` 6..12, `bw` as a code 0..9 (7 = 125 kHz), `cr` 1..4 (4/5..4/8), `power` dBm (2..20 with PA_BOOST, 0..14 on RFO).
    pub fn new(spi: Spi, reset: Pin, dio0: Pin, freq: i32, sf: i32, bw: i32, cr: i32, power: i32, sync: i32, pa_boost: bool, line: u16) -> Lora {
        let mut l = Lora { spi, reset, dio0, freq: freq as u32, sf: sf as u8, bw: bw as u8, cr: cr as u8, power: power as u8, sync: sync as u8, pa_boost, rssi: 0, snr: 0 };
        if reset.port != NO_PORT {
            reset.output();
            reset.low();
            delay_us(1000);
            reset.high();
            delay_us(10_000);
        }
        if dio0.port != NO_PORT {
            dio0.input(0);
        }
        let _ = line;
        l.setup();
        l
    }
    fn rd(&self, reg: u8) -> u8 {
        let b = self.spi.transfer(Bytes::of(&[reg & 0x7F, 0]));
        b.as_slice().get(1).copied().unwrap_or(0)
    }
    fn wr(&self, reg: u8, v: u8) {
        let _ = self.spi.transfer(Bytes::of(&[reg | 0x80, v]));
    }
    fn mode(&self, m: u8) {
        self.wr(OPMODE, MODE_LORA | m);
    }
    /// RegVersion: 0x12 for the SX1276/77/78/79; 0 when nothing answers.
    pub fn version(&self) -> i32 {
        let v = self.rd(0x42) as i32;
        if v == 0xFF { 0 } else { v }
    }
    fn setup(&mut self) {
        self.mode(MODE_SLEEP); // LoRa mode is set in sleep
        delay_us(10_000);
        self.set_frequency(self.freq);
        self.wr(0x0E, 0); // FIFO TX base
        self.wr(0x0F, 0); // FIFO RX base
        self.wr(0x0C, self.rd(0x0C) | 0x03); // LNA boost
        self.wr(0x26, 0x04); // ModemConfig3: AGC auto
        self.apply_modem();
        self.set_power(self.power);
        self.wr(0x39, self.sync);
        self.wr(0x20, 0);
        self.wr(0x21, 8); // preamble 8 symbols
        self.mode(MODE_STDBY);
    }
    fn set_frequency(&self, hz: u32) {
        let frf = ((hz as u64) << 19) / 32_000_000;
        self.wr(0x06, (frf >> 16) as u8);
        self.wr(0x07, (frf >> 8) as u8);
        self.wr(0x08, frf as u8);
    }
    fn apply_modem(&self) {
        let sf = self.sf.clamp(6, 12);
        let bw = self.bw.min(9);
        let cr = self.cr.clamp(1, 4);
        self.wr(0x1D, (bw << 4) | (cr << 1)); // explicit header
        self.wr(0x1E, (sf << 4) | 0x04); // CRC on
        // the symbol time: 2^sf / bw; low data rate optimisation above 16 ms
        let bw_hz: u32 = [7800, 10400, 15600, 20800, 31250, 41700, 62500, 125_000, 250_000, 500_000][bw as usize];
        let symbol_us = ((1u64 << sf) * 1_000_000 / bw_hz as u64) as u32;
        let ldro = if symbol_us > 16_000 { 0x08 } else { 0 };
        self.wr(0x26, 0x04 | ldro);
        if sf == 6 {
            self.wr(0x31, 0xC5);
            self.wr(0x37, 0x0C);
        } else {
            self.wr(0x31, 0xC3);
            self.wr(0x37, 0x0A);
        }
    }
    fn set_power(&self, dbm: u8) {
        if self.pa_boost {
            let p = dbm.clamp(2, 20);
            if p > 17 {
                self.wr(0x4D, 0x87); // PA DAC: +20 dBm
                self.wr(0x0B, 0x3B); // OCP 240 mA
                self.wr(0x09, 0x80 | 0x0F);
            } else {
                self.wr(0x4D, 0x84);
                self.wr(0x0B, 0x2B); // OCP 100 mA
                self.wr(0x09, 0x80 | (p - 2));
            }
        } else {
            let p = dbm.min(14);
            self.wr(0x09, 0x70 | p); // RFO, max power
        }
    }
    /// Sends a packet (up to 255 bytes; the `bytes` value's capacity in practice); waits for TxDone (up to 3 s).
    pub fn send(&mut self, data: Bytes) -> bool {
        if data.len() == 0 {
            return false;
        }
        self.mode(MODE_STDBY);
        self.wr(0x0D, 0); // FIFO pointer
        for &b in data.as_slice() {
            self.wr(0x00, b);
        }
        self.wr(0x22, data.len() as u8); // payload length
        self.wr(0x12, 0xFF); // clear IRQs
        self.mode(MODE_TX);
        let t = micros_u32();
        loop {
            if self.rd(0x12) & IRQ_TXDONE != 0 {
                self.wr(0x12, 0xFF);
                return true;
            }
            if micros_u32().wrapping_sub(t) > 3_000_000 {
                self.mode(MODE_STDBY);
                return false;
            }
            poll();
        }
    }
    /// Listens for up to `timeout_ms`; the packet, or no bytes.
    pub fn receive(&mut self, timeout_ms: i32) -> Bytes {
        if self.rd(OPMODE) & 0x07 != MODE_RXCONT {
            self.wr(0x12, 0xFF);
            self.wr(0x40, 0x00); // DIO0 = RxDone
            self.mode(MODE_RXCONT);
        }
        let t = micros_u32();
        loop {
            if let Some(p) = self.take_packet() {
                return p;
            }
            if micros_u32().wrapping_sub(t) >= (timeout_ms.max(0) as u32) * 1000 {
                return Bytes::EMPTY;
            }
            poll();
            console_poll();
        }
    }
    /// Whether a packet is waiting (listening starts on the first call).
    pub fn available(&mut self) -> bool {
        if self.rd(OPMODE) & 0x07 != MODE_RXCONT {
            self.wr(0x12, 0xFF);
            self.mode(MODE_RXCONT);
        }
        if self.dio0.port != NO_PORT {
            return self.dio0.read();
        }
        self.rd(0x12) & IRQ_RXDONE != 0
    }
    fn take_packet(&mut self) -> Option<Bytes> {
        let irq = self.rd(0x12);
        if irq & IRQ_RXDONE == 0 {
            return None;
        }
        self.wr(0x12, 0xFF);
        if irq & IRQ_CRCERR != 0 {
            return None;
        }
        let n = self.rd(0x13) as usize; // RxNbBytes
        self.wr(0x0D, self.rd(0x10)); // FIFO pointer = current RX address
        let mut p = Bytes::EMPTY;
        for _ in 0..n {
            let b = self.rd(0x00);
            p.push_lossy(b);
        }
        self.snr = (self.rd(0x19) as i8 as i32) / 4;
        let raw = self.rd(0x1A) as i32;
        self.rssi = raw - if self.freq < 525_000_000 { 164 } else { 157 };
        Some(p)
    }
    /// RSSI (dBm) and SNR (dB) of the last packet received.
    pub fn rssi(&self) -> i32 {
        self.rssi
    }
    pub fn snr(&self) -> i32 {
        self.snr
    }
    /// The channel's RSSI right now (dBm).
    pub fn rssi_now(&self) -> i32 {
        self.rd(0x1B) as i32 - if self.freq < 525_000_000 { 164 } else { 157 }
    }
    pub fn sleep(&self) {
        self.mode(MODE_SLEEP);
    }
    pub fn standby(&self) {
        self.mode(MODE_STDBY);
    }
}
