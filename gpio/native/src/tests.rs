//! Unit tests: the JSON ABI with the mock backend (and a few real-backend
//! checks that only need a Linux machine without GPIO).

use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value as J, json};

use super::*;

/// The mock state is global: tests that use it run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn call(op: &str, args: J) -> J {
    let req = json!({ "op": op, "args": args }).to_string();
    let c = std::ffi::CString::new(req).unwrap();
    let p = unsafe { fgpio_call(c.as_ptr()) };
    serde_json::from_str(unsafe { CStr::from_ptr(p) }.to_str().unwrap()).unwrap()
}

fn ok(op: &str, args: J) -> J {
    let r = call(op, args);
    assert!(r.get("ok").is_some(), "{} → {}", op, r);
    r["ok"].clone()
}

fn err(op: &str, args: J) -> String {
    let r = call(op, args);
    r.get("err").and_then(J::as_str).unwrap_or_else(|| panic!("{} should fail: {}", op, r)).to_string()
}

fn h(v: &J) -> u64 {
    v["$h"].as_u64().unwrap()
}

fn mock() -> std::sync::MutexGuard<'static, ()> {
    let g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(ok("mock", json!([true])), J::Bool(true));
    ok("mock.reset", json!([]));
    g
}

#[test]
fn pin_names() {
    assert_eq!(pin_ref(&json!(17)).unwrap(), PinRef::Bcm(17));
    assert_eq!(pin_ref(&json!("GPIO17")).unwrap(), PinRef::Bcm(17));
    assert_eq!(pin_ref(&json!("bcm4")).unwrap(), PinRef::Bcm(4));
    assert_eq!(pin_ref(&json!("17")).unwrap(), PinRef::Bcm(17));
    assert_eq!(pin_ref(&json!("PIN11")).unwrap(), PinRef::Bcm(17));
    assert_eq!(pin_ref(&json!("BOARD40")).unwrap(), PinRef::Bcm(21));
    assert_eq!(pin_ref(&json!("ID_SDA")).unwrap(), PinRef::Name("ID_SDA".into()));
    assert!(pin_ref(&json!("PIN1")).is_err());
    assert_eq!(physical_to_bcm(12), Some(18));
    assert_eq!(physical_to_bcm(2), None);
}

#[test]
fn output_readback_and_busy() {
    let _g = mock();
    let p = ok("output", json!([5, { "initial": 1 }]));
    assert_eq!(p["name"], "GPIO5");
    assert_eq!(ok("line.read", json!([p])), 1);
    assert_eq!(ok("mock.get", json!([5])), 1);
    ok("line.write", json!([p, 0]));
    assert_eq!(ok("line.read", json!([p])), 0);
    assert_eq!(ok("line.toggle", json!([p])), 1);
    assert!(err("output", json!([5])).contains("busy"));
    assert!(err("mock.set", json!([5, 0])).contains("output"));
    fgpio_release(h(&p));
    // free again
    let p2 = ok("input", json!(["GPIO5"]));
    fgpio_release(h(&p2));
}

#[test]
fn active_low_and_pull() {
    let _g = mock();
    let p = ok("output", json!([6, { "initial": 1, "activeLow": true }]));
    assert_eq!(ok("mock.get", json!([6])), 0, "active-low 1 drives the line low");
    fgpio_release(h(&p));
    let i = ok("input", json!([7, { "pull": "up" }]));
    assert_eq!(ok("line.read", json!([i])), 1);
    ok("mock.set", json!([7, 0]));
    assert_eq!(ok("line.read", json!([i])), 0);
    fgpio_release(h(&i));
    let d = ok("input", json!([8, { "pull": "down" }]));
    assert_eq!(ok("line.read", json!([d])), 0);
    assert!(err("line.write", json!([d, 1])).contains("input"));
    fgpio_release(h(&d));
    assert!(err("line.read", json!([d])).contains("closed"));
}

#[test]
fn edges() {
    let _g = mock();
    let i = ok("input", json!([17, { "pull": "down" }]));
    let w = ok("line.watch", json!([i, "both", {}]));
    for v in [1, 0, 1] {
        ok("mock.set", json!([17, v]));
    }
    let evs = ok("watch.poll", json!([w, 100]));
    let edges: Vec<&str> = evs.as_array().unwrap().iter().map(|e| e["edge"].as_str().unwrap()).collect();
    assert_eq!(edges, ["rising", "falling", "rising"]);
    assert_eq!(evs[2]["seq"], 3);
    fgpio_release(h(&w));
    // rising only
    let w = ok("line.watch", json!([i, "rising", {}]));
    for v in [0, 1, 0, 1] {
        ok("mock.set", json!([17, v]));
    }
    assert_eq!(ok("watch.poll", json!([w, 100])).as_array().unwrap().len(), 2);
    // closing the pin closes the watch
    fgpio_release(h(&i));
    assert!(err("watch.poll", json!([w, 100])).contains("closed"));
    fgpio_release(h(&w));
}

