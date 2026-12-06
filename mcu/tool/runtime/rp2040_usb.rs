// ---- console: the Pico's USB as a CDC serial port (runtime/rp2040_usb.rs) ----
// rp2040-hal's USB device driver with usb-device + usbd-serial, served from
// the USBCTRL interrupt (IRQ 5). putc queues into the ring of common.rs;
// what is printed before a terminal opens the port (DTR) waits there (up to
// 256 bytes) and is sent when it opens. Opening the port at 1200 baud and
// closing it reboots the Pico into BOOTSEL (the RPI-RP2 drive), so
// `fogu mcu flash` needs no button press after the first upload.

use rp2040_hal::pac;
use rp2040_hal::usb::UsbBus;
use usb_device::bus::UsbBusAllocator;
use usb_device::device::{StringDescriptors, UsbDevice, UsbDeviceBuilder, UsbDeviceState, UsbVidPid};
use usbd_serial::SerialPort;

static mut USB_ALLOC: Option<UsbBusAllocator<UsbBus>> = None;
static mut USB_SERIAL: Option<SerialPort<'static, UsbBus>> = None;
static mut USB_DEV: Option<UsbDevice<'static, UsbBus>> = None;
/// The host has the port open (DTR).
static mut USB_OPEN: bool = false;

fn console_init() {
    unsafe {
        let mut resets = pac::RESETS::steal();
        let clocks = rp2040_hal::clocks::ClocksManager::new(pac::CLOCKS::steal());
        let bus = UsbBus::new(pac::USBCTRL_REGS::steal(), pac::USBCTRL_DPRAM::steal(), clocks.usb_clock, true, &mut resets);
        *(&raw mut USB_ALLOC) = Some(UsbBusAllocator::new(bus));
        let alloc: &'static UsbBusAllocator<UsbBus> = (*(&raw const USB_ALLOC)).as_ref().unwrap();
        *(&raw mut USB_SERIAL) = Some(SerialPort::new(alloc));
        hid_init(alloc); // the keyboard / mouse interfaces of mcu.usb, if the program has them
        let b = UsbDeviceBuilder::new(alloc, UsbVidPid(0x2E8A, 0x000A))
            .strings(&[StringDescriptors::default().manufacturer("Fogu").product("Fogu MCU console (Pico)").serial_number("FOGU")])
            .unwrap()
            .max_packet_size_0(64)
            .unwrap();
        // a CDC device alone, or a composite one (IADs) with the HID interfaces
        let dev = if crate::USB_HID { b.composite_with_iads().build() } else { b.device_class(usbd_serial::USB_CLASS_CDC).build() };
        *(&raw mut USB_DEV) = Some(dev);
    }
    nvic_enable(5);
}

/// Serves the USB device now (from the main program, interrupts masked).
fn usb_pend() {
    critical(usb_service);
}

fn console_isr(irqn: i16) {
    if irqn == 5 {
        usb_service();
    }
}

fn usb_service() {
    let (Some(dev), Some(serial)) = (unsafe { (*(&raw mut USB_DEV)).as_mut() }, unsafe { (*(&raw mut USB_SERIAL)).as_mut() }) else {
        return;
    };
    hid_poll(dev, Some(&mut *serial));
    if dev.state() != UsbDeviceState::Configured {
        unsafe { write_volatile(&raw mut USB_OPEN, false) };
        return;
    }
    let mut buf = [0u8; 64];
    if let Ok(n) = serial.read(&mut buf) {
        for &b in &buf[..n] {
            rx_push(b);
        }
    }
    let open = serial.dtr();
    unsafe { write_volatile(&raw mut USB_OPEN, open) };
    if !open && serial.line_coding().data_rate() == 1200 {
        // "1200 baud touch": reboot into the USB bootloader (RPI-RP2 drive)
        rp2040_hal::rom_data::reset_to_usb_boot(0, 0);
    }
    if open {
        let mut chunk = [0u8; 64];
        loop {
            // copy what is queued without taking it, then drop what was accepted
            let mut n = 0;
            let mut t = unsafe { read_volatile(&raw const TXTAIL) };
            let head = unsafe { read_volatile(&raw const TXHEAD) };
            while n < chunk.len() && t != head {
                chunk[n] = unsafe { TXBUF[txidx(t)] };
                t = txidx(t.wrapping_add(1)) as Ix;
                n += 1;
            }
            if n == 0 {
                break;
            }
            match serial.write(&chunk[..n]) {
                Ok(k) if k > 0 => {
                    for _ in 0..k {
                        let _ = tx_pop();
                    }
                }
                _ => break,
            }
        }
        let _ = serial.flush();
    }
}

fn usb_open() -> bool {
    unsafe { read_volatile(&raw const USB_OPEN) }
}

/// The host has configured the device (for mcu.usb).
fn usb_is_configured() -> bool {
    unsafe { (*(&raw const USB_DEV)).as_ref().is_some_and(|d| d.state() == UsbDeviceState::Configured) }
}

/// Queues a byte; while no terminal has the port open, bytes beyond the
/// ring are dropped instead of waiting forever.
pub fn putc(b: u8) {
    let start = micros_u32();
    loop {
        if tx_try_push(b) {
            usb_pend();
            return;
        }
        usb_pend();
        if !usb_open() || micros_u32().wrapping_sub(start) > 100_000 {
            return;
        }
    }
}

/// Next received byte, or -1 if none is waiting.
pub fn getc() -> i32 {
    rx_pop()
}

pub fn available() -> bool {
    rx_ready()
}

/// Waits until what is queued has been taken by the host (at most 1 s).
pub fn flush() {
    let start = micros_u32();
    while !tx_empty() && usb_open() && micros_u32().wrapping_sub(start) < 1_000_000 {
        usb_pend();
    }
}

/// Runtime errors: the USB interrupt must keep running to send the message.
fn irq_off() {}
