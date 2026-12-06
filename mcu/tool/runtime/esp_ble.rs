
// ==== Bluetooth Low Energy on the ESP chips (runtime/esp_ble.rs) ==================
// `mcu.ble.*`: esp-radio's BLE controller driven with raw HCI commands (no
// host stack): advertising (a name and manufacturer data, as a beacon or a
// connectable device nobody serves) and scanning (a table of the devices
// heard, with their names, addresses, RSSI and manufacturer data). No GATT:
// that needs a host stack (see the README).

use esp_radio::ble::controller::BleConnector;

static mut BLE: Option<BleConnector<'static>> = None;

const ND: usize = 8;

#[derive(Clone, Copy)]
pub struct BleDevice {
    addr: [u8; 6],
    addr_type: u8,
    rssi: i8,
    name: Str,
    data: Bytes,
    seen: u16,
}
const NO_DEV: BleDevice = BleDevice { addr: [0; 6], addr_type: 0, rssi: 0, name: Str::EMPTY, data: Bytes::EMPTY, seen: 0 };
static mut DEVICES: [BleDevice; ND] = [NO_DEV; ND];
static mut NDEV: usize = 0;
static mut ADVERTISING: bool = false;
static mut SCANNING: bool = false;

fn ble() -> &'static mut BleConnector<'static> {
    unsafe {
        if (*(&raw const BLE)).is_none() {
            rtos_start();
            match BleConnector::new(esp_hal::peripherals::BT::steal(), Default::default()) {
                Ok(c) => *(&raw mut BLE) = Some(c),
                Err(_) => fail(E_NET, 0),
            }
            let c = (*(&raw mut BLE)).as_mut().unwrap();
            hci_cmd(c, 0x0C03, &[]); // Reset
            hci_cmd(c, 0x2001, &[0x1F, 0, 0, 0, 0, 0, 0, 0]); // LE Set Event Mask
        }
        (*(&raw mut BLE)).as_mut().unwrap()
    }
}

/// Sends a command and waits (up to 1 s) for its Command Complete; returns its status byte (0 = ok).
fn hci_cmd(c: &mut BleConnector<'static>, opcode: u16, params: &[u8]) -> u8 {
    let mut pkt = [0u8; 64];
    pkt[0] = 0x01;
    pkt[1] = opcode as u8;
    pkt[2] = (opcode >> 8) as u8;
    pkt[3] = params.len() as u8;
    pkt[4..4 + params.len()].copy_from_slice(params);
    let _ = c.write(&pkt[..4 + params.len()]);
    let t = micros_u32();
    let mut buf = [0u8; 260];
    loop {
        let n = c.next(&mut buf).unwrap_or(0);
        if n >= 7 && buf[0] == 0x04 && buf[1] == 0x0E && u16::from_le_bytes([buf[4], buf[5]]) == opcode {
            return buf[6];
        }
        if n >= 7 && buf[0] == 0x04 && buf[1] == 0x0F && u16::from_le_bytes([buf[5], buf[6]]) == opcode {
            return buf[3]; // Command Status
        }
        if n > 0 {
            handle_event(&buf[..n]);
        }
        if micros_u32().wrapping_sub(t) > 1_000_000 {
            return 0xFF;
        }
    }
}

/// An LE Advertising Report: records the device.
fn handle_event(p: &[u8]) {
    if p.len() < 4 || p[0] != 0x04 || p[1] != 0x3E || p[3] != 0x02 {
        return;
    }
    let reports = p[4] as usize;
    let mut i = 5;
    for _ in 0..reports {
        if i + 9 > p.len() {
            return;
        }
        let addr_type = p[i + 1];
        let mut addr = [0u8; 6];
        addr.copy_from_slice(&p[i + 2..i + 8]);
        let len = p[i + 8] as usize;
        if i + 9 + len >= p.len() {
            return;
        }
        let data = &p[i + 9..i + 9 + len];
        let rssi = p[i + 9 + len] as i8;
        record(addr, addr_type, rssi, data);
        i += 10 + len;
    }
}

fn record(addr: [u8; 6], addr_type: u8, rssi: i8, ad: &[u8]) {
    unsafe {
        let devs = &mut *(&raw mut DEVICES);
        let n = NDEV;
        let slot = match devs[..n].iter().position(|d| d.addr == addr) {
            Some(k) => k,
            None if n < ND => {
                NDEV += 1;
                devs[n] = NO_DEV;
                n
            }
            None => return,
        };
        let d = &mut devs[slot];
        d.addr = addr;
        d.addr_type = addr_type;
        d.rssi = rssi;
        d.seen = d.seen.saturating_add(1);
        // the AD structures: a name (0x08 / 0x09) and manufacturer data (0xFF)
        let mut i = 0;
        while i < ad.len() {
            let l = ad[i] as usize;
            if l == 0 || i + 1 + l > ad.len() {
                break;
            }
            let t = ad[i + 1];
            let v = &ad[i + 2..i + 1 + l];
            if t == 0x08 || t == 0x09 {
                d.name = Str::of_lossy(v);
            } else if t == 0xFF {
                d.data = Bytes::of(v);
            }
            i += 1 + l;
        }
    }
}

