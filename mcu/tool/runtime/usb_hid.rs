
// ==== USB HID: a keyboard and a mouse (runtime/usb_hid.rs) =========================
// `mcu.usb.keyboard()` / `mcu.usb.mouse()`: the board shows up on the PC as a
// USB keyboard / mouse (usbd-hid on usb-device). On the Pico the HID
// interfaces share the USB device of the console (a composite device, the
// classes created before the host enumerates it); on the STM32F4 (Black
// Pill: OTG_FS on PA11 / PA12) this file brings the device up by itself.
// Reports go out through the interrupt endpoint when the host polls (every
// 10 ms): `type` waits for each report to be taken.

use usbd_hid::descriptor::{KeyboardReport, MouseReport, SerializedDescriptor};
use usbd_hid::hid_class::HIDClass;

static mut HID_KB: Option<HIDClass<'static, UsbBusT>> = None;
static mut HID_MOUSE: Option<HIDClass<'static, UsbBusT>> = None;

/// Creates the HID classes on `alloc` (before the device is built).
pub fn hid_init(alloc: &'static usb_device::bus::UsbBusAllocator<UsbBusT>) {
    unsafe {
        if crate::USB_KEYBOARD {
            *(&raw mut HID_KB) = Some(HIDClass::new(alloc, KeyboardReport::desc(), 10));
        }
        if crate::USB_MOUSE {
            *(&raw mut HID_MOUSE) = Some(HIDClass::new(alloc, MouseReport::desc(), 10));
        }
    }
}

/// Polls the device with the HID classes (and `extra`, the console's class).
pub fn hid_poll(dev: &mut usb_device::device::UsbDevice<'static, UsbBusT>, extra: Option<&mut dyn usb_device::class::UsbClass<UsbBusT>>) -> bool {
    let mut list: [Option<&mut dyn usb_device::class::UsbClass<UsbBusT>>; 3] = [None, None, None];
    let mut n = 0;
    if let Some(e) = extra {
        list[n] = Some(e);
        n += 1;
    }
    unsafe {
        if let Some(k) = (*(&raw mut HID_KB)).as_mut() {
            list[n] = Some(k);
            n += 1;
        }
        if let Some(m) = (*(&raw mut HID_MOUSE)).as_mut() {
            list[n] = Some(m);
            n += 1;
        }
    }
    let mut refs: [&mut dyn usb_device::class::UsbClass<UsbBusT>; 3] = [&mut NoClass, &mut NoClass, &mut NoClass];
    let mut k = 0;
    for slot in list.iter_mut() {
        if let Some(c) = slot.take() {
            refs[k] = c;
            k += 1;
        }
    }
    let _ = n;
    dev.poll(&mut refs[..k])
}

/// A class that does nothing (fills the poll list).
struct NoClass;
impl usb_device::class::UsbClass<UsbBusT> for NoClass {}

/// The host has configured the device.
pub fn hid_ready() -> bool {
    usb_configured()
}

#[derive(Clone, Copy)]
pub struct Keyboard;
#[derive(Clone, Copy)]
pub struct Mouse;

/// Pushes a report, serving the device meanwhile, for up to 100 ms.
fn push(kb: bool, data: &[u8]) -> bool {
    let start = micros_u32();
    loop {
        let r = unsafe {
            match if kb { (*(&raw mut HID_KB)).as_mut() } else { (*(&raw mut HID_MOUSE)).as_mut() } {
                Some(c) => c.push_raw_input(data).is_ok(),
                None => return false,
            }
        };
        usb_pend();
        if r {
            return true;
        }
        if !usb_configured() || micros_u32().wrapping_sub(start) > 100_000 {
            return false;
        }
    }
}

