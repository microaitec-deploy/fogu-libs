//! `hardware/usb` — raw USB access (list devices, control, bulk and interrupt
//! transfers) through `nusb`: pure Rust, no libusb needed. Port of the old
//! `fogu:usb` module.
//!
//! On Linux the user needs permission on the device (a udev rule); on
//! Windows the device needs the WinUSB driver. Transfers fail with an error
//! value on timeout (the transfer is then cancelled).

use std::future::Future;
use std::sync::Arc;
use std::task::{Context, Poll, Wake};
use std::time::{Duration, Instant};

use nusb::transfer::{ControlIn, ControlOut, ControlType, Direction, EndpointType, Recipient, RequestBuffer};
use serde_json::{Map, json};

use crate::{J, Obj, R, bytes_of, bytes_value, display, duration_arg, get, int_of, is_map, max_args, opt_arg, opts_map, put, truthy};

pub struct Device {
    dev: nusb::Device,
}

pub struct Interface {
    itf: nusb::Interface,
}

pub fn module(name: &str, a: &[J]) -> R {
    match name {
        // usb.list() → [{ vid, pid, id, bus, address, manufacturer, product, serial, class, speed, interfaces }]
        "list" => {
            max_args(a, 0, "usb.list")?;
            let devs = nusb::list_devices().map_err(|e| io_err!("usb.list: {}", e))?;
            Ok(J::Array(devs.map(|d| J::Object(info_value(&d))).collect()))
        }
        // usb.open({ vid, pid, serial }) or usb.open(vid, pid)
        "open" => {
            max_args(a, 2, "usb.open")?;
            let first = a.first().unwrap_or(&J::Null);
            let (vid, pid, serial) = match (int_of(first), a.get(1).and_then(int_of)) {
                (Some(v), Some(p)) => (Some(v as u16), Some(p as u16), None),
                _ if is_map(first) && a.len() == 1 => {
                    let m = opts_map(Some(first)).expect("a map");
                    let n = |k: &str| m.get(k).and_then(int_of).map(|x| x as u16);
                    (n("vid"), n("pid"), m.get("serial").map(display))
                }
                _ => return Err("usb.open: expects (vid, pid) or { vid, pid, serial }".into()),
            };
            let mut devs = nusb::list_devices().map_err(|e| io_err!("usb.open: {}", e))?;
            let info = devs
                .find(|d| {
                    vid.is_none_or(|v| v == d.vendor_id())
                        && pid.is_none_or(|p| p == d.product_id())
                        && serial.as_deref().is_none_or(|s| d.serial_number() == Some(s))
                })
                .ok_or_else(|| io_err!("usb.open: no matching device"))?;
            let dev = info.open().map_err(|e| io_err!("usb.open: {:04x}:{:04x}: {}", info.vendor_id(), info.product_id(), e))?;
            let fields: Vec<(String, J)> = info_value(&info).into_iter().collect();
            Ok(put(Obj::Device(Device { dev }), fields.iter().map(|(k, v)| (k.as_str(), v.clone())).collect()))
        }
        _ => Err(format!("hardware: unknown operation 'usb.{}'", name)),
    }
}

fn info_value(d: &nusb::DeviceInfo) -> Map<String, J> {
    let speed = d.speed().map(|sp| match sp {
        nusb::Speed::Low => "low",
        nusb::Speed::Full => "full",
        nusb::Speed::High => "high",
        nusb::Speed::Super => "super",
        _ => "super+",
    });
    #[cfg(target_os = "linux")]
    let (bus, addr) = (d.bus_number() as i64, d.device_address() as i64);
    #[cfg(not(target_os = "linux"))]
    let (bus, addr) = (0i64, d.device_address() as i64);
    let v = json!({
        "vid": d.vendor_id(),
        "pid": d.product_id(),
        "id": format!("{:04x}:{:04x}", d.vendor_id(), d.product_id()),
        "bus": bus,
        "address": addr,
        "manufacturer": d.manufacturer_string(),
        "product": d.product_string(),
        "serial": d.serial_number(),
        "class": d.class(),
        "speed": speed,
        "interfaces": d.interfaces().map(|i| json!({
            "number": i.interface_number(),
            "class": i.class(),
            "subclass": i.subclass(),
            "protocol": i.protocol(),
            "name": i.interface_string(),
        })).collect::<Vec<_>>(),
    });
    match v {
        J::Object(m) => m,
        _ => Map::new(),
    }
}