#[test]
fn debounce() {
    let _g = mock();
    let i = ok("input", json!([22, { "pull": "up" }]));
    let w = ok("line.watch", json!([i, "both", { "debounce": { "$d": 20_000_000 } }]));
    // a bouncing press: 0 1 0 1 0, then stable low
    for v in [0, 1, 0, 1, 0] {
        ok("mock.set", json!([22, v]));
    }
    assert_eq!(ok("watch.poll", json!([w, 100])), json!([]), "nothing before the level is stable");
    std::thread::sleep(Duration::from_millis(30));
    let evs = ok("watch.poll", json!([w, 100]));
    assert_eq!(evs.as_array().unwrap().len(), 1, "{}", evs);
    assert_eq!(evs[0]["edge"], "falling");
    // a glitch shorter than the debounce period: no event
    ok("mock.set", json!([22, 1]));
    ok("mock.set", json!([22, 0]));
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(ok("watch.poll", json!([w, 100])), json!([]));
    fgpio_release(h(&w));
    fgpio_release(h(&i));
}

#[test]
fn reconfigure() {
    let _g = mock();
    let p = ok("input", json!([9]));
    ok("line.configure", json!([p, "out", { "initial": 1 }]));
    assert_eq!(ok("mock.get", json!([9])), 1);
    ok("line.configure", json!([p, "in", { "pull": "down" }]));
    assert_eq!(ok("line.read", json!([p])), 0);
    fgpio_release(h(&p));
}

#[test]
fn pwm() {
    let _g = mock();
    let p = ok("pwm.open", json!([18, { "freq": 1000, "duty": 0.25 }]));
    assert_eq!(p["channel"], 0);
    let i = ok("pwm.info", json!([p]));
    assert_eq!(i["period"], 1_000_000);
    assert_eq!(i["pulse"], 250_000);
    let s = ok("pwm.set", json!([p, { "freq": 50 }]));
    assert_eq!(s["pulse"], 5_000_000, "the duty ratio is kept");
    let s = ok("pwm.set", json!([p, { "pulse": { "$d": 1_500_000 } }]));
    assert_eq!(s["pulse"], 1_500_000);
    assert!(err("pwm.set", json!([p, { "duty": 1.5 }])).contains("between 0 and 1"));
    assert!(err("pwm.open", json!([18])).contains("busy"));
    assert!(err("pwm.open", json!([17])).contains("softPwm"));
    fgpio_release(h(&p));
}

#[test]
fn soft_pwm() {
    let _g = mock();
    let l = ok("output", json!([23]));
    let s = ok("softpwm.start", json!([l, { "freq": 1000, "duty": 0.5 }]));
    std::thread::sleep(Duration::from_millis(60));
    let c = ok("softpwm.info", json!([s]))["cycles"].as_u64().unwrap();
    assert!(c > 10, "cycles {}", c);
    ok("softpwm.set", json!([s, { "duty": 1.0 }]));
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(ok("mock.get", json!([23])), 1);
    assert!(err("softpwm.set", json!([s, { "freq": 50000 }])).contains("10 kHz"));
    fgpio_release(h(&s));
    assert_eq!(ok("mock.get", json!([23])), 0, "stopped low");
    fgpio_release(h(&l));
}

#[test]
fn i2c_and_spi() {
    let _g = mock();
    ok("mock.i2c", json!([1, 0x48, [0x11, 0x22, 0x33]]));
    let b = ok("i2c.open", json!([1]));
    assert_eq!(ok("i2c.scan", json!([b])), json!([0x48]));
    assert_eq!(ok("i2c.transfer", json!([b, 0x48, [1], 2])), json!({ "$b": "2233" }));
    ok("i2c.transfer", json!([b, 0x48, [0x10, 0xaa, 0xbb], 0]));
    let regs = ok("mock.i2cRegs", json!([1, 0x48]));
    assert_eq!(&regs["$b"].as_str().unwrap()[0x20..0x24], "aabb");
    assert!(err("i2c.transfer", json!([b, 0x50, [0], 1])).contains("no device"));
    fgpio_release(h(&b));
    let s = ok("spi.open", json!([0, 0, { "speed": 500000, "mode": 3 }]));
    assert_eq!(ok("spi.transfer", json!([s, { "$b": "0102ff" }])), json!({ "$b": "0102ff" }));
    assert_eq!(ok("spi.info", json!([s]))["mode"], 3);
    fgpio_release(h(&s));
}

#[test]
fn chips_lines_and_errors() {
    let _g = mock();
    assert_eq!(ok("chips", json!([]))[0]["lines"], 28);
    assert_eq!(ok("lines", json!([])).as_array().unwrap().len(), 28);
    assert_eq!(ok("find", json!(["GPIO4"]))["offset"], 4);
    assert_eq!(ok("find", json!(["NOPE"])), J::Null);
    assert!(err("output", json!([40])).contains("does not exist"));
    assert!(call("output", json!([5, { "pull": "sideways" }]))["fatal"].is_string());
    assert!(call("nope", json!([]))["fatal"].is_string());
}

#[cfg(target_os = "linux")]
#[test]
fn real_backend_without_gpio() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if std::path::Path::new("/dev/gpiochip0").exists() {
        return; // a machine with GPIO: nothing to check here
    }
    ok("mock", json!([false]));
    let e = err("output", json!([17]));
    ok("mock", json!([true]));
    assert!(e.contains("FOGU_GPIO_MOCK"), "{}", e);
}