/// US layout: (modifier, keycode) of an ASCII character; (0, 0) for one that has no key.
fn ascii_key(c: u8) -> (u8, u8) {
    const SHIFT: u8 = 0x02;
    match c {
        b'a'..=b'z' => (0, c - b'a' + 4),
        b'A'..=b'Z' => (SHIFT, c - b'A' + 4),
        b'1'..=b'9' => (0, c - b'1' + 0x1E),
        b'0' => (0, 0x27),
        b'\n' => (0, 0x28),
        b'\r' => (0, 0),
        27 => (0, 0x29),
        8 => (0, 0x2A),
        b'\t' => (0, 0x2B),
        b' ' => (0, 0x2C),
        b'-' => (0, 0x2D),
        b'=' => (0, 0x2E),
        b'[' => (0, 0x2F),
        b']' => (0, 0x30),
        b'\\' => (0, 0x31),
        b';' => (0, 0x33),
        b'\'' => (0, 0x34),
        b'`' => (0, 0x35),
        b',' => (0, 0x36),
        b'.' => (0, 0x37),
        b'/' => (0, 0x38),
        b'!' => (SHIFT, 0x1E),
        b'@' => (SHIFT, 0x1F),
        b'#' => (SHIFT, 0x20),
        b'$' => (SHIFT, 0x21),
        b'%' => (SHIFT, 0x22),
        b'^' => (SHIFT, 0x23),
        b'&' => (SHIFT, 0x24),
        b'*' => (SHIFT, 0x25),
        b'(' => (SHIFT, 0x26),
        b')' => (SHIFT, 0x27),
        b'_' => (SHIFT, 0x2D),
        b'+' => (SHIFT, 0x2E),
        b'{' => (SHIFT, 0x2F),
        b'}' => (SHIFT, 0x30),
        b'|' => (SHIFT, 0x31),
        b':' => (SHIFT, 0x33),
        b'"' => (SHIFT, 0x34),
        b'~' => (SHIFT, 0x35),
        b'<' => (SHIFT, 0x36),
        b'>' => (SHIFT, 0x37),
        b'?' => (SHIFT, 0x38),
        _ => (0, 0),
    }
}

/// A key by name ("enter", "f5", "left", "ctrl", …) or a single character; (0, 0) if unknown.
fn named_key(name: &[u8]) -> (u8, u8) {
    if name.len() == 1 {
        return ascii_key(name[0]);
    }
    let mut lower = [0u8; 12];
    let n = name.len().min(12);
    for i in 0..n {
        lower[i] = name[i].to_ascii_lowercase();
    }
    let name = &lower[..n];
    match name {
        b"enter" | b"return" => (0, 0x28),
        b"esc" | b"escape" => (0, 0x29),
        b"backspace" => (0, 0x2A),
        b"tab" => (0, 0x2B),
        b"space" => (0, 0x2C),
        b"capslock" => (0, 0x39),
        b"printscreen" => (0, 0x46),
        b"insert" => (0, 0x49),
        b"home" => (0, 0x4A),
        b"pageup" => (0, 0x4B),
        b"delete" | b"del" => (0, 0x4C),
        b"end" => (0, 0x4D),
        b"pagedown" => (0, 0x4E),
        b"right" => (0, 0x4F),
        b"left" => (0, 0x50),
        b"down" => (0, 0x51),
        b"up" => (0, 0x52),
        b"ctrl" | b"control" => (0x01, 0),
        b"shift" => (0x02, 0),
        b"alt" => (0x04, 0),
        b"gui" | b"win" | b"cmd" | b"meta" => (0x08, 0),
        _ => {
            if name.len() >= 2 && name[0] == b'f' {
                let mut v = 0u8;
                for &d in &name[1..] {
                    if !d.is_ascii_digit() {
                        return (0, 0);
                    }
                    v = v * 10 + (d - b'0');
                }
                if (1..=12).contains(&v) {
                    return (0, 0x3A + v - 1);
                }
            }
            (0, 0)
        }
    }
}

static mut KB_MOD: u8 = 0;
static mut KB_KEYS: [u8; 6] = [0; 6];