pub fn device_method(this: &J, method: &str, a: &[J]) -> R {
    let obj = get(this).ok_or_else(|| io_err!("usb: the device is closed"))?;
    let Obj::Device(d) = &*obj else {
        return Err(format!("{}: expects a UsbDevice", method));
    };
    let dev = &d.dev;
    match method {
        // claim(interface = 0, { detach = true }) — detaches a kernel driver first (Linux)
        "claim" => {
            max_args(a, 2, "claim")?;
            let n = match opt_arg(a, 0) {
                None => 0,
                Some(v) => match int_of(v) {
                    Some(n) if (0..=255).contains(&n) => n as u8,
                    _ => return Err(format!("claim: interface must be an int 0..255, got {}", display(v))),
                },
            };
            let detach = !opts_map(a.get(1)).is_some_and(|m| m.get("detach").is_some_and(|v| !truthy(v)));
            let itf = if detach { dev.detach_and_claim_interface(n) } else { dev.claim_interface(n) }
                .map_err(|e| io_err!("usb: cannot claim interface {}: {}", n, e))?;
            Ok(put(Obj::Interface(Interface { itf }), vec![("number", J::from(n))]))
        }
        // endpoints() → [{ interface, alt, address, direction, type, maxPacketSize }]
        "endpoints" => {
            let mut out = Vec::new();
            for cfg in dev.configurations() {
                for alt in cfg.interface_alt_settings() {
                    for ep in alt.endpoints() {
                        out.push(json!({
                            "interface": alt.interface_number(),
                            "alt": alt.alternate_setting(),
                            "address": ep.address(),
                            "direction": if ep.direction() == Direction::In { "in" } else { "out" },
                            "type": match ep.transfer_type() {
                                EndpointType::Control => "control",
                                EndpointType::Isochronous => "isochronous",
                                EndpointType::Bulk => "bulk",
                                EndpointType::Interrupt => "interrupt",
                            },
                            "maxPacketSize": ep.max_packet_size(),
                        }));
                    }
                }
            }
            Ok(J::Array(out))
        }
        "reset" => {
            dev.reset().map_err(|e| io_err!("usb: reset failed: {}", e))?;
            Ok(J::Null)
        }
        other => Err(format!("method '{}' does not exist on UsbDevice (claim endpoints reset close)", other)),
    }
}

/// `{ type = "vendor", recipient = "device", request, value = 0, index = 0 }`
fn setup(v: Option<&J>) -> Result<(ControlType, Recipient, u8, u16, u16), String> {
    let Some(m) = opts_map(v) else {
        return Err("control transfers take { type, recipient, request, value, index }".into());
    };
    let s = |k: &str, d: &str| m.get(k).map(display).unwrap_or_else(|| d.into());
    let n = |k: &str| m.get(k).and_then(int_of).unwrap_or(0);
    let ct = match s("type", "vendor").as_str() {
        "standard" => ControlType::Standard,
        "class" => ControlType::Class,
        "vendor" => ControlType::Vendor,
        other => return Err(format!("usb: control 'type' must be standard, class or vendor, got '{}'", other)),
    };
    let rc = match s("recipient", "device").as_str() {
        "device" => Recipient::Device,
        "interface" => Recipient::Interface,
        "endpoint" => Recipient::Endpoint,
        "other" => Recipient::Other,
        other => return Err(format!("usb: control 'recipient' must be device, interface, endpoint or other, got '{}'", other)),
    };
    if !m.contains_key("request") {
        return Err("usb: control transfers need 'request'".into());
    }
    Ok((ct, rc, n("request") as u8, n("value") as u16, n("index") as u16))
}

struct ThreadWaker(std::thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Runs a transfer future on this thread; on timeout it is dropped, which
/// cancels the transfer.
fn wait<F: Future>(fut: F, timeout: Duration) -> Result<F::Output, String> {
    let mut fut = std::pin::pin!(fut);
    let waker = Arc::new(ThreadWaker(std::thread::current())).into();
    let mut cx = Context::from_waker(&waker);
    let deadline = Instant::now() + timeout;
    loop {
        if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
            return Ok(v);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(io_err!("usb: transfer timed out"));
        }
        std::thread::park_timeout(deadline - now);
    }
}

fn endpoint(a: &[J], what: &str) -> Result<u8, String> {
    match a.first().and_then(int_of) {
        Some(n) if (0..=255).contains(&n) => Ok(n as u8),
        _ => Err(format!("{}: argument 1 must be an endpoint address (int)", what)),
    }
}