/// `mcu.ble.advertise({ name, data, interval, connectable })`: starts advertising.
pub fn ble_advertise(name: &Str, data: Bytes, interval_ms: i32, connectable: bool) -> bool {
    let c = ble();
    if unsafe { ADVERTISING } {
        hci_cmd(c, 0x200A, &[0]);
    }
    let iv = ((interval_ms.clamp(20, 10_240) as u32) * 1000 / 625) as u16;
    let adv_type = if connectable { 0x00 } else { 0x03 }; // ADV_IND / ADV_NONCONN_IND
    let p = [iv as u8, (iv >> 8) as u8, iv as u8, (iv >> 8) as u8, adv_type, 0, 0, 0, 0, 0, 0, 0, 0, 0x07, 0];
    if hci_cmd(c, 0x2006, &p) != 0 {
        return false;
    }
    // the advertising data: flags, the name (shortened if needed), manufacturer data
    let mut ad = [0u8; 32];
    let mut n = 1;
    ad[n] = 2;
    ad[n + 1] = 0x01;
    ad[n + 2] = 0x06;
    n += 3;
    let nm = name.as_bytes();
    let room = 31 - n - if data.len() > 0 { 2 + data.len() as usize } else { 0 };
    if !nm.is_empty() && room > 2 {
        let k = nm.len().min(room - 2);
        ad[n] = (k + 1) as u8;
        ad[n + 1] = if k < nm.len() { 0x08 } else { 0x09 };
        ad[n + 2..n + 2 + k].copy_from_slice(&nm[..k]);
        n += 2 + k;
    }
    if data.len() > 0 && n + 2 + data.len() as usize <= 32 {
        let k = data.len() as usize;
        ad[n] = (k + 1) as u8;
        ad[n + 1] = 0xFF;
        ad[n + 2..n + 2 + k].copy_from_slice(data.as_slice());
        n += 2 + k;
    }
    ad[0] = (n - 1) as u8;
    if hci_cmd(c, 0x2008, &ad) != 0 {
        return false;
    }
    let ok = hci_cmd(c, 0x200A, &[1]) == 0;
    unsafe { ADVERTISING = ok };
    ok
}

pub fn ble_stop() {
    let c = ble();
    unsafe {
        if ADVERTISING {
            hci_cmd(c, 0x200A, &[0]);
            ADVERTISING = false;
        }
        if SCANNING {
            hci_cmd(c, 0x200C, &[0, 0]);
            SCANNING = false;
        }
    }
}

/// `mcu.ble.scan(duration)`: listens for advertisements; the number of devices heard (kept until the next scan).
pub fn ble_scan(ms: i32) -> i32 {
    let c = ble();
    unsafe {
        NDEV = 0;
    }
    // active scanning, 10 ms interval and window, public address, no filter
    if hci_cmd(c, 0x200B, &[0x01, 0x10, 0x00, 0x10, 0x00, 0x00, 0x00]) != 0 {
        return 0;
    }
    if hci_cmd(c, 0x200C, &[1, 0]) != 0 {
        return 0;
    }
    unsafe { SCANNING = true };
    let t = micros_u32();
    let mut buf = [0u8; 260];
    while micros_u32().wrapping_sub(t) < (ms.max(1) as u32) * 1000 {
        let n = c.next(&mut buf).unwrap_or(0);
        if n > 0 {
            handle_event(&buf[..n]);
        } else {
            poll();
            console_poll();
            wait_us(2000);
        }
    }
    hci_cmd(c, 0x200C, &[0, 0]);
    unsafe {
        SCANNING = false;
        NDEV as i32
    }
}

fn dev(i: i32) -> Option<BleDevice> {
    unsafe {
        if i < 0 || i as usize >= NDEV {
            None
        } else {
            Some((*(&raw const DEVICES))[i as usize])
        }
    }
}

pub fn ble_device_name(i: i32) -> Str {
    dev(i).map(|d| d.name).unwrap_or(Str::EMPTY)
}
pub fn ble_device_address(i: i32) -> Str {
    let mut s = Str::EMPTY;
    if let Some(d) = dev(i) {
        for (k, b) in d.addr.iter().rev().enumerate() {
            if k > 0 {
                s.push_lossy(b':');
            }
            s.push_lossy(HEX[(b >> 4) as usize]);
            s.push_lossy(HEX[(b & 15) as usize]);
        }
    }
    s
}
const HEX: &[u8; 16] = b"0123456789ABCDEF";
pub fn ble_device_rssi(i: i32) -> i32 {
    dev(i).map(|d| d.rssi as i32).unwrap_or(0)
}
pub fn ble_device_data(i: i32) -> Bytes {
    dev(i).map(|d| d.data).unwrap_or(Bytes::EMPTY)
}
pub fn ble_device_seen(i: i32) -> i32 {
    dev(i).map(|d| d.seen as i32).unwrap_or(0)
}
/// The controller's own public address, as "AA:BB:CC:DD:EE:FF".
pub fn ble_address() -> Str {
    let c = ble();
    let mut pkt = [0x01, 0x09, 0x10, 0x00];
    let _ = c.write(&mut pkt);
    let t = micros_u32();
    let mut buf = [0u8; 64];
    let mut s = Str::EMPTY;
    loop {
        let n = c.next(&mut buf).unwrap_or(0);
        if n >= 13 && buf[0] == 0x04 && buf[1] == 0x0E && buf[4] == 0x09 && buf[5] == 0x10 {
            for (k, b) in buf[7..13].iter().rev().enumerate() {
                if k > 0 {
                    s.push_lossy(b':');
                }
                s.push_lossy(HEX[(b >> 4) as usize]);
                s.push_lossy(HEX[(b & 15) as usize]);
            }
            return s;
        }
        if micros_u32().wrapping_sub(t) > 1_000_000 {
            return s;
        }
    }
}