fn kb_report() -> bool {
    let mut r = [0u8; 8];
    unsafe {
        r[0] = KB_MOD;
        r[2..8].copy_from_slice(&KB_KEYS);
    }
    push(true, &r)
}

impl Keyboard {
    pub const NONE: Keyboard = Keyboard;
    pub fn ready(self) -> bool {
        hid_ready()
    }
    /// Types `s` (ASCII; '\n' is Enter): a press and a release per character.
    pub fn type_str(self, s: &Str) -> bool {
        for &c in s.as_bytes() {
            let (m, k) = ascii_key(c);
            if k == 0 {
                continue;
            }
            if !push(true, &[m, 0, k, 0, 0, 0, 0, 0]) {
                return false;
            }
            wait_us(12_000);
            if !push(true, &[0; 8]) {
                return false;
            }
            wait_us(12_000);
        }
        true
    }
    /// Holds `key` down (with what is held already) until `release()`; false for an unknown key.
    pub fn press(self, key: &Str) -> bool {
        let (m, k) = named_key(key.as_bytes());
        if m == 0 && k == 0 {
            return false;
        }
        unsafe {
            KB_MOD |= m;
            if k != 0 && !KB_KEYS.contains(&k) {
                if let Some(slot) = KB_KEYS.iter_mut().find(|x| **x == 0) {
                    *slot = k;
                }
            }
        }
        kb_report()
    }
    /// Releases every key.
    pub fn release(self) -> bool {
        unsafe {
            KB_MOD = 0;
            KB_KEYS = [0; 6];
        }
        kb_report()
    }
    /// `press` then `release`, after 12 ms.
    pub fn tap(self, key: &Str) -> bool {
        if !self.press(key) {
            return false;
        }
        wait_us(12_000);
        self.release()
    }
}

static mut MOUSE_BUTTONS: u8 = 0;

impl Mouse {
    pub const NONE: Mouse = Mouse;
    pub fn ready(self) -> bool {
        hid_ready()
    }
    fn report(self, x: i32, y: i32, wheel: i32) -> bool {
        let b = unsafe { MOUSE_BUTTONS };
        push(false, &[b, x.clamp(-127, 127) as i8 as u8, y.clamp(-127, 127) as i8 as u8, wheel.clamp(-127, 127) as i8 as u8, 0])
    }
    /// Moves by (dx, dy), in steps of at most 127.
    pub fn move_by(self, dx: i32, dy: i32) -> bool {
        let (mut x, mut y) = (dx, dy);
        while x != 0 || y != 0 {
            let (sx, sy) = (x.clamp(-127, 127), y.clamp(-127, 127));
            if !self.report(sx, sy, 0) {
                return false;
            }
            x -= sx;
            y -= sy;
            wait_us(10_000);
        }
        true
    }
    /// Button 1 left, 2 right, 3 middle: down, up, or both (a click).
    pub fn press(self, button: i32) -> bool {
        if !(1..=3).contains(&button) {
            return false;
        }
        unsafe { MOUSE_BUTTONS |= 1 << (button - 1) };
        self.report(0, 0, 0)
    }
    pub fn release(self) -> bool {
        unsafe { MOUSE_BUTTONS = 0 };
        self.report(0, 0, 0)
    }
    pub fn click(self, button: i32) -> bool {
        if !self.press(button) {
            return false;
        }
        wait_us(20_000);
        self.release()
    }
    pub fn scroll(self, n: i32) -> bool {
        self.report(0, 0, n)
    }
}

// ---- the STM32F4's own USB device (OTG_FS) --------------------------------------
#[cfg(all(target_arch = "arm", not(rp2040)))]
mod otg {
    use super::*;
    use synopsys_usb_otg::{UsbBus, UsbPeripheral};
    use usb_device::device::{StringDescriptors, UsbDevice, UsbDeviceBuilder, UsbDeviceState, UsbVidPid};