pub fn interface_method(this: &J, method: &str, a: &[J]) -> R {
    let obj = get(this).ok_or_else(|| io_err!("usb: the interface is released"))?;
    let Obj::Interface(i) = &*obj else {
        return Err(format!("{}: expects a UsbInterface", method));
    };
    let itf = &i.itf;
    let timeout = |i: usize| match opt_arg(a, i) {
        Some(v) => duration_arg(v, method),
        None => Ok(Duration::from_secs(1)),
    };
    match method {
        "setAlt" => match a.first().and_then(int_of) {
            Some(n) => {
                itf.set_alt_setting(n as u8).map_err(|e| io_err!("usb: {}", e))?;
                Ok(J::Null)
            }
            _ => Err("setAlt(n)".into()),
        },
        // controlIn(setup, length, timeout) → bytes
        "controlIn" => {
            let (control_type, recipient, request, value, index) = setup(a.first())?;
            let length = match a.get(1).and_then(int_of) {
                Some(n) if (0..=65535).contains(&n) => n as u16,
                _ => 64,
            };
            let t = timeout(2)?;
            let c = wait(itf.control_in(ControlIn { control_type, recipient, request, value, index, length }), t)?;
            c.into_result().map(|b| bytes_value(&b)).map_err(|e| io_err!("usb: {}", e))
        }
        // controlOut(setup, data, timeout) → bytes sent
        "controlOut" => {
            let (control_type, recipient, request, value, index) = setup(a.first())?;
            let data = match a.get(1) {
                Some(v) if !v.is_null() => bytes_of(v, method)?,
                _ => Vec::new(),
            };
            let t = timeout(2)?;
            let c = wait(itf.control_out(ControlOut { control_type, recipient, request, value, index, data: &data }), t)?;
            c.into_result().map(|r| J::from(r.actual_length())).map_err(|e| io_err!("usb: {}", e))
        }
        // bulkIn(endpoint, length, timeout) · interruptIn(...) → bytes
        "bulkIn" | "interruptIn" => {
            let ep = endpoint(a, method)?;
            let length = match a.get(1).and_then(int_of) {
                Some(n) if n > 0 => n as usize,
                _ => 512,
            };
            let t = timeout(2)?;
            let buf = RequestBuffer::new(length);
            let c = if method == "bulkIn" { wait(itf.bulk_in(ep, buf), t)? } else { wait(itf.interrupt_in(ep, buf), t)? };
            c.into_result().map(|b| bytes_value(&b)).map_err(|e| io_err!("usb: {}", e))
        }
        // bulkOut(endpoint, data, timeout) · interruptOut(...) → bytes sent
        "bulkOut" | "interruptOut" => {
            let ep = endpoint(a, method)?;
            let data = bytes_of(a.get(1).unwrap_or(&J::Null), method)?;
            let t = timeout(2)?;
            let c = if method == "bulkOut" { wait(itf.bulk_out(ep, data), t)? } else { wait(itf.interrupt_out(ep, data), t)? };
            c.into_result().map(|r| J::from(r.actual_length())).map_err(|e| io_err!("usb: {}", e))
        }
        other => Err(format!("method '{}' does not exist on UsbInterface (controlIn controlOut bulkIn bulkOut interruptIn interruptOut setAlt)", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::call;

    #[test]
    fn wait_times_out_and_completes() {
        let never = std::future::pending::<()>();
        assert_eq!(wait(never, Duration::from_millis(20)), Err(io_err!("usb: transfer timed out")));
        assert_eq!(wait(async { 7 }, Duration::from_millis(20)), Ok(7));
    }

    #[test]
    fn setup_packets() {
        let (_, _, req, value, index) = setup(Some(&json!({ "request": 9, "value": 1, "index": 2 }))).unwrap();
        assert_eq!((req, value, index), (9, 1, 2));
        assert!(setup(Some(&json!({ "type": "x", "request": 1 }))).is_err());
        assert!(setup(Some(&json!({}))).is_err());
    }

    #[test]
    fn list_and_bad_arguments() {
        // listing works without devices or permissions (it may be empty)
        let l = call(r#"{"op":"usb.list","args":[]}"#);
        assert!(l.get("ok").is_some_and(J::is_array) || l.get("err").is_some());
        assert!(call(r#"{"op":"usb.open","args":["x"]}"#).get("fatal").is_some());
        let none = call(r#"{"op":"usb.open","args":[65535, 65535]}"#);
        assert!(none.get("err").is_some());
        let closed = call(r#"{"op":"device.endpoints","args":[{"$h":999999}]}"#);
        assert_eq!(closed, json!({ "err": "usb: the device is closed" }));
    }
}