    pub struct Otg;
    unsafe impl UsbPeripheral for Otg {
        const REGISTERS: *const () = 0x5000_0000 as *const ();
        const HIGH_SPEED: bool = false;
        const FIFO_DEPTH_WORDS: usize = 320;
        const ENDPOINT_COUNT: usize = 4;
        fn enable() {
            // the 48 MHz USB clock is PLLQ (set up with the core clock); OTG_FS on AHB2, PA11 / PA12 AF10
            modify(F4_RCC + 0x34, 0, 1 << 7);
            modify(F4_RCC + 0x34, 0, 1 << 7);
            gpio_clock_on(0);
            Pin::at(0, 11).f4_af(10, false, 0);
            Pin::at(0, 12).f4_af(10, false, 0);
            modify(0x4002_0008, 0b1111 << 22, 0b1111 << 22); // OSPEEDR: very high speed on PA11 / PA12
        }
        fn ahb_frequency_hz(&self) -> u32 {
            hclk()
        }
    }
    pub type Bus = UsbBus<Otg>;
    static mut EP_MEMORY: [u32; 1024] = [0; 1024];
    static mut ALLOC: Option<usb_device::bus::UsbBusAllocator<Bus>> = None;
    static mut DEV: Option<UsbDevice<'static, Bus>> = None;

    pub fn init(line: u16) {
        unsafe {
            if (*(&raw const DEV)).is_some() {
                return;
            }
            if !board::F4 || board::CLOCK_HZ % 12_000_000 != 0 {
                // PLLQ gives 48 MHz only when the PLL's N is a multiple of 48 (core clock a multiple of 12 MHz: 84, 96)
                fail(E_NO_UNIT, line);
            }
            let bus = UsbBus::new(Otg, &mut *(&raw mut EP_MEMORY));
            *(&raw mut ALLOC) = Some(bus);
            let alloc: &'static usb_device::bus::UsbBusAllocator<Bus> = (*(&raw const ALLOC)).as_ref().unwrap();
            hid_init(alloc);
            let dev = UsbDeviceBuilder::new(alloc, UsbVidPid(0x1209, 0x0001))
                .strings(&[StringDescriptors::default().manufacturer("Fogu").product("Fogu MCU HID").serial_number("FOGU")])
                .unwrap()
                .build();
            *(&raw mut DEV) = Some(dev);
        }
        nvic_enable(67); // OTG_FS
    }
    pub fn service() {
        if let Some(dev) = unsafe { (*(&raw mut DEV)).as_mut() } {
            hid_poll(dev, None);
        }
    }
    pub fn configured() -> bool {
        unsafe { (*(&raw const DEV)).as_ref().is_some_and(|d| d.state() == UsbDeviceState::Configured) }
    }
}
#[cfg(all(target_arch = "arm", not(rp2040)))]
pub type UsbBusT = otg::Bus;
#[cfg(all(target_arch = "arm", not(rp2040)))]
pub fn usb_hid_start(line: u16) {
    otg::init(line);
}
#[cfg(all(target_arch = "arm", not(rp2040)))]
fn usb_pend() {
    critical(otg::service);
}
#[cfg(all(target_arch = "arm", not(rp2040)))]
fn usb_configured() -> bool {
    otg::configured()
}
#[cfg(all(target_arch = "arm", not(rp2040)))]
pub fn usb_hid_isr() {
    otg::service();
}

// ---- the Pico: the console's device ------------------------------------------------
#[cfg(all(target_arch = "arm", rp2040))]
pub type UsbBusT = rp2040_hal::usb::UsbBus;
#[cfg(all(target_arch = "arm", rp2040))]
pub fn usb_hid_start(_line: u16) {}
#[cfg(all(target_arch = "arm", rp2040))]
fn usb_configured() -> bool {
    usb_is_configured()
}
#[cfg(all(target_arch = "arm", rp2040))]
pub fn usb_hid_isr() {}
