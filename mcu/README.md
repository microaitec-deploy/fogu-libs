# mcu

Write **microcontroller firmware in Fogu**. `mcu` compiles a small, strict subset
of [Fogu](../../lang) (ints, bools, durations, strings, bytes, pins, functions,
loops, `print`, event handlers) into a `no_std` Rust program, builds it for the
chip, flashes it and shows what it prints on the serial console. It supports
**STM32** (NUCLEO-F401RE, Blue Pill, Black Pill), the **Raspberry Pi Pico**
(RP2040), the **Arduino Uno / Nano** (ATmega328P), the **ESP32-C3**, the **ESP32**
and the **ESP32-2432S028 "Cheap Yellow Display"**, with GPIO, **PWM, ADC, I2C,
SPI**, pin, timer and serial **events**, a **TFT display with touch**, and on the
ESP boards **Wi-Fi** (TCP, UDP, HTTP server and client, WebSocket, MQTT) and
**ESP-NOW**. Use it to blink, read buttons and sensors, drive LEDs and displays,
serve a web page or publish to MQTT from a board without writing C or Rust, and
without avr-gcc, avrdude, picotool, esptool or stm32flash: one tool builds and
flashes all of them. [Drivers](#drivers) written in Fogu (38 modules) cover common
sensors, displays, motors and radios (the usual Arduino libraries); they are tested
against simulated devices, not yet on hardware. It is not a full Fogu runtime: no floats, lists or maps, and
strings have a fixed capacity (see [Limitations](#limitations)).

## Quick start

```sh
fogu add mcu          # install the library (fogu mcu … also installs it on first use)
fogu mcu boards       # the board profiles: LED, button, console and flashing method of each
```

Save this as `blink.fg`:

```fogu
import mcu from "mcu"

const led = mcu.led().output()     // the board's LED: PA5 on a NUCLEO, GP25 on a Pico, D13 on an Uno…
let n = 0
loop {
    led.toggle()
    n += 1
    print(`tick ${n}`)
    mcu.delay(500ms)
}
```

Build it (this needs Rust and the chip's target, see [Toolchains](#toolchains)):

```sh
fogu mcu build blink.fg --board uno
```

Real output:

```
compiling blink.fg for uno (ATmega328P, avr-none)…
built blink.hex in 2.4s: 3354 bytes of flash (10.2% of 32 KB), 187 bytes of static RAM
  reset vector: jmp 0x00A0; fits the 32256 bytes below the bootloader
  files: blink.hex, blink.bin, blink.elf
```

Then flash it and watch the console in one step (needs a board):

```sh
fogu mcu run blink.fg --board uno --port /dev/ttyUSB0      # Windows: --port COM5
fogu mcu run blink.fg                                      # NUCLEO-F401RE (the default board): no port needed
fogu mcu run blink.fg --board pico                         # Pico: BOOTSEL the first time, then it resets itself; console on its USB
```

The same `.fg` file builds for every board; only `--board` changes.

## Examples

All examples are in [`examples/`](examples). Every one of them was built here with
`fogu mcu build` for the NUCLEO-F401RE, Blue Pill, Pico, Uno, ESP32-C3, ESP32 and the
ESP32-2432S028 (sizes in [Firmware sizes](#firmware-sizes)), except where a board lacks
what the example needs: example 2 uses an ESP pin name (ESP boards and the Pico only),
10 needs a timer on the LED pin (not the Blue Pill or the Uno), 11 a temperature sensor
(not the ESP32), 14–16 Wi-Fi (ESP boards) and 17 the CYD's display; in those cases the
build stops with a message that says why. The console lines shown below are what the
program prints; the ones marked **(real output)** were captured from a board
(see [What was tested, and how](#what-was-tested-and-how)).

### 1. Blink (every board)

The "hello world" of firmware: proves the toolchain, the flashing and the console work.
[`examples/01-blink.fg`](examples/01-blink.fg)

```fogu
import mcu from "mcu"

const led = mcu.led().output()
let n = 0

print("blink: started")
loop {
    led.toggle()
    n += 1
    print(`tick ${n}`)
    mcu.delay(500ms)
}
```

One command per board family:

```sh
fogu mcu run examples/01-blink.fg                                         # STM32 NUCLEO-F401RE (ST-Link drive)
fogu mcu run examples/01-blink.fg --board bluepill --port /dev/ttyUSB0    # STM32 Blue Pill (BOOT0=1, reset first)
fogu mcu run examples/01-blink.fg --board pico                            # RP2040 Pico (BOOTSEL the first time; console on its USB)
fogu mcu run examples/01-blink.fg --board uno --port /dev/ttyUSB0         # AVR Arduino Uno (nano / nano-old for a Nano)
fogu mcu run examples/01-blink.fg --board esp32c3-devkitm --port /dev/ttyUSB0
fogu mcu run examples/01-blink.fg --board esp32-devkitc --port /dev/ttyUSB0
```

Real `build` output here, per family:

```
$ fogu mcu build examples/01-blink.fg
built 01-blink.hex in 1.2s: 2848 bytes of flash (0.5% of 512 KB), 276 bytes of static RAM
  vector table: initial SP 0x20018000, reset 0x08000401

$ fogu mcu build examples/01-blink.fg --board pico
built 01-blink.uf2 in 10.9s: 19480 bytes of flash (0.9% of 2048 KB), 1508 bytes of static RAM
  boot2 CRC OK; vector table: initial SP 0x20040000, reset 0x100001C1

$ fogu mcu build examples/01-blink.fg --board esp32c3-devkitm
built 01-blink.bin in 4.3s: 92800 bytes of flash (8.9% of the 1 MB app partition), 1180 bytes of static RAM (+ bootloader and partition table: 116944 bytes written in all)
  ESP-IDF layout: bootloader 0x0, partition table 0x8000, app 0x10000 (chip ID 5)

$ fogu mcu build examples/01-blink.fg --board esp32-devkitc
built 01-blink.bin in 122.8s: 87952 bytes of flash (8.4% of the 1 MB app partition), 2112 bytes of static RAM (+ bootloader and partition table: 117136 bytes written in all)
  ESP-IDF layout: bootloader 0x1000, partition table 0x8000, app 0x10000 (chip ID 0)
```

Console (this program was run on a real NUCLEO-F401RE: `tick 1 … tick 9` in 4 s):

```
blink: started
tick 1
tick 2
tick 3
```

### 2. Blink an external LED by pin name

For boards whose built-in LED is missing or unusable, such as the ESP32-C3-DevKitM-1
(its GPIO8 "LED" is a WS2812 that a plain toggle does not light).
[`examples/02-blink-external-led.fg`](examples/02-blink-external-led.fg)

```fogu
import mcu from "mcu"

const led = mcu.pin("GPIO4").output()     // GPIO4 -> 330 ohm -> LED -> GND
const onTime = 100ms
const offTime = 900ms

loop {
    led.high()
    mcu.delay(onTime)
    led.low()
    mcu.delay(offTime)
}
```

Pin names are checked at compile time against the chip, so a wrong one fails before
anything is flashed (real output):

```
$ fogu mcu build examples/02-blink-external-led.fg --board uno
error: 02-blink-external-led.fg:11: 'GPIO4' is not a pin name of the ATmega328P (e.g. "D13", "A0" (Arduino numbers) or "PB5")
```

Use `"PA5"` style names on STM32, `"GP15"` on the Pico, `"D7"` / `"A0"` / `"PB5"` on an
Arduino and `"GPIO4"` on the ESP boards. Needs a board (and an LED) to see it blink.

### 3. Button input

Read a digital input: the LED is on while the user button is held.
[`examples/03-button-led.fg`](examples/03-button-led.fg)

```fogu
import mcu from "mcu"

const led = mcu.led().output()
const button = mcu.button().inputPullUp()

loop {
    const pressed = !button.read()     // pull-up: true when released, false when pressed
    led.write(pressed)
    mcu.delay(10ms)
}
```

`mcu.button()` is B1 on a NUCLEO, BOOT on the ESP boards and PA0 on a Blue/Black Pill.
The Pico (GP15) and the Arduinos (D2) have no user button: wire a push button from that
pin to GND. Builds everywhere (384 bytes of flash on an Uno); needs a board to run.

### 4. Count button presses (debounced)

Mechanical buttons bounce; react only to a clean press edge and print a counter.
[`examples/04-button-presses.fg`](examples/04-button-presses.fg)

```fogu
import mcu from "mcu"

const led = mcu.led().output()
const button = mcu.button().inputPullUp()
const debounceMs: u8 = 50

let wasPressed = false
let lastEdge = 0
let presses = 0

print("press the button")
loop {
    const pressed = !button.read()
    const now = mcu.millis()
    if pressed != wasPressed && now - lastEdge >= debounceMs {
        lastEdge = now
        wasPressed = pressed
        if pressed {
            presses += 1
            led.toggle()
            print(`press ${presses} at ${now} ms`)
        }
    }
}
```

Console after three presses (needs a board; the times depend on you):

```
press the button
press 1 at 1532 ms
press 2 at 2210 ms
press 3 at 2874 ms
```

### 5. Serial commands and the monitor

Control the board from your computer: `1` turns the LED on, `0` off, `t` toggles, `?`
prints the state. [`examples/05-serial-commands.fg`](examples/05-serial-commands.fg)

```fogu
import mcu from "mcu"

const led = mcu.led().output()
let on = false

fn show(state: bool) {
    print(`led ${state}`)
}

print("commands: 1 = on, 0 = off, t = toggle, ? = state")
loop {
    if mcu.serial.available() {
        const c = mcu.serial.read()     // the byte as an int: '1' is 49
        if c == 49 {
            on = true
        } else if c == 48 {
            on = false
        } else if c == 116 {
            on = !on
        } else if c == 63 {
            show(on)
            continue
        } else {
            continue
        }
        led.write(on)
        show(on)
    }
}
```

`fogu mcu monitor` only reads; to send keys, use any serial terminal at 115200 8N1
(`screen /dev/ttyUSB0 115200`, `picocom -b 115200 /dev/ttyUSB0`, PuTTY on Windows).
To just watch a running board:

```sh
fogu mcu monitor --port /dev/ttyACM0                 # Ctrl+C stops
fogu mcu monitor --port COM3 --seconds 10            # stop after 10 s
```

Console after typing `1`, `t`, `?` (needs a board):

```
commands: 1 = on, 0 = off, t = toggle, ? = state
led true
led false
led false
```

### 6. Do two things at once without blocking

`mcu.delay` busy-waits; for several jobs at different rates compare `mcu.millis()`
with the last time each job ran. [`examples/06-non-blocking.fg`](examples/06-non-blocking.fg)

```fogu
import mcu from "mcu"

const led = mcu.led().output()
const button = mcu.button().inputPullUp()

const blinkEvery: u8 = 200
const reportEvery: u16 = 2000
let lastBlink = 0
let lastReport = 0
let blinks = 0
let loops = 0

loop {
    const now = mcu.millis()
    loops += 1
    if now - lastBlink >= blinkEvery {
        lastBlink = now
        led.toggle()
        blinks += 1
    }
    if now - lastReport >= reportEvery {
        lastReport = now
        print(`t=${now} ms blinks=${blinks} loops=${loops} button=${!button.read()}`)
        loops = 0
    }
}
```

Prints one line every 2 s, e.g. `t=2000 ms blinks=10 loops=… button=false`; the
`loops` count shows how fast the main loop spins on that chip (needs a board).

### 7. Functions and logic: a prime counter

A larger program: functions with typed parameters, `while` and `for` loops, the
button and the uptime. [`examples/07-counter.fg`](examples/07-counter.fg)

```fogu
fn isPrime(n: int): bool {
    if n < 2 {
        return false
    }
    let d = 2
    while d * d <= n {
        if n % d == 0 {
            return false
        }
        d += 1
    }
    return true
}

fn sumTo(n: int): int {
    let total = 0
    for i in 1..n + 1 {
        total += i
    }
    return total
}
```

The main loop counts every 250 ms, lights the LED on primes, prints
`` `${count} is prime; 1+..+${count} = ${sumTo(count)}; uptime ${mcu.millis()} ms` ``
and resets when the button is pressed. This program was run on a real NUCLEO-F401RE
(primes, sums and uptimes printed); on other boards it needs a board.

### 8. Fade an LED with software PWM

Toggling a pin by hand with 1 ms steps fades an LED on any pin, timer or not; example
10 does the same with the hardware PWM. [`examples/08-soft-pwm.fg`](examples/08-soft-pwm.fg)

```fogu
import mcu from "mcu"

const led = mcu.led().output()
const period: u8 = 20

fn pwmCycles(onMs: int, cycles: int) {
    for i in 0..cycles {
        if onMs > 0 {
            led.high()
            mcu.delayMs(onMs)
        }
        if onMs < period {
            led.low()
            mcu.delayMs(period - onMs)
        }
    }
}

loop {
    for level in 0..period + 1 {
        pwmCycles(level, 3)
    }
    for level in 0..period + 1 {
        pwmCycles(period - level, 3)
    }
}
```

21 brightness levels at 50 Hz, so expect visible flicker; it is a demonstration of
timing, not a substitute for a PWM peripheral. Needs a board.

### 9. Runtime errors

What happens when the program goes wrong: integer overflow (like division by zero)
stops the program and prints the Fogu line. [`examples/09-runtime-error.fg`](examples/09-runtime-error.fg)

```fogu
import mcu from "mcu"

let x = 1
let step = 0
loop {
    print(`step ${step}: ${x}`)
    x = x * 2          // a 32-bit int overflows after step 30
    step += 1
    mcu.delay(100ms)
}
```

Expected console (needs a board; the error line is built by the runtime's panic handler
from Rust's overflow check and the Fogu line map; the same mechanism was seen working in
the avr8js emulator for a division by zero):

```
step 0: 1
…
step 30: 1073741824

[fogu] runtime error at 09-runtime-error.fg:14: attempt to multiply with overflow (program stopped)
```

### 10. Fade an LED with the hardware PWM

The timer drives the pin; the program only sets the duty cycle.
[`examples/10-hardware-pwm.fg`](examples/10-hardware-pwm.fg)

```fogu
import mcu from "mcu"

const led = mcu.pwm(mcu.led(), { freq: 1000 })     // 1 kHz, duty 0

loop {
    for level in 0..101 {
        led.duty(level)                            // percent
        mcu.delayMs(10)
    }
    for level in 0..101 {
        led.duty(100 - level)
        mcu.delayMs(10)
    }
}
```

`mcu.pwm(pin, { freq })` needs a pin with a timer output: the LED of the NUCLEO (PA5),
the Pico (GP25) and the ESP boards qualifies; on a Blue Pill (PC13) or an Uno (D13)
the build stops and lists the PWM pins (real output):

```
error: 10-hardware-pwm.fg:11: D13 has no PWM on the ATmega328P (PWM pins: D3, D5 (1 kHz), D9, D10, D11)
```

`duty(0..100)` is in percent, `dutyFine(0..10000)` in hundredths; `off()` is `dutyFine(0)`.
The pins of one timer (STM32), slice (Pico) or LEDC timer (ESP) share a frequency.

### 11. The chip's temperature sensor and the ADC

[`examples/11-temperature.fg`](examples/11-temperature.fg)

```fogu
import mcu from "mcu"

let n = 0
loop {
    n += 1
    print(`${n}: ${mcu.temperature()} °C`)
    mcu.delay(1s)
}
```

`mcu.temperature()` reads the internal sensor of the STM32 (factory calibration on the
F4), the RP2040, the ATmega328P (uncalibrated, about ±10 °C) and the ESP32-C3; the
classic ESP32 has none in this runtime (compile error). An external signal goes through
`mcu.adc(pin)`: `.read()` is the raw value (12-bit on the STM32, Pico and ESP; 10-bit on
the ATmega328P) and `.millivolts()` scales it with the supply or reference voltage.
`mcu.adc("vref")` is the internal reference (STM32, ATmega328P), `mcu.adc("A6")` /
`"A7"` the analog-only pins of a Nano. Which pins have an ADC: [Peripheral pins](#peripheral-pins).

### 12. Events: button presses and a timer while the main loop runs

[`examples/12-events.fg`](examples/12-events.fg)

```fogu
import mcu from "mcu"

const led = mcu.led().output()
let presses = 0
let seconds = 0

fn tick() {
    seconds += 1
    print(`${seconds} s, ${presses} presses`)
}

mcu.button().onPress(() => {
    presses += 1
    print(`press ${presses} at ${mcu.millis()} ms`)
})
mcu.every(1s, tick)

print("press the button")
loop {
    led.toggle()
    mcu.delay(250ms)           // the handlers run while waiting
}
```

A handler is a top-level `fn` without parameters or `() => { … }`. The hardware
interrupt only records the edge; the handler itself runs inside `mcu.delay(...)` /
`mcu.delayMs(...)` (any wait of 1.5 ms or more) or at an explicit `mcu.poll()`, and
after the top-level code has finished. So a handler never interrupts a statement:
shared variables need no locking, and a handler that waits does not run other handlers
inside itself. `onPress` / `onRelease` configure the pull-up and debounce (30 ms);
`onEdge("rising" | "falling" | "both", handler)` is the raw edge. Up to 32 handlers.
Every loop (`while`, `loop`, `for`) also runs the handlers once per turn.

**Immediate handlers.** `pin.onPress(h, { immediate: true })` (also `onRelease`,
`onEdge` and `mcu.serial.onReceive`) runs the handler **inside the interrupt**, at
once, even while the program is in the middle of a long statement or inside
another handler. Such a handler (and every function it calls) may not wait
(`delay`, `poll`, `serial.flush`, `readLine`) nor use I2C, SPI or the network,
which the interrupted code may be using: the compiler refuses that, with the line.
It can change variables and pins and `print` (what does not fit in the console
queue is dropped instead of waiting). Variables it shares with the main program can
change between two statements of the main program; keep them simple counters or
flags. Timers (`mcu.every`) are never immediate.

**Serial events.** `mcu.serial.onReceive(h)` runs `h` after bytes arrive;
`mcu.serial.readBytes()` takes everything received so far (up to a `bytes` value),
`mcu.serial.readLine()` waits for a line and returns it as a `str` (handlers run
meanwhile). On the ESP chips the console is polled, so `onReceive` runs at the next
`delay` / `poll` and cannot be immediate. Example (real output on an Uno, the text
typed with `fogu mcu run … --send '21\n'`):

```fogu
let got = 0
let last = ""
mcu.serial.onReceive(() => {
    const b = mcu.serial.readBytes()
    got += b.len()
    last = last + b.text()
})
mcu.delay(2500ms)
print(`received ${got} bytes: '${last.trim()}' doubled ${int(last) * 2}`)
```

```
received 3 bytes: '21' doubled 42
```

### 13. Scan the I2C bus

[`examples/13-i2c-scan.fg`](examples/13-i2c-scan.fg)

```fogu
import mcu from "mcu"

const bus = mcu.i2c()

print("scanning 8..119")
let found = 0
for addr in 8..120 {
    if bus.probe(addr) {
        found += 1
        print(`device at ${addr}`)
    }
}
print(`${found} device(s)`)
```

`mcu.i2c()` takes the board's default pins (table under [Peripheral pins](#peripheral-pins))
at 100 kHz; `mcu.i2c({ sda: "GP2", scl: "GP3", freq: 400000 })` chooses others (the pair
must belong to one I2C unit of the chip, checked at compile time). Then
`bus.write(addr, [0x00, 0x01])` (true when acknowledged), `bus.read(addr, n)` and
`bus.writeRead(addr, [reg], n)` return `bytes`, a value of up to 32 bytes: `[1, 2, 3]`,
`b[i]`, `b.len()`, `b.push(x)` on a `let`, `for x in b`, `mcu.bytes(n)` for n zeros.
SPI works the same way: `const spi = mcu.spi({ freq: 1000000, mode: 0 })`, then
`spi.write(b)`, `spi.read(n)` or `spi.transfer(b)` (the bytes clocked in); the chip
select is any output pin driven by the program.

### 14. A web page that switches the LED (Wi-Fi, HTTP server)

[`examples/14-wifi-http-server.fg`](examples/14-wifi-http-server.fg) (ESP32-C3, ESP32,
ESP32-2432S028)

```fogu
import mcu from "mcu"

const SSID = "your-ssid"
const PASSWORD = "your-password"

const led = mcu.led().output()
let on = false
let hits = 0

if mcu.wifi.connect(SSID, PASSWORD, { timeout: 15s }) {
    print(`connected: open http://${mcu.wifi.ip()}/`)
} else {
    mcu.wifi.accessPoint("fogu-board", "fogu1234")
    print("no network: join 'fogu-board' (password fogu1234) and open http://192.168.4.1/")
}

mcu.http.serve(80, (req) => {
    hits += 1
    if req.path() == "/led" {
        on = req.query("on") == "1"
        led.write(on)
    }
    if req.path() == "/" || req.path() == "/led" {
        req.html(
            "<!doctype html><meta name=viewport content='width=device-width'>",
            "<h1>Fogu on a microcontroller</h1>",
            "<p>LED is <b>", on, "</b> · ", hits, " requests · up ", mcu.millis() / 1000, " s</p>",
            "<p><a href='/led?on=1'>on</a> · <a href='/led?on=0'>off</a></p>"
        )
    } else if req.path() == "/api" {
        req.json(`{"led": ${on}, "hits": ${hits}, "uptime": ${mcu.millis()}}`)
    } else {
        req.text("not found", { status: 404 })
    }
})

loop {
    mcu.delay(1s)
}
```

A network handler takes one parameter, here the request. Its answer is written like
`print`: the arguments (strings, templates, numbers, bools) are sent one after the
other, so a page can be longer than a `str`. See [Networking](#networking-esp32-c3-esp32).

### 15. MQTT: publish a counter, switch the LED from a topic

[`examples/15-mqtt-client.fg`](examples/15-mqtt-client.fg)

```fogu
const broker = mcu.mqtt.connect("mqtt://test.mosquitto.org:1883", { keepAlive: 60s })
broker.subscribe(`${base}/led`, (msg) => {
    print("message on", msg.topic(), ":", msg.text())
    led.write(msg.text() == "1")
})
mcu.every(10s, () => {
    n += 1
    broker.publish(`${base}/count`, n)
})
```

### 16. ESP-NOW between boards

[`examples/16-espnow.fg`](examples/16-espnow.fg): pressing BOOT on one board toggles
the LED of the others; no Wi-Fi network is needed.

```fogu
const now = mcu.espnow.start({ channel: 1 })
now.onReceive((m) => {
    print("from", m.from(), `(${m.rssi()} dBm):`, m.text())
    if m.text() == "toggle" {
        on = !on
        led.write(on)
    }
})
mcu.button().onPress(() => { print("sent:", now.broadcast("toggle")) })
```

### 17. A touch UI on the Cheap Yellow Display

[`examples/17-cyd-display-touch.fg`](examples/17-cyd-display-touch.fg) (ESP32-2432S028):
every widget of `mcu.ui` on four screens chosen by tabs — **Controls** (buttons in a
row panel, a switch for the green LED, a slider for the red LED's brightness through
PWM, a progress bar, a +/− stepper), **Inputs** (a text field and a number field with
the on-screen keyboard / keypad, a checkbox, a radio group, a dialog), **Lists** (a
dropdown and a scrolling list) and **Paint** (finger painting). Every event is also
printed on the console.

```fogu
const d = mcu.display()
const t = mcu.touch()
const tabs = mcu.ui.tabs({ items: "Controls|Inputs|Lists|Paint" })
const status = mcu.ui.label({ x: 6, y: 216, w: 308, text: "touch something", size: 1, screen: 0 })

const row = mcu.ui.panel({ x: 4, y: 36, w: 312, h: 52, dir: "row", screen: 0 })
const counter = mcu.ui.button({ in: row, text: "Count 0" })
counter.onClick(() => {
    count += 1
    counter.setText("Count ", count)          // redraws only this button
})
mcu.ui.slider({ x: 8, y: 136, w: 200, min: 0, max: 100, screen: 0, onChange: (v) => {
    red.duty(100 - v)                         // the RGB LED is active low
    status.setText(`red ${v} %`)
} })
mcu.ui.toggle({ x: 8, y: 98, text: "Green LED", screen: 0, onChange: (on: bool) => { green.write(!on) } })
const name = mcu.ui.input({ x: 70, y: 36, w: 240, text: "Fogu", screen: 1, onSubmit: (s) => { print(`name: ${s}`) } })
const dlg = mcu.ui.dialog({ text: "Say hello?", ok: "Yes", cancel: "No", onClose: (ok: bool) => { … } })
mcu.ui.button({ x: 8, y: 168, text: "Open dialog", screen: 1, onClick: () => { dlg.open() } })
mcu.ui.select({ x: 80, y: 36, w: 150, items: "Red|Green|Blue|Yellow", screen: 2, onChange: (k) => { … } })
mcu.ui.show(0)
```

### 18. The board's MAC addresses

[`examples/18-mac-address.fg`](examples/18-mac-address.fg) (ESP boards): prints the
station address (the one ESP-NOW peers and `fogu mcu detect` show) and the access
point's (the next one), again on each BOOT press. Real output on the C3 SuperMini:

```
station / ESP-NOW: 28:37:2f:56:f7:b0
access point:      28:37:2f:56:f7:b1
press BOOT to print them again
```

### 19. A microSD card

[`examples/19-sd-card.fg`](examples/19-sd-card.fg): mounts the card, prints its type,
label, size and free space, lists the root, appends a line to `/fogu/log.txt`, reads
the file back line by line and unmounts. The ESP32-2432S028 has a slot (`mcu.sd()`
takes it); on other boards wire a card module to the chip's SPI pins and give its chip
select, `mcu.sd({ cs: "GP5" })`. Real output on the CYD without a card:

```
no card: no card (nothing answers on the SPI pins)
```

```fogu
const card = mcu.sd()
if !card.mount() {
    print(`no card: ${card.error()}`)
} else {
    print(`${card.type()} card '${card.label()}': ${card.size() / 1024} MB, ${card.free() / 1024} MB free`)
    const n = card.list("/")
    for i in 0..n {
        print(`  ${card.entry(i)}  ${card.entrySize(i)} bytes`)
    }
    card.appendLine("/fogu/log.txt", `boot at ${mcu.millis()} ms`)
    const f = card.open("/fogu/log.txt", "r")
    while !f.eof() {
        print("  ", f.readLine())
    }
    f.close()
    card.unmount()
}
```

### 20. The chip's own flash: a boot counter and a rotating log

[`examples/20-flash-storage.fg`](examples/20-flash-storage.fg) (every board): a key
that counts the boots (`mcu.storage`), a log file that keeps its last 300 bytes
(`mcu.fs`) and a config file, all in a region of the chip's flash (the Uno's EEPROM).
Real output on the ESP32-C3 SuperMini, third run:

```
boot number 7 (stored: 'boot 7 at 244 ms')
/log.txt is 203 bytes, 7 line(s):
   boot 1: hello from the flash
   …
   boot 7: hello from the flash
2 file(s), 2 key(s), 30632 of 32760 bytes free in the current unit
```

```fogu
const boots = mcu.storage.getInt("boots", 0) + 1
mcu.storage.set("boots", boots)
mcu.fs.appendLine("/log.txt", `boot ${boots}: hello from the flash`, { max: 300 })
for i in 0..mcu.fs.lines("/log.txt") {
    print("  ", mcu.fs.line("/log.txt", i))
}
```

### 21. Analog input (a self-test)

[`examples/21-analog-read.fg`](examples/21-analog-read.fg): reads `"analog0"` (the
CYD's light sensor, the Uno's A0, the C3's GPIO0, …) averaged and at 10 bits, checks
20 readings for stability, then waits 8 s for `onChange` while you cover the sensor
or touch the pin. From example 19 on, the examples are **self-tests**: they print
`ok …`, `FAIL …` and `skip …` lines and end with `done: N ok, M failed`, so a run on a
board is its own verdict (the tested table quotes them).

```fogu
const a = mcu.analog("analog0", { samples: 8 })
print(`raw ${a.read()} of ${2 ** a.bits() - 1}, ${a.millivolts()} mV`)
a.onChange((value) => { print("changed to", value) }, { delta: 100, every: 50ms })
a.onAbove(3000, () => { print("bright") })
```

### 22. Hardware timers (a self-test)

[`examples/22-timers.fg`](examples/22-timers.fg): a 1 ms timer whose handler runs
inside the interrupt measures its own jitter with `micros()` while the main program
waits and then spins; a one-shot; cancel / restart; a normal 10 ms timer (poll
points); `delayMicros`, `elapsed`. Real numbers below (tested table).

```fogu
const fast = mcu.timer(1ms, () => {
    const now = mcu.micros()
    if last != 0 && now - last > maxGap { maxGap = now - last }
    last = now
    ticks += 1
}, { immediate: true })
const shot = mcu.timer(50ms, () => { shotAt = mcu.micros() }, { oneShot: true, immediate: true })
```

The alarm behind `mcu.timer`: the RP2040's TIMER alarm 0 (1 µs, 32 bits), TIM5 on
the STM32F4 (32 bits at 1 MHz), TIM2 on the STM32F1 (16 bits: the interrupt re-arms
every 50 ms, which costs nothing visible), Timer1 on the ATmega328P (0.5 µs steps, 30
ms chunks; so no PWM on D9 / D10 in the same program: compile error), TIMG1 on the
ESP chips (esp-hal's one-shot timer). There is no calendar RTC yet (`mcu.millis()`
and `micros()` are the clocks).

### 23. The second core (a self-test)

[`examples/23-multicore.fg`](examples/23-multicore.fg): core 1 counts the primes
below 20000 and reports over a channel while core 0 blinks and measures its own
timing; an atomic counter and a mutex from both cores. One-core chips take a `skip`
path that checks the channel, the atomic and the mutex on one core.

```fogu
const progress = mcu.channel(16, "int")
const shared = mcu.atomic(0)
fn worker() {
    for n in 0..20000 {
        if isPrime(n) { shared.increment() }
        if n % 2000 == 1999 { progress.send(n) }
    }
}
mcu.spawn(worker, { core: 1 })
while mcu.coreRunning() {
    while progress.available() { print("core 1 at", progress.receive()) }
    mcu.delay(10ms)
}
```

How it is done: the ESP32 starts its app core through esp-hal's `CpuControl` (a
static stack of `stack` bytes, 8 KB by default), the RP2040 through the boot ROM's
FIFO launch sequence (a 4-step handshake in `cores.rs`); core 1 runs the Fogu
function and parks when it returns. With a second core running, the runtime's shared
state (the console queue, the event bits, atomics, mutexes) is updated under a
lock that both cores respect: the SIO spinlock on the RP2040, esp-hal's
critical section on the ESP32. Handlers (`onPress`, timers, …) run on core 0 only.

### 24. Tasks (a self-test)

[`examples/24-tasks.fg`](examples/24-tasks.fg): a blink task, a sensor task reading
`analog0` every 200 ms and a serial-echo task, while the main program prints a status
every 500 ms — three things at once without the state machine of example 6.

```fogu
fn blinker() {
    while !stop {
        led.toggle()
        blinks += 1
        mcu.delay(100ms)          // the other tasks run meanwhile
    }
}
const t1 = mcu.task(blinker, { name: "blink" })
const t2 = fg sampler()           // the same, Fogu style
const t3 = mcu.task(echo, { name: "echo", priority: 2 })
while mcu.millis() - t0 < 3000 {
    mcu.delay(500ms)
    print(`${blinks} blinks, ${samples} samples`)
}
```

Rules: handlers (`onPress`, timers, …) run in the main program; a task's `print` and
templates are atomic (a lock on the ESP chips); plain variables are safe between the
cooperative tasks (no switch inside a statement) and, on the ESP chips, between tasks
that only read them or change them in one place — use `mcu.atomic` / `mcu.mutex` /
`mcu.channel` for counters and queues touched by several tasks. A task's stack holds
its locals and whatever the interrupts it is preempted by need: a stack overflow stops
the program with `task stack overflow` on the cooperative chips (a guard word checked
at every switch). Cost: the runtime part is about 1.5 KB of flash (cooperative) /
esp-rtos's scheduler on the ESP chips (about 10 KB, with a heap of 16 KB plus the
task stacks); per task: its stack plus about 40 bytes.

### 25. A second UART and RS-485 (a self-test)

[`examples/25-uart-rs485.fg`](examples/25-uart-rs485.fg): the board's spare UART on
its default pins at 9600 baud — the Modbus CRC, a loopback through a jumper from TX
to RX (a line, raw bytes, `onReceive`, `flush`), and a Modbus RTU request for an
RS-485 bus. Without the jumper the loopback checks print `skip`.

```fogu
const port = mcu.uart({ baud: 9600 })          // the board's spare UART (table below)
port.print("ping 1")                           // CR LF added, like print
const line = port.readLine(300ms)              // "" when nothing came in time
port.write([0x55, 0xAA, 0x0D])                 // raw bytes
port.onReceive(() => { events += 1 })

const bus = mcu.uart(2, { tx: "GPIO22", rx: "GPIO27", baud: 19200, parity: "even",
                          de: "GPIO35", turnaround: 50 })   // RS-485: DE driven around each frame
let frame = [1, 3, 0, 0, 0, 10]
const crc = mcu.crc16(frame)                   // Modbus RTU CRC: 0xCDC5
frame.push(crc % 256)                          // low byte first on the wire
frame.push(crc / 256)
bus.write(frame)
```

See [UART beyond the console](#uart-beyond-the-console) for the units and pins of
each board, the ATmega328P's software UART, and RS-232 / RS-485 wiring.

### 26. SPI (a self-test)

[`examples/26-spi-loopback.fg`](examples/26-spi-loopback.fg): the default SPI pins
with a jumper from MOSI to MISO — the clock the divider gives, the four modes,
LSB-first, `read` with a fill byte, `writeRead`, a single byte, the time 32 bytes
take at 1 and 8 MHz, and a second device with its own chip select.

```fogu
const flash = mcu.spi({ freq: 8000000, mode: 0, cs: "GPIO7" })   // CS driven around each transfer
const id = flash.writeRead([0x9F], 3)        // JEDEC id: the command, then 3 bytes in
flash.select()                               // hold CS over several transfers
flash.write([0x03, 0, 0, 0])
const page = flash.read(16, 0xFF)            // 16 bytes in while 0xFF goes out
flash.deselect()
const adc = mcu.spi({ freq: 1000000, mode: 1, cs: "GPIO10" })   // another device on the same pins
print(adc.freq())                            // the clock the divider really gives
```

### 27. Deep sleep, the watchdog and resets (a self-test across four starts)

[`examples/27-sleep-watchdog-reset.fg`](examples/27-sleep-watchdog-reset.fg): the
program keeps its phase in `mcu.storage` and goes through a deep sleep of 1 s, a reset
it asks for, a watchdog it feeds for 1.5 s and then lets bite, checking
`mcu.resetReason()` at each start.

```fogu
print(mcu.resetReason())            // "power-on", "reset-pin", "software", "watchdog",
                                    // "brown-out", "deep-sleep", "usb" or "unknown"
mcu.deepSleep(10s)                  // the ESP chips restart afterwards (reason "deep-sleep");
                                    // the Pico, the STM32 and the Uno go on from here
mcu.deepSleep(1h, { wake: "GPIO3" })   // or earlier, on a change of that pin
const wd = mcu.watchdog(2s)         // resets the chip unless fed every 2 s
wd.feed()
mcu.reset()                         // a software reset
```

What each chip does: the **ESP chips** go into real deep sleep (a few µA for the chip;
the RTC timer or an RTC pin — GPIO0–5 on the C3 — wakes it) and restart the program.
The **Uno** powers down with the watchdog timer as its alarm (6 µA for the chip; the
board's regulator and USB bridge draw more), in steps of 16 ms to 8 s, and `millis`
moves on by the time slept (the watchdog oscillator is ±10 %). The **STM32** enters
Stop mode with the RTC on the LSI as its alarm (tens of µA; the LSI is ±10 % too) and
sets its clocks up again on waking. The **Pico** keeps the crystal and the TIMER but
switches the system PLL off and waits in WFI (about 1/10 of the running current; not
the RP2040's dormant mode, which needs an external wake-up; the USB PLL stays on when
the console is the USB port). The watchdog ranges: STM32 up to 32 s (LSI), Pico up to
8.4 s, Uno 16 ms–8 s in ten steps, ESP up to the RTC watchdog's range; `wd.timeout()`
tells what the hardware gives. A software reset on the Uno is a watchdog reset with a
mark in RAM (`.noinit`), reported as "software".

### 28. The board as a USB keyboard and mouse

[`examples/28-usb-keyboard-mouse.fg`](examples/28-usb-keyboard-mouse.fg): on the
Pico (its USB port, a composite device next to the console) or a Black Pill (PA11 /
PA12) the board shows up on the PC as a keyboard and a mouse. The self-test checks the
host configured the device (else `skip`) and that reports are accepted; pressing the
button types a line and moves the mouse in a square, so nothing is typed unasked.

```fogu
const kb = mcu.usb.keyboard()
const mouse = mcu.usb.mouse()
if kb.ready() {                       // the host has configured the device
    kb.type("hello from fogu\n")      // ASCII, US layout; '\n' is Enter
    kb.press("ctrl")                  // held until release(): a shortcut
    kb.tap("c")
    kb.release()
    mouse.move(40, 0)                 // relative; buttons 1 left, 2 right, 3 middle
    mouse.click(1)
    mouse.scroll(-3)
}
```

Keys: a character, or `"enter"`, `"tab"`, `"esc"`, `"backspace"`, `"space"`,
`"delete"`, `"home"`, `"end"`, `"pageup"`, `"pagedown"`, `"up"` / `"down"` / `"left"`
/ `"right"`, `"f1"`–`"f12"`, `"capslock"`, `"printscreen"`, and the modifiers
`"ctrl"`, `"shift"`, `"alt"`, `"gui"`. On the Pico the HID interfaces are created
together with the console's CDC interface before the host enumerates the device, so
`mcu.usb` needs the USB console (the default; not `--console uart`). The Black Pill
F411 needs a core clock that is a multiple of 12 MHz for its 48 MHz USB clock
(`--clock 84` or `96`; the F401's 84 MHz is one). Not on the STM32F1 (no OTG
controller in this runtime), the Uno (its USB chip is a serial bridge) or the ESP
boards (the C3's USB is its Serial-JTAG only).

### 29. An RFID / NFC reader

[`examples/29-rfid.fg`](examples/29-rfid.fg): an MFRC522 module on the SPI pins (the
common RC522 boards) or a PN532 on I2C; the self-test checks the chip's version
(`skip` without a module), waits 10 s for a card, prints its UID, reads block 1 of a
MIFARE Classic card with the default key and halts it.

```fogu
const reader = mcu.rfid.mfrc522({ cs: "GPIO7", reset: "GPIO10" })   // SPI pins: the board's defaults
// const reader = mcu.rfid.pn532({ sda: "GPIO8", scl: "GPIO9" })   // I2C, address 0x24
print(reader.version())                   // 0x91 / 0x92 (MFRC522), 0x0132 (PN532 v1.6), 0 = nothing wired
const uid = reader.scan()                 // 4, 7 or 10 bytes; no bytes without a card
if uid.len() > 0 {
    const block = reader.readBlock(1)     // 16 bytes of a MIFARE Classic block, key A FF×6
    reader.writeBlock(2, block, [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF])
    reader.halt()
}
```

ISO 14443A cards (MIFARE Classic and Ultralight, NTAG): `scan` does the REQA /
WUPA, anticollision and select of up to three cascade levels (one card at a time);
`readBlock` / `writeBlock` authenticate with key A first (MIFARE Classic only;
sector trailers — blocks 3, 7, 11, … — and block 0 are never written). The PN532 runs
in its normal mode over I2C (SAMConfiguration, InListPassiveTarget, InDataExchange).
Both are **built only**: no module here.

### 30. LoRa

[`examples/30-lora.fg`](examples/30-lora.fg): an SX1276 / SX1278 module (RFM95,
Ra-02, …) on the SPI pins; the self-test checks the version register (`skip` without a
module), sends a packet, reads the channel's RSSI and listens for 5 s — a second board
running the example answers every packet, so two boards ping each other.

```fogu
const radio = mcu.lora({ cs: "GPIO7", reset: "GPIO10", dio0: "GPIO3",
                         freq: 868000000, sf: 7, bw: 125000, cr: 5, power: 14 })
radio.send("hello")                        // bytes or a str; waits for TxDone
const p = radio.receive(2s)                // the packet, or no bytes after 2 s
if p.len() > 0 {
    print(p.text(), radio.rssi(), radio.snr())
}
```

Options: `freq` in Hz (137–1020 MHz: use the band allowed where you are), `sf` 6–12,
`bw` in Hz (7800 … 500000; 125000 by default), `cr` 5–8 (4/5 … 4/8), `power` in dBm
(2–20 through PA_BOOST, the antenna pin of the RFM9x and Ra-02 modules; `paBoost:
false` for the RFO pin, 0–14), `syncWord` (0x12; 0x34 is LoRaWAN's). Explicit header,
CRC on, 8 preamble symbols, the low-data-rate optimisation when a symbol is longer than
16 ms. `receive` listens in continuous mode (`available()` reads DIO0 when wired, the
IRQ register otherwise); `rssi()` / `snr()` are those of the last packet, `rssiNow()`
the channel's; `sleep()` / `standby()`. Point-to-point only (no LoRaWAN). **Built
only**: no module here.

### 31. Bluetooth Low Energy (ESP boards)

[`examples/31-ble.fg`](examples/31-ble.fg): the board advertises as `fogu-ble` with
two bytes of manufacturer data (a phone's BLE scanner shows it), prints its own
address, scans for 5 s and lists what it heard; a second board running the example
shows up in the list.

```fogu
mcu.ble.advertise({ name: "fogu-ble", data: [0xFF, 0xFF, 1, 2], interval: 100ms })
const n = mcu.ble.scan(5s)                 // listens; the devices heard, kept until the next scan
for i in 0..n {
    print(mcu.ble.deviceAddress(i), mcu.ble.deviceRssi(i), mcu.ble.deviceName(i), mcu.ble.deviceData(i))
}
mcu.ble.stop()
```

The runtime drives esp-radio's BLE controller with raw HCI commands (no host
stack): advertising as a beacon (`ADV_NONCONN_IND`; `connectable: true` sends
`ADV_IND`, but nothing answers a connection — no GATT), active scanning with the
advertising reports parsed for the name (AD types 0x08 / 0x09) and manufacturer data
(0xFF), up to 8 devices per scan with their RSSI and how often they were heard. A GATT
server or client (characteristics, notifications, a BLE "UART") needs a host stack
(`trouble-host` is asynchronous; `bleps` is unmaintained) and is not in this
runtime. BLE and Wi-Fi in one program are not combined (no coexistence set-up). The
ESP32's BT blob needs two Classic Bluetooth ROM hooks that esp-rom-sys's symbol list
leaves out: the tool adds them (`btrom.x`, the addresses from ESP-IDF's
`esp32.rom.ld`).

### 32. Zigbee with an XBee module

[`examples/32-zigbee.fg`](examples/32-zigbee.fg): a Digi XBee (Series 2 / 3, Zigbee or
802.15.4 firmware) in API mode on the board's spare UART; the self-test reads the
firmware version (`skip` without a module), the 64-bit address, PAN id and node name,
broadcasts a packet and listens for 5 s — a second board on the same PAN answers.

```fogu
const xbee = mcu.zigbee.xbee({ baud: 9600 })            // the spare UART's default pins
print(xbee.address(), xbee.at("ID"), xbee.at("NI").text())
xbee.send("0013A20040A1B2C3", "hello")                   // a 64-bit address (16 hex digits)
xbee.broadcast([1, 2, 3])
const p = xbee.receive(2s)                               // data, or no bytes after 2 s
if p.len() > 0 {
    xbee.reply("got it")                                 // to xbee.from()
}
xbee.setAt("NI", "sensor-3")                             // AT parameters (ATWR to keep them)
```

Frames: Transmit Request (0x10) with the Transmit Status (0x8B) waited for, Receive
Packet (0x90; the 802.15.4 firmware's 0x80 / 0x81 too, with their RSSI), AT Command
(0x08 / 0x88). The module's own set-up (coordinator / router / end device, PAN id,
API mode `ATAP 1`) is done once with XCTU or the `+++` command mode. Packets longer
than a `bytes` value are dropped. **Built only**: no module here.

### 33. Interrupts (a self-test)

[`examples/33-interrupts.fg`](examples/33-interrupts.fg): the LED pin is also an
interrupt source (a pin's own edges reach its interrupt on every chip here): 200
toggles are counted inside the ISR with the edge→handler latency measured with
`micros()`; an ISR→main queue; a pin interrupt switched off and on; a critical
section and masked interrupts; a polled handler's merged events; a 1 kHz timer
interrupt toggling the LED while the loop prints.

```fogu
const sensor = mcu.pin("D2").inputPullUp()
const pulses = mcu.isrQueue(16)              // trySend from the ISR, receive in the loop
fn onPulse() {                                // inside the interrupt: no waits, prints, I2C …
    pulses.trySend(mcu.micros())
}
sensor.onInterrupt("falling", onPulse, { immediate: true, priority: 1 })
print(sensor.pulseCount(), mcu.handled(onPulse), mcu.missed(onPulse))
sensor.off()                                  // and on(); detachInterrupt() removes it
mcu.critical(() => { total += pending })      // an atomic section (waits refused inside)
mcu.interrupts(false)                         // everything masked until interrupts(true)
```

**What an immediate handler may do**: read and write variables, pins, `micros()`,
`trySend` on an `isrQueue` / channel, `atomic` operations, `print` is refused
(it may block), as are `delay`, I2C / SPI / network / display calls, transitively
through the functions it calls (the compiler checks). A normal handler (no
`immediate`) runs at the next `delay` / `poll` with everything allowed; events that
arrive before it ran merge into one (`mcu.missed(h)` counts them). Timer interrupts:
`mcu.timer(period, h, { immediate: true })` (example 22). `priority` 0 (highest) .. 3
sets the NVIC priority on the STM32 and the RP2040 (one per interrupt line; the
RP2040 has a single GPIO interrupt); the ESP chips and the Uno ignore it (one
level for the GPIO interrupt / none), with that noted here rather than silently:
on those two the call is accepted and does nothing. `"low"` / `"high"` (level
interrupts) exist on the RP2040 and the ESP chips; after an event the level
interrupt is masked until `pin.on()` (it would fire again at once); the STM32's
EXTI and the Uno's pin-change interrupts see edges only (a compile-time error).

| Chip | Pins that can interrupt | Notes |
| --- | --- | --- |
| ATmega328P (Uno) | every pin (pin-change interrupts; D2 / D3 are also INT0 / INT1, used the same way) | the interrupt reads the pin when it runs: two edges within its latency (about 5 µs) cancel out, and so do the edges made inside a critical section |
| STM32 F1 / F4 | every pin, but one per pin number (PA5 and PB5 share EXTI line 5: the compiler refuses the second) | an edge that arrives while interrupts are masked is latched once (one event, not two) |
| RP2040 | every GPIO, edges and levels | one NVIC interrupt for all pins (`priority` applies to all) |
| ESP32-C3 / ESP32 | every GPIO, edges and levels | esp-hal's GPIO handler; `priority` ignored |

Measured on the **Uno** (example 33): edge → immediate handler at most 48 µs over
200 edges (the pin-change ISR plus the runtime's dispatch), 200 of 200 counted, a 1 kHz
immediate timer kept 1004 ticks in 503 ms while the loop printed.

### 34. What the scheduler guarantees (a self-test)

[`examples/34-rtos.fg`](examples/34-rtos.fg): a task that never waits cannot stop
the others (preemption at the 1 ms tick); a higher-priority task runs as soon as its
sleep ends, busy or not; a mutex held by the low busy task lends it the waiting high
task's priority (priority inheritance, with the lock handed straight to the waiter on
unlock); a periodic task with `delayUntil` keeps its period; a queue filled from a
timer interrupt and emptied in the loop; the CPU share of each task.

```fogu
fn sampler() {
    let next = mcu.millis()
    while true {
        next += 20
        mcu.delayUntil(next)      // the period holds, whatever the loop body took
        readings.trySend(sensor.read())
    }
}
const t = mcu.task(sampler, { priority: 2 })
print(t.cpu(), mcu.cpuMain())    // percent of the CPU since the first task started
```

The scheduler (RP2040, STM32, Uno — `tasks.rs`): the highest-priority ready task runs;
equals share the CPU in 1 ms slices; a wait (`delay`, `delayUntil`, `yield`, a
channel's `receive` / `send`, a mutex's `lock`) gives the CPU up at once, and so does
the main program's `delay` (it sleeps in 1 ms steps between its handler polls, so
lower-priority tasks run meanwhile). Every switch is one routine per CPU: the PendSV
exception on the Cortex-M (SysTick is the tick), a full-register frame on the Uno (the
Timer0 tick; `yield` builds the same frame and returns with `reti`). Prints and
template building hold preemption off for their duration, so output never interleaves.
Mutexes: a task that waits for a lock sleeps until the `unlock` hands it the lock
(the highest-priority waiter first — the task that just released it cannot take it
again first) and meanwhile the holder runs at the waiter's priority. ISR→task: an
immediate handler's `trySend` on a channel / `isrQueue` is safe (a critical section),
and the receiving task wakes at the next tick. Measured on the **Uno** (example 34):
a priority-3 task woke at most 1 ms late next to a busy priority-0 task and a spinning
main program, waited at most 3 ms for a lock the busy task held for about 3 ms,
a 20 ms periodic task's jitter stayed within 5 ms (the holder's section, which
inheritance lets run at the waiter's priority), 100 of 100 ISR values arrived; the
busy task got 25 % of the CPU, the main program 70 %. The ESP chips run on esp-rtos
(preemptive, its own mutex rules — no inheritance through its driver — and no CPU
accounting: those checks print `skip`). Costs: the Uno's tick saves 33 bytes of
registers on the running task's stack every millisecond (the default task stack is
192 bytes there; the sampler of example 24 uses 155 of them), the Cortex-M PendSV
frame is 68 bytes (minimum stack 512; a smaller `stack` is raised to it).

### 35. Pin gestures, bit operators and sized numbers

`examples/35-gestures-bits-sized.fg` watches the button three ways — a click and a
double click through the pin's interrupt, and every change of its level by sampling
(`{ interrupt: false }`) — keeps what happened as flags in one int (`flags |= CLICKED`,
`flags & DOUBLE != 0`, `flags &= ~(…)`) and counts in a `uint16`, with a `uint8`
checksum (`uint8(x)` keeps the low 8 bits).

```fogu
button.onClick(() => { clicks = uint16(clicks + 1); flags |= CLICKED })
button.onDblClick(() => { flags |= DOUBLE }, { window: 350ms })
button.onChange(() => { flags |= CHANGED }, { interrupt: false, debounce: 5ms })
```

It builds for every board (NUCLEO-F401RE: 6408 bytes of flash, 452 bytes of static
RAM; Uno: 7306 bytes, 300 bytes) and was run in the Uno and Pico emulators with simulated
presses (see [What was tested](#what-was-tested-and-how)); not on hardware yet.

### 36. Bit operators, sized numbers and char (a self-test)

`examples/36-bits-sized-selftest.fg` checks 29 results of the bit operators, their
precedence, the compound assignments, the sized conversions and annotations (against
the values Go gives on 32-bit ints) and of `char`, then binds a value outside its type
on purpose.
Real output (the Uno in avr8js; the same on the Pico in rp2040js):

```
29 ok, 0 failed

[fogu] runtime error at 36-bits-sized-selftest.fg:95: value out of range for its sized type (program stopped)
```

## Drivers

`drivers/` holds modules for common sensors, displays, motors and radios, written in
the same Fogu subset as a program: the equivalents of the usual Arduino libraries.
A program imports the ones it uses and they are compiled into the firmware with it:

```fogu
import mcu from "mcu"
import bme280 from "mcu/drivers/bme280"
```

What they share:

- **One device per module at a time.** `begin(...)` selects the device (the bus and
  address, or the pins) and checks it where the device can be checked.
- **Failures are return values; nothing stops the program.** `begin()` is `false` when
  nothing answers or another chip answers; `read()` is `false` when the reading failed
  and the last good values stay; a read of bytes is empty, a distance or light value
  `-1`. Where there are several reasons, `error()` (or `fault()`, `failure()`) says which,
  as a code the module exports (`dht.CHECKSUM`, `ds18b20.CRC`, …).
- **Values are ints in fixed units**, as the chips have no floats: hundredths of a
  degree (`2312` = 23.12 °C), hundredths of a percent, pascals, millivolts,
  microamperes, mg. Each module's header says which.
- Each module's header comment lists its functions, the wiring, the datasheet values
  it relies on (addresses, commands, timing, formulas) and what it does not do.

Some Arduino libraries need no driver here: debounced buttons are `pin.onPress` /
`onClick` / `onDblClick`, the MFRC522 and PN532 RFID readers are `mcu.rfid`, SX1276
LoRa radios `mcu.lora`, ILI9341 / ST7789 TFTs and XPT2046 touch `mcu.display` /
`mcu.touch` on the ESP boards (see [the `mcu` API](#the-mcu-api)).

### What each driver is, and how it was verified

**No driver has run on a real device.** "Simulator" means the driver test in
`tests/drivers/` passes on the host against simulated devices (below); "emulator" means
the test also passed as firmware in the rp2040js (Pico) and avr8js (Uno) emulators.

| Module | Device(s) | Interface | Instead of (Arduino) | Error paths in the tests | Simulator | Emulator | Hardware |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `ads1115` | ADS1115, ADS1015 ADC | I2C | Adafruit_ADS1X15 | absent, conversion that never ends | yes | 2026-11-16 version | no |
| `adxl345` | ADXL345 accelerometer | I2C | Adafruit_ADXL345 | absent, other chip | yes | — | no |
| `aht20` | AHT20 / AHT21 / AHT25 | I2C | Adafruit_AHTX0 | absent, busy, wrong CRC | yes | 2026-11-16 version | no |
| `at24c` | AT24C32 … AT24C512 EEPROM | I2C | (Wire by hand) | absent, write cycle that never ends, out of range | yes | — | no |
| `bh1750` | BH1750 light sensor | I2C | BH1750 | absent | yes | 2026-11-16 version | no |
| `bme280` | BME280, BMP280 | I2C | Adafruit_BME280 / _BMP280 | absent, other chip, busy; a fuzz test (no overflow for any calibration) | yes | 2026-11-16 version | no |
| `bmp180` | BMP180, BMP085 | I2C | Adafruit_BMP085 | absent, other chip, empty calibration | yes | — | no |
| `dht` | DHT11, DHT22 / AM2302 | 1 pin | DHT sensor library | no response, timeout, wrong checksum, out of range, line stuck | yes | — | no |
| `ds1307` | DS1307 clock | I2C | RTClib | absent, clock halted, not a date | yes | — | no |
| `ds18b20` (+ `onewire`) | DS18B20 thermometer | 1-Wire, 1 pin | OneWire + DallasTemperature | no presence, line low, wrong CRC, other family, out of range | yes | — | no |
| `ds3231` | DS3231 clock | I2C | RTClib | absent, oscillator stopped, not a date | yes | 2026-11-16 version | no |
| `encoder` | rotary encoder (KY-040, EC11) | 2 pins | Encoder | bounce, missed states, nothing connected | yes | — | no |
| `hc595` | 74HC595 shift registers | SPI or 3 pins | shiftOut() | write-only: arguments refused | yes | — | no |
| `hcsr04` | HC-SR04 distance | 2 pins | NewPing | no echo, out of range, line stuck | yes | — | no |
| `hd44780` | HD44780 character LCD, 4-bit | 6 pins | LiquidCrystal | write-only: arguments refused; the timing checked | yes | — | no |
| `ht16k33` | HT16K33 LED backpacks | I2C | Adafruit_LEDBackpack | absent | yes | — | no |
| `htu21d` | HTU21D, SHT21, Si7021 | I2C | Adafruit_HTU21DF | absent, busy, wrong CRC, timeout | yes | — | no |
| `hx711` | HX711 load-cell ADC | 2 pins | HX711 | not ready (timeout), DOUT stuck, a pulse stretched by an interrupt | yes | — | no |
| `ina219` | INA219 current / power | I2C | Adafruit_INA219 | absent, other chip | yes | 2026-11-16 version | no |
| `keypad` | 4×4 / 4×3 matrix keypad | 7–8 pins | Keypad | bounce, several keys | yes | — | no |
| `lcd` | HD44780 + PCF8574 backpack | I2C | LiquidCrystal_I2C | absent | yes | 2026-11-16 version | no |
| `max31855` | MAX31855 thermocouple | SPI | Adafruit_MAX31855 | absent, open, short to GND / VCC | yes | — | no |
| `max6675` | MAX6675 thermocouple | SPI | MAX6675 | absent, open, line stuck | yes | — | no |
| `max7219` | MAX7219 / MAX7221 7-segment and 8×8 | SPI | LedControl | write-only: arguments refused | yes | — | no |
| `mcp23017` | MCP23017 I/O expander | I2C | Adafruit_MCP23017 | absent | yes | 2026-11-16 version | no |
| `mcp3008` | MCP3008 / 3004 / 3208 / 3204 ADC | SPI | Adafruit_MCP3008 | absent | yes | — | no |
| `mcp4725` | MCP4725 DAC | I2C | Adafruit_MCP4725 | absent, EEPROM write that never ends | yes | — | no |
| `mpu6050` | MPU-6050 / 6500 / 9250 | I2C | Adafruit_MPU6050 | absent, other chip | yes | 2026-11-16 version | no |
| `nrf24l01` | nRF24L01+ radio | SPI + CE | RF24 | absent, line stuck, not acknowledged | yes | — | no |
| `pca9685` | PCA9685 16-channel PWM | I2C | Adafruit_PWMServoDriver | absent | yes | 2026-11-16 version | no |
| `pcf8574` | PCF8574 / PCF8574A I/O expander | I2C | PCF8574 | absent | yes | 2026-11-16 version | no |
| `servo` | hobby servos on the chip's PWM | 1 PWM pin | Servo | arguments refused | yes | — | no |
| `sht31` | SHT30 / SHT31 / SHT35 | I2C | Adafruit_SHT31 | absent, wrong CRC | yes | 2026-11-16 version | no |
| `ssd1306` | SSD1306 OLED 128×64, 128×32 | I2C | Adafruit_SSD1306 (text, bars) | absent | yes | 2026-11-16 version | no |
| `stepper` | A4988, DRV8825, TMC2208 step/dir | 2–3 pins | AccelStepper (DRIVER) | arguments refused | yes | — | no |
| `tm1637` | TM1637 4-digit display | 2 pins | TM1637Display | no acknowledge (absent) | yes | — | no |
| `uln2003` | 28BYJ-48 on a ULN2003 board | 4 pins | Stepper / AccelStepper | arguments refused | yes | — | no |
| `bits`, `font5x7` | helpers: BCD, CRC-8, 32-bit safe arithmetic; a 5×7 font | — | — | — | `bits` | 2026-11-16 version | — |

"Write-only" devices (shift registers, LED drivers, a parallel LCD with R/W on GND)
send nothing back, so a missing or wrongly wired one cannot be noticed: only what the
driver refuses itself is an error there.

**Emulator, 2026-11-16 version**: these tests passed in both emulators on 2026-11-16
(`bme280-fuzz` on the Pico only), for the drivers as they were then. The drivers were
changed after that (2026-11-18, see [Changes in 0.8.0](#changes-in-080)) and those runs
were not repeated: building firmware needs the Rust toolchain, which was not run for
this version. The other drivers have not run in an emulator.

**Not provided:**

- **WS2812 / NeoPixel LEDs.** Their bits are 0.4 / 0.8 µs pulses with ±150 ns of
  tolerance; pin calls of this Fogu subset take about a microsecond or more (several
  on the AVR), so a driver written in Fogu cannot make them. They need support in the
  runtime (`tool/`): the RP2040's PIO, the ESP's RMT, SPI-encoded bits, or
  cycle-counted assembly on the AVR.
- Several 1-Wire devices on one pin (no ROM search), and parasite power for the DS18B20.
- DHT11 temperatures below 0 °C: the newer DHT11 flag the sign, but how to read the
  value then differs between datasheet revisions; such a frame is refused.

### How the drivers are tested

Every driver has a test in `tests/drivers/`: `NAME.fg` (a program that uses the
driver, including its failures), `NAME.json` (the simulated devices: register maps,
measurements, faults such as a missing device, a wrong CRC, a busy or silent chip, a
stuck line) and `NAME.expected` (what the program must print, then the bus log and
what the simulated devices saw). The expected values were worked out from the
datasheets (worked examples, conversion tables, `tests/drivers/reference.py` for the
BME280 compensation), not copied from the driver's output.

```sh
cd libs/mcu
fogu tests/host/run.fg                          # every driver test on the host
fogu tests/host/run.fg dht lcd                  # some of them
fogu test tests/host                            # the same, as `fogu test` tests
sh tests/drivers/check.sh                       # compile check for six boards (Fogu → Rust)
sh tests/drivers/run.sh                         # in the emulators (needs the toolchain and bun)
```

- **Host simulator** (`tests/host/`): the test runs in the Fogu interpreter with a
  simulated `mcu` module. Time is a virtual microsecond clock (a pin call takes 2 µs
  there). The devices on plain pins (DHT, DS18B20, HC-SR04, HX711, A4988, 28BYJ-48,
  encoder, keypad, TM1637, HD44780) answer with the timing of their datasheets and log
  what the driver does outside it; the I2C and SPI devices keep registers and answer
  per their datasheets (an absent address is not acknowledged). It checks the
  driver's logic, its arithmetic and its protocol; it cannot show that a real chip is
  fast enough for a timing (the AVR margins are estimated in each driver's header),
  and its ints are 64-bit, so it does not catch a 32-bit overflow: that was
  checked by reading the arithmetic (and, for the BME280, by its fuzz test in the
  Pico emulator in the 2026-11-16 run).
- **Compile check** (`check.sh`): every driver, test and driver example goes through
  the compiler (`fogu-mcu rust`) for the NUCLEO-F401RE, Blue Pill, Pico, Uno, ESP32-C3
  and ESP32, with all of the subset's checks. No firmware is built.
- **Emulators** (`run.sh`): the test is built as firmware for the Pico and the Uno and
  run in rp2040js / avr8js against `tests/emu/devices.ts`. A test marked `// boards: host`
  runs on the host only (the emulators lack its device model).

Results for 0.8.0 (2026-11-18): host simulator 46 passed, 0 failed (`fogu test
tests/host`: 47 passed, the 46 and the clean-up); compile check 588 ok, 0
failed; emulators not run.

Results for 0.9.0 (2026-11-25, sized storage): host simulator 46 passed, 0 failed
(`fogu test tests/host`: 47 passed); compile check 588 ok, 0 failed; the tool's own
tests 87 passed; firmware built for the Uno and the Pico (sizes in
[Memory / data types](#memory--data-types)); emulators and boards not run.

Results for 0.9.1 (2026-11-30, the tool built on the language of Fogu 0.8.7; `defer` is
refused with a message): host simulator `fogu test tests/host` 47 passed; the tool's own
tests 87 passed; compile check, emulators and boards not run.

### Changes in 0.8.0

Every driver was reviewed against its datasheet (addresses, registers, commands,
initialization, timing, conversion formulas, 32-bit overflow) and given a test with
its failures. What changed:

- **New drivers**: adxl345, at24c, bmp180, dht, ds1307, ds18b20 with onewire,
  encoder, hc595, hcsr04, hd44780 (parallel LCD), ht16k33, htu21d, hx711, keypad,
  max31855, max6675, max7219, mcp3008, mcp4725, nrf24l01, servo, stepper, tm1637,
  uln2003; examples 48–75.
- **Fixes in the existing drivers**: `lcd` sent RS together with the rising edge of
  E (the HD44780 wants it set before E rises: three bytes per nibble now); `mpu6050`
  computed mg with a shift, which rounds negative values down while positive ones
  round toward zero (now `raw * 1000 / (16384 >> fs)`, the same both ways); `bh1750` halved a rounded value in the 0.5 lx mode
  (now `(raw * 5 + 6) / 12`); `ssd1306` set VCOMH to 0x40, which the datasheet does
  not define (now 0x20, its reset value), and accepted columns past the display;
  `bme280` gave 0 % humidity when the formula's intermediate went far past
  100 % (now 100 %, as Bosch's code clamps it), and now also reports a measurement
  that never finishes; `ads1115` reports a conversion that never
  finishes and limits the gain codes; `pca9685` limited the prescaler and the pulse
  length; `ds3231` documents what `set()` does on a DS1307 and gives the exact
  2038 limit of `unixTime()`; `bits.signed` overflowed at 31 bits; `bits.usSince`
  added for `micros()` differences across its wrap.
- **Fixes found by the review in the new drivers**: `onewire` waited 476 µs after
  the reset pulse instead of the 480 µs the datasheet asks; `dht.data()` could mix
  bytes of two frames after a timeout; `ds1307.daysSince1970` / `weekdayOf` read past
  their table for a month outside 1..12; `nrf24l01.listen()` straight after
  `powerDown()` did not wait for the crystal (1.5 ms); `stepper.begin()` could give
  one step too many on a pin that was an input with its pull-up; `ina219.power()`
  dropped the fraction of an ampere above 60 A.
- **Tests**: `tests/host/` runs every driver test without a chip, an emulator or
  the Rust toolchain; `tests/drivers/check.sh` compiles everything for six boards.

### A short example per driver

The examples `examples/37-…` to `75-…` are complete programs; these are the core lines.
Pin names are the Uno's (`D2`) or another board's where the header uses one; only the
names change between boards.

**ads1115** — 16-bit ADC
```fogu
if !ads1115.begin(mcu.i2c(), 0x48) { print("no ADS1115") }
if ads1115.read(0) { print(ads1115.millivolts()) }      // A0 against GND
```

**adxl345** — accelerometer
```fogu
if !adxl345.begin(mcu.i2c(), 0x53) { print("no ADXL345") }
if adxl345.read() { print(adxl345.x(), adxl345.y(), adxl345.z()) }   // mg: 0 0 1000 lying flat
```

**aht20** — temperature and humidity
```fogu
if !aht20.begin(mcu.i2c(), 0x38) { print("no AHT20") }
if aht20.read() { print(aht20.temperature(), aht20.humidity()) }     // 2312 = 23.12 °C, 4567 = 45.67 %RH
```

**at24c** — EEPROM
```fogu
if !at24c.begin(mcu.i2c(), 0x57, 4096, 32) { print("no EEPROM") }   // address, bytes, page size
at24c.write(0, [1, 2, 3, 4])                                        // waits until it is stored
print(at24c.read(0, 4).len())
```

**bh1750** — light
```fogu
if !bh1750.begin(mcu.i2c(), 0x23) { print("no BH1750") }
print(bh1750.lux())                                     // -1 when the sensor is silent
```

**bme280** — temperature, pressure, humidity (BMP280: without humidity)
```fogu
if !bme280.begin(mcu.i2c(), 0x76) { print("no BME280") }
if bme280.read() { print(bme280.temperature(), bme280.pressure(), bme280.humidity()) }
```

**bmp180** — pressure and temperature
```fogu
if !bmp180.begin(mcu.i2c()) { print("no BMP180") }
if bmp180.read() { print(bmp180.temperature(), bmp180.pressure()) }   // 2150 = 21.50 °C, Pa
```

**dht** — DHT11 / DHT22
```fogu
dht.begin(mcu.pin("D4"), dht.DHT22)                     // or dht.DHT11
if dht.read() { print(dht.temperature(), dht.humidity()) } else { print("error", dht.error()) }
```

**ds1307** — real-time clock with RAM
```fogu
if !ds1307.begin(mcu.i2c()) { print("no DS1307") }
if ds1307.lostPower() { ds1307.set(2026, 11, 18, 14, 30, 0) }
if ds1307.read() { print(ds1307.hour(), ds1307.minute(), ds1307.second()) }
```

**ds18b20** — 1-Wire thermometer
```fogu
if !ds18b20.begin(mcu.pin("D4")) { print("no DS18B20, error", ds18b20.error()) }
if ds18b20.read() { print(ds18b20.temperature()) }      // 2506 = 25.06 °C
```

**ds3231** — real-time clock
```fogu
if !ds3231.begin(mcu.i2c()) { print("no DS3231") }
if ds3231.lostPower() { ds3231.set(2026, 11, 18, 14, 30, 0) }
if ds3231.read() { print(ds3231.unixTime(), ds3231.temperature()) }
```

**encoder** — rotary encoder
```fogu
encoder.begin(mcu.pin("D2"), mcu.pin("D3"))             // A (CLK), B (DT)
encoder.watch()                                         // decode in the pins' interrupts
loop {
    if encoder.delta() != 0 {
        print(encoder.position())
    }
    mcu.delay(20ms)
}
```

**hc595** — shift registers
```fogu
hc595.begin(mcu.spi({ cs: "D10" }), 2)                  // two chips: 16 outputs
hc595.write(15, true)                                   // QH of the second chip
```

**hcsr04** — ultrasonic distance
```fogu
if !hcsr04.begin(mcu.pin("D7"), mcu.pin("D8")) { print("no HC-SR04") }   // TRIG, ECHO
print(hcsr04.read(), "mm")                              // -1: nothing in range, or no sensor
```

**hd44780** — character LCD on six pins
```fogu
//            RS              E               D4             D5             D6             D7
hd44780.begin(mcu.pin("D12"), mcu.pin("D11"), mcu.pin("D5"), mcu.pin("D4"), mcu.pin("D3"), mcu.pin("D2"), 16, 2)
hd44780.text(0, 0, "Hello")
```

**ht16k33** — LED backpack
```fogu
if !ht16k33.begin(mcu.i2c(), 0x70) { print("no HT16K33") }
ht16k33.number(1234)
ht16k33.show()                                          // nothing changes before show()
```

**htu21d** — temperature and humidity
```fogu
if !htu21d.begin(mcu.i2c()) { print("no HTU21D") }
if htu21d.read() { print(htu21d.temperature(), htu21d.humidity()) }
```

**hx711** — load cell
```fogu
if !hx711.begin(mcu.pin("D3"), mcu.pin("D2")) { print("no HX711") }   // DOUT, PD_SCK
hx711.tare(8)
hx711.setScale(430000, 1000)                            // 430 000 counts are 1000 g (your calibration)
if hx711.read() { print(hx711.value(), "g") }
```

**ina219** — current and power
```fogu
if !ina219.begin(mcu.i2c(), 0x40, 100) { print("no INA219") }   // 100 mΩ shunt
if ina219.read() { print(ina219.busVoltage(), ina219.current(), ina219.power()) }   // mV, µA, mW
```

**keypad** — matrix keypad
```fogu
keypad.begin(mcu.pin("D9"), mcu.pin("D8"), mcu.pin("D7"), mcu.pin("D6"),   // rows 1..4
             mcu.pin("D5"), mcu.pin("D4"), mcu.pin("D3"), mcu.pin("D2"))   // columns 1..4
loop {
    const k = keypad.key()                              // "" or the key just pressed
    if k != "" {
        print(k)
    }
    mcu.delay(10ms)
}
```

**lcd** — character LCD with an I2C backpack
```fogu
if !lcd.begin(mcu.i2c(), 0x27, 16, 2) { print("no LCD") }   // 0x3F with a PCF8574A
lcd.text(0, 0, "Hello")
```

**max31855** — thermocouple
```fogu
if !max31855.begin(mcu.spi({ cs: "D10" })) { print("no MAX31855") }
if max31855.read() { print(max31855.temperature()) } else if max31855.fault() == max31855.FAULT_OPEN { print("open") }
```

**max6675** — thermocouple
```fogu
if !max6675.begin(mcu.spi({ cs: "D10" })) { print("no MAX6675") }
if max6675.read() { print(max6675.temperature()) } else if max6675.open() { print("open") }
```

**max7219** — 7-segment digits and 8×8 matrices
```fogu
max7219.begin(mcu.spi({ cs: "D10" }), 1)                // one module
max7219.number(0, -1234)
```

**mcp23017** — 16 extra pins
```fogu
if !mcp23017.begin(mcu.i2c(), 0x20) { print("no MCP23017") }
mcp23017.output(0)
mcp23017.write(0, true)
```

**mcp3008** — 8-channel ADC
```fogu
mcp3008.begin(mcu.spi({ cs: "D10" }), mcp3008.MCP3008)
const raw = mcp3008.read(0)                             // -1 = no answer
print(mcp3008.millivolts(raw, 5000))
```

**mcp4725** — DAC
```fogu
if !mcp4725.begin(mcu.i2c(), 0x62) { print("no MCP4725") }
mcp4725.write(2048)                                     // half the supply
```

**mpu6050** — accelerometer and gyroscope
```fogu
if !mpu6050.begin(mcu.i2c(), 0x68) { print("no MPU-6050") }
if mpu6050.read() { print(mpu6050.ax(), mpu6050.gz()) }
```

**nrf24l01** — 2.4 GHz radio
```fogu
if !nrf24l01.begin(mcu.spi({ cs: "D10" }), mcu.pin("D9"), 8) { print("no nRF24L01+") }   // CE, 8-byte packets
nrf24l01.setTxAddress([0x31, 0x4E, 0x6F, 0x64, 0x65])
if !nrf24l01.send([1, 2, 3]) { print("not acknowledged") }
```

**pca9685** — 16 PWM channels, servos
```fogu
if !pca9685.begin(mcu.i2c(), 0x40) { print("no PCA9685") }
pca9685.frequency(50)
pca9685.servo(0, 90)
```

**pcf8574** — 8 extra pins
```fogu
if !pcf8574.begin(mcu.i2c(), 0x20) { print("no PCF8574") }
pcf8574.write(0, false)
print(pcf8574.read(7))
```

**servo** — a servo on the chip's PWM
```fogu
const s = mcu.pwm("D9", { freq: 50 })
servo.write(s, 90)                                      // 544..2400 µs for 0..180°, as Arduino's Servo
```

**sht31** — temperature and humidity
```fogu
if !sht31.begin(mcu.i2c(), 0x44) { print("no SHT31") }
if sht31.read() { print(sht31.temperature(), sht31.humidity()) }
```

**ssd1306** — OLED
```fogu
if !ssd1306.begin(mcu.i2c({ freq: 400000 }), 0x3C, 64) { print("no display") }
ssd1306.text(0, 0, "Hello")
```

**stepper** — step / direction drivers
```fogu
stepper.begin(mcu.pin("D2"), mcu.pin("D3"))             // STEP, DIR
stepper.speed(800)
stepper.acceleration(2000)
stepper.move(1600)                                      // blocks until done
```

**tm1637** — 4-digit display
```fogu
if !tm1637.begin(mcu.pin("D2"), mcu.pin("D3")) { print("no display") }   // CLK, DIO
tm1637.clock(12, 34, true)
```

**uln2003** — 28BYJ-48 geared stepper
```fogu
uln2003.begin(mcu.pin("D8"), mcu.pin("D9"), mcu.pin("D10"), mcu.pin("D11"), true)   // IN1..IN4, half steps
uln2003.move(4096)                                      // one turn of the output shaft
```

## Supported Fogu subset

Types: **int** (32-bit signed), **bool**, **duration** (whole milliseconds, `500ms`),
**str** (up to 64 bytes by value, 32 on the AVR; `--text N` up to 255), **bytes** (up
to 64 bytes by value, 32 on the AVR; `--bytes N` up to 255), **pin**, **adc**, **pwm**,
**i2c**, **spi**, **display**, **touch**, **widget**, **sd**, **file**, and the network handles **tcp**, **udp**,
**request**, **response**, **websocket**, **mqtt**, **espnow**.

| Do | Notes |
| --- | --- |
| `let` / `const`, optional `: int` / `: bool` / `: duration` / `: str` / `: bytes` / `: pin` / … | Top-level variables become globals (visible in functions). `const` cannot be assigned. |
| `"text"`, `` `n = ${n}` ``, `a + b`, `==`, `!=` on strings | A `str` value; a longer one stops the program with a message (raise it with `--text N`). |
| `s.len()`, `isEmpty`, `startsWith`, `endsWith`, `contains`, `indexOf`, `slice(a, b)`, `trim`, `toUpperCase`, `toLowerCase`, `bytes()`; `len(s)`, `int(s)`, `str(x)`, `b.text()` | Byte-based (ASCII); `int("x")` stops the program. |
| `+ - * / % **`, unary `-`, `== != < <= > >=`, `&& \|\| !`, `+=` etc. | Overflow and division by zero **stop the program** with a message, as in Fogu. |
| `& \| ^ ~ << >>`, `&= \|= ^= <<= >>=` | Bits of ints (32-bit two's complement), with Fogu's precedence: `flags & MASK != 0` needs no parentheses. `>>` keeps the sign; a shift by 32 or more shifts everything out; a negative count stops the program. They compile to single instructions. |
| `char` | **One character**: `let c: char = "A"` (a str of any other length stops the program with `a char is exactly one character`), `char(65)` (a code 0..255) or `char(s)`, and `s.code()` for the code of a text's first character. |
| `int8 int16 int32 uint8 uint16 uint32 byte rune` (short: `i8 i16 i32 u8 u16 u32`) as types and conversions | **Sized numbers.** An annotation is a range, checked where the value is bound (`let n: uint8 = v`, a `uint8` parameter or result): outside it the program stops with `value out of range for its sized type`. A top-level variable is also **stored in that size** (1, 2 or 4 bytes) and every later write to it is checked the same way; see [Memory / data types](#memory--data-types). A conversion keeps the low bits: `uint8(300) == 44`, `int8(200) == -56`. An int has 32 bits here, so `uint32` / `uint` hold 0..2147483647 and `int64`, `uint64`, `float32`, `float64` (and `i64 u64 f32 f64`) are compile errors. |
| duration arithmetic | `d + d`, `d - d`, `d * n`, `n * d`, `d / n`, `d / d` → int, comparisons. |
| `[1, 2, 0xFF]`, `b[i]`, `b[i] = x`, `b.len()`, `b.push(x)`, `b.text()`, `for x in b`, `mcu.bytes(n)`, `a == b` | A `bytes` value; each element is checked to be 0..255, an index out of range stops the program. `push` needs a `let`. `==` / `!=` compare length and content. |
| `if` / `else if` / `else`, `while`, `loop`, `for i in a..b`, `break`, `continue` | Conditions must be `bool`. |
| `fn name(a, b: bool): int { … }`, `return` | Unannotated parameters are `int`. The return type is inferred, except for **recursive** functions, which need `: T`. Functions may be called before their declaration. |
| `pin.onPress(handler)`, `mcu.every(1s, handler)`, … | A handler is a top-level `fn` without parameters or `() => { … }` (the only place an arrow function is allowed). Network handlers take one parameter: `(req) => { … }`. |
| `print(a, b, …)`, `` `n = ${n}` `` | Values separated by spaces, then CR LF. |
| `import mcu from "mcu"`, `import { delay, pin } from "mcu"` | The only module. |

| Don't | Instead |
| --- | --- |
| floats (`1.5`) | ints in smaller units: millivolts, milliseconds, `pwm.duty(50)` (`error: floats are not supported`) |
| `if n { … }` on an int | `if n != 0 { … }` (Fogu treats `0` as truthy; here it is a compile error) |
| lists, maps, structs, interfaces | `bytes` for byte data; separate variables, functions |
| closures outside handlers, nested functions, default or variadic parameters | top-level `fn` |
| `match`, `nil` / `??` / `?.`, `?` error propagation, destructuring | `if` / `else if` |
| channels, `fg` tasks, `select` | `mcu.every` and `onPress` (example 12), or the `millis()` pattern of example 6 |
| other imports, the standard library | — |

Each unsupported construct is a compile error with the file and line, for example
(real output):

```
error: float.fg:2: floats are not supported (ints are 32-bit; use ints, e.g. millivolts instead of volts)
error: truthy.fg:3: the condition of 'if' must be a bool, not int (write e.g. 'x != 0')
error: strerr.fg:2: cannot apply '+' to str and int
error: imm.fg:2: mcu.delay cannot be used in an immediate handler (in 'slow', called by the handler): it runs inside the interrupt (use a normal handler, which runs at delay/poll)
```

## Memory / data types

On a microcontroller the type of a value is its RAM. Since 0.9.0 a **top-level
variable with a sized annotation is stored in that size** (before, every int was a
32-bit cell and the annotation only checked the first value):

| Data | Use | What it costs |
| --- | --- | --- |
| a top-level number with a known range (address, register shadow, calibration value, error code, small counter) | `let n: uint8 = 0` — `int8` / `uint8` / `byte`, `int16` / `uint16`, `uint32`, or the short names `i8 u8 i16 u16 i32 u32` | **1, 2 or 4 bytes** of static RAM (`static mut g_n: u8`). Reads widen to the 32-bit int all the arithmetic uses. |
| any other number, and every local variable and parameter | `int` (or no annotation) | 4 bytes; a local lives in a register or on the stack, so a sized annotation there is a range check only. |
| a constant (address, register number, mask, limit) | `const NAME = 0x76`, with or without a sized annotation | **0 bytes of RAM** in a module: a compile-time constant. |
| bytes that change (I2C / SPI / UART buffers, frames, samples 0..255) | `bytes`: `[1, 2, x]`, `mcu.bytes(n)`, `bus.read(addr, n)` | 1 byte per element, in a value of fixed capacity (64 bytes, 32 on the AVR; `--bytes N` sets it for the whole program). |
| bytes that never change (fonts, lookup tables, init sequences) | `mcu.table([…])` | 0 bytes of RAM, 1 byte of flash per element (program memory on the AVR). |
| text | `str` | 1 byte per character, fixed capacity (`--text N`). |

**Writes are checked.** A sized top-level variable never holds a value outside its
type: `n = v`, `n += v` and the declaration stop the program with `value out of
range for its sized type` (and the line) when the value does not fit — nothing is
truncated silently; use a conversion (`uint8(v)` keeps the low 8 bits) to truncate
on purpose. The check is left out where the compiler can tell that the value fits:
a constant in range, a variable or constant of the same or a narrower sized type,
the result of a function declared with such a result, a conversion, an element of a
`bytes` value or a table, `x & MASK`. This is the one difference from before for a
program that already used sized top-level variables: an assignment of a value
outside the type used to be stored, and now stops the program. (The Fogu interpreter
on a PC does not check such an assignment.)

Still compile errors: `int64` / `uint64` / `i64` / `u64` (an int has 32 bits),
the float types (`float32`, `float64`, `f32`, `f64`) and every `list<…>` annotation
(the subset has no lists: use `bytes`). The Mbed OS backend (`fogu mcu mbed`)
accepts the short names too, but still keeps every int in 32 bits.

### What it saves

`fogu mcu build`, 2026-11-25, flash / static RAM in bytes, 0.8.1 → 0.9.0 (the tool
and the drivers of each version). Uno = ATmega328P (2 KB of RAM), Pico = RP2040.

| Program | Uno before | Uno now | Pico before | Pico now |
| --- | --- | --- | --- | --- |
| `examples/39-light-bh1750.fg` | 5284 / 79 | 5284 / 79 | 20516 / 1516 | 20452 / 1512 |
| `examples/37-bme280-weather.fg` | 14380 / 231 | 13812 / 189 | 25256 / 1612 | 25272 / 1568 |
| `examples/40-motion-mpu6050.fg` | 7168 / 107 | 6828 / 90 | 21820 / 1548 | 21692 / 1524 |
| `examples/50-pressure-bmp180.fg` | 10174 / 182 | 9634 / 162 | 23620 / 1556 | 23412 / 1536 |
| `examples/74-tm1637-display.fg` | 6688 / 154 | 6386 / 139 | — | — |
| `examples/35-gestures-bits-sized.fg` (no source change) | 7302 / 300 | 6930 / 280 | 22576 / 1676 | 22308 / 1668 |
| `tests/drivers/bme280.fg` | 17356 / 381 | 16540 / 330 | 27456 / 1760 | 27512 / 1708 |
| `tests/drivers/lcd.fg` | 9256 / 155 | 8670 / 117 | 23628 / 1536 | 23300 / 1516 |

Over the 131 builds of the driver examples and driver tests for these two boards:
static RAM is lower in 71 and never higher, 864 bytes less in all; flash is 12,656
bytes less in all and higher in 8 builds (by 8 to 56 bytes, on the Pico, where RAM
went down; and `tests/drivers/ht16k33-absent.fg` on the Uno: +42 bytes of flash with
the same RAM, while `tests/drivers/ht16k33.fg` loses 3 bytes of RAM and 56 of flash).
A program whose source has no sized top-level variable builds to the same bytes as
before. On the 8-bit AVR a narrower variable is also less code, which is why flash
went down there.

### Driver state that was typed

Only where the range comes from the hardware (or from the check the driver already
makes before the write) and a build showed less RAM. Names, functions and signatures
are unchanged. "Uno RAM" is the driver's test (`tests/drivers/NAME.fg`), before → now.

| Driver | State and type | Why the range holds | Uno RAM |
| --- | --- | --- | --- |
| `bme280` | `addr`, `osT`, `osP`, `osH`, `h1`, `h3`: `uint8`; `t1`, `p1`: `uint16`; `t2`, `t3`, `p2`…`p9`, `h2`, `h4`, `h5`: `int16`; `h6`: `int8` | 7-bit I2C address; oversampling clamped to 1..5; dig_T1/P1 unsigned 16-bit, dig_T2…P9/H2 signed 16-bit, dig_H1/H3 unsigned 8-bit, dig_H4/H5 signed 12-bit, dig_H6 signed 8-bit (datasheet table 16) | 381 → 330 |
| `bmp180` | `oss`: `uint8`; `ac1`…`ac3`, `b1`, `b2`, `mc`, `md`: `int16`; `ac4`…`ac6`: `uint16` | oversampling checked 0..3; the calibration words of the datasheet | 253 → 233 |
| `mpu6050` | `addr`, `chip`, `accelFs`, `gyroFs`: `uint8` | I2C address; WHO_AM_I byte; full-scale codes 0..3 | 214 → 202 |
| `tm1637` | `s0`…`s3`, `level`: `uint8`; `waitUs`: `uint16` | segment bytes (checked 0..255); brightness checked 0..7; bit delay checked 1..1000 | 133 → 116 |
| `lcd` | `addr`, `cols`, `lines`, `light`, `control`: `uint8` | I2C address; size checked (≤ 40 × 4); backlight and control bits of one byte | 155 → 117 |
| `hd44780` | `cols`, `lines`, `control`: `uint8` | as `lcd` | 159 → 156 |
| `mcp23017` | `addr`: `uint8`; `dir`, `pull`, `latch`: `uint16` | 16 pins, pin checked 0..15, `value & 0xFFFF` | 94 → 85 |
| `pcf8574` | `addr`, `latch`: `uint8` | 8 pins, pin checked 0..7, `value & 0xFF` | 86 → 80 |
| `nrf24l01` | `size`, `rfSetup`, `outFailure`, `outRetries`: `uint8` | payload checked 1..32; RF_SETUP is one register byte; failure codes 0..3; retry count `& 0x0F` | 501 → 489 |
| `dht` | `kind`, `err`: `uint8`; `waitMs`: `uint16` | type 11 or 22 (checked); error codes 0..4; 1000 or 2000 | 272 → 264 |
| `ads1115` | `addr`, `pga`: `uint8` | I2C address; gain code 0..5 | 90 → 84 |
| `ssd1306` | `addr`, `pages`: `uint8` | I2C address; height 32 or 64 → 4 or 8 pages | 136 → 130 |
| `mcp3008` | `width`, `inputs`: `uint8` | 10 or 12 bits; 4 or 8 inputs | 189 → 183 |
| `uln2003` | `stride`, `state`: `uint8` | 1 or 2; phase `& 7` | 132 → 126 |
| `ht16k33` | `addr`, `blinkRate`: `uint8` | I2C address; rate checked 0..3 | 146 → 143 |
| `onewire`, `ds18b20` | `err`: `uint8` (onewire); `res`: `uint8` (ds18b20) | error codes 0..3; resolution 9..12 | 236 → 230 (ds18b20 test) |
| `hx711` | `err`: `uint8` | error codes 0..3 | 140 → 137 |
| `max31855` | `outFault`: `uint8` | fault bits `& 0x07` | 269 → 266 |
| `bh1750`, `ina219`, `pca9685`, `at24c`, `adxl345`, `mcp4725` | `addr`: `uint8` | 7-bit I2C address | 3 bytes less each (bh1750 83 → 80) |

An I2C address is stored in a `uint8` now: `begin(bus, address)` with an address
outside 0..255 (never a valid one) stops the program with the range error where it
used to report "no device".

Tried and taken back, because the build did not justify it: the time fields of
`ds1307` / `ds3231` (`uint8` / `uint16`: 5 bytes less in the examples but 7–9 bytes
**more** static RAM in the driver tests on the Uno, and up to 488 bytes more flash)
and the address of `aht20` / `sht31` (3 bytes of RAM for 42–112 bytes of flash on
the Uno). Left as `int` on purpose: measurement results (32-bit values), positions,
times and speeds of the steppers, values that come straight from a parameter the
driver does not check, and every function parameter and result (typing those would
make calls that work today stop).

On the host (`fogu test tests/host`) the same sources run in the interpreter, where
a `bytes` value is a `buffer` and a sized scalar annotation is a check at the
declaration; the results are the same as before (47 passed) and a driver test peaks
at about 27 MB, nearly all of it the interpreter and the simulator.

## Reference

### Commands

Every command is `fogu mcu <command>`; it runs the library's `fogu-mcu` tool, so
`fogu-mcu <command>` is the same thing.

| Command | What it does |
| --- | --- |
| `fogu mcu boards [--platform mbed\|arduino\|pico\|esp\|stm32]` | Board profiles and chips, all or one platform's (see [Boards](#boards)). |
| `fogu mcu toolchain [board\|chip\|all]` | What each board needs to build and whether it is installed. |
| `fogu mcu toolchain install <board\|chip\|all>` | Installs it: the Rust target, the nightly toolchain with `rust-src` (AVR), or `espup` and the Xtensa toolchain (ESP32). |
| `fogu mcu ports` | Serial ports (ST-Link VCP, CH340, CP210x, FTDI, PL2303, Arduino, Espressif, Raspberry Pi recognised), ST-Link drives and RPI-RP2 drives. |
| `fogu mcu build app.fg [--board B] [--chip C] [--console usb\|uart] [build options] [-o out] [-v]` | Compiles; prints flash/RAM use and the vector table / reset vector / ESP layout (on the ESP also the code-and-data size). Writes the files next to `app.fg` unless `-o` is given. `--console` moves `print` between the chip's USB and the UART on the Pico and the ESP32-C3 boards. Build options: below. |
| `fogu mcu rust app.fg [--board B]` | Prints the generated Rust (`main.rs`). |
| `fogu mcu mbed app.fg [--board B] [-o dir] [--print]` | Writes an Mbed OS 6 project in C++ for a board of the `mbed` platform (see [Mbed OS projects](#mbed-os-projects-fogu-mcu-mbed)). |
| `fogu mcu inspect file [--board B]` | Segments; vector table, boot2 CRC (Pico), reset vector (AVR) or ESP image layout; HEX round trip. Takes `.hex`, `.bin`, `.uf2`, `.elf`. |
| `fogu mcu flash file [--board B] [--port P] [--drive D] [--baud N] [--no-verify] [--go] [--mass-erase] [--unprotect] [--fill]` | Flashes the board the way it is flashed (below). Takes `.fg` too (builds first). Without `--port` the tool uses the one USB serial port that looks like the board (an Arduino or a CH340 / CP210x / FTDI / PL2303 adapter for the Uno and the STM32 bootloader; those or the C3's USB-Serial-JTAG for the ESP boards) and names it; two candidates or none is an error that lists the ports. A port another program holds is retried for 3 s. Writes are read back and compared (`--no-verify` skips that on the Uno, the STM32 bootloader and the ESP). `--unprotect` and `--fill`: [Flashing each board](#flashing-each-board). |
| `fogu mcu detect [--board B] [--port P]` | Asks the board's bootloader (the port is found as for `flash`): STM32 chip ID and flash size; ATmega signature and bootloader version; ESP chip, revision, flash size, MAC; Pico: the RPI-RP2 drive's `INFO_UF2.TXT`. |
| `fogu mcu monitor [--port P] [--seconds N] [--board B] [--send TEXT] [--send-after S]` | Prints what the board sends (115200 8N1). Ctrl+C stops. `--send` types `TEXT` once (`\n` is a newline) after `--send-after` seconds (default 1). |
| `fogu mcu run app.fg [--board B] [--port P] [--drive D] [--flash-port P] [--console usb\|uart] [--seconds N] [--send TEXT]` | `build` + `flash` + `monitor`. Also takes `.hex`/`.bin`/`.uf2`. On a Pico with the USB console it reboots a running program into BOOTSEL by itself (1200 baud touch). |
| `fogu mcu path` | Where the library and the tool are. |
| `fogu mcu update` | Installs the latest `mcu` library. |
| `fogu mcu help` | All options of the tool. |

**Build options** (`build`, `rust`, `run`, `flash app.fg`):

| Option | What it does |
| --- | --- |
| `--clock MHz` | Core clock. Default: the PLL at the chip's maximum (STM32F401 84, F411 100, F1 72 with the 8 MHz crystal or 64 from HSI/2, RP2040 125). `--clock 16` (STM32F4) / `--clock 8` (F1) runs from the internal HSI without the PLL, `--clock 12` (RP2040) from the crystal without the PLL; other values: F4 25..84/100, F1 16..64 in steps of 4 or 72, RP2040 13..133 (the tool finds the PLL dividers). Not on the AVR (16 MHz crystal) or the ESP chips (esp-hal sets the maximum). |
| `--boot2 NAME` | RP2040 boards with another flash chip: `w25q080` (Pico, default), `generic_03h` (any SPI flash, slower), `is25lp080`, `w25x10cl`, `at25sf128a`, `gd25q64cs` (the second-stage bootloaders of the Pico SDK, from `rp2040-boot2`). |
| `--bytes N` | Capacity of a `bytes` value, 1..255 (default 64; 32 on the AVR). |
| `--text N` | Capacity of a `str`, 1..255 (default 64; 32 on the AVR). |
| `--tx-queue N`, `--rx-queue N` | Console transmit / receive queues, powers of two (default 256 / 128; 64 / 32 on the AVR). Up to 16384, on the AVR up to 256 (its 8-bit indices are read without a lock). |

### The `mcu` API

| Call | Result |
| --- | --- |
| `mcu.pin("PA5")` | a pin (names per chip; checked at compile time; the console pins are refused) |
| `mcu.led()`, `mcu.button()` | the board's user LED / button pin |
| `pin.output()` | configures a push-pull output, returns the pin |
| `pin.input()`, `pin.inputPullUp()`, `pin.inputPullDown()` | configures an input, returns the pin (the ATmega328P has no pull-downs: compile error) |
| `pin.high()`, `pin.low()`, `pin.toggle()`, `pin.write(b)` | drive an output |
| `pin.read()` | `bool` (level of the pin) |
| `pin.onPress(h)`, `pin.onRelease(h)` | `h` runs after a debounced (30 ms) press / release of a button wired to GND (the pin gets a pull-up) |
| `pin.onEdge("rising" \| "falling" \| "both", h)` | `h` runs after that edge (no debounce) |
| `pin.onChange(h, { interrupt = true, debounce = false })` | `h` runs when the pin's level changes, either way. `debounce: true` (20 ms) or a time (`debounce: 5ms`) ignores bounce |
| `pin.onClick(h, { interrupt = true, debounce = 20ms })` | `h` runs after a click: a button wired to GND (the pin gets a pull-up) was pressed and released, debounced |
| `pin.onDblClick(h, { interrupt = true, window = 400ms })` | `h` runs after two clicks within `window` |
| `{ interrupt: false }` on those three | the pin is **sampled** at every `mcu.delay` / `mcu.poll` instead of using its interrupt: any pin works, no interrupt line is taken (on the STM32 two pins with the same number, e.g. PA5 and PB5, cannot both interrupt — the second one can be watched this way). With the interrupt (the default) the gesture is recognized inside the interrupt, so nothing is lost while the program is busy; `{ immediate: true }` then also runs the handler there |
| `…, { immediate: true }` | the handler runs inside the interrupt ([details](#12-events-button-presses-and-a-timer-while-the-main-loop-runs)) |
| `mcu.every(1s, h)` | `h` runs every period (at poll points; millisecond periods) |
| `mcu.timer(period, h, { oneShot, immediate })` → `timer` | a **hardware** timer: `period` is a duration (`1ms`) or an int of microseconds (`500`); `immediate: true` runs `h` inside the timer interrupt (the rules of immediate handlers); `t.cancel()`, `t.restart()`, `t.running()`, `t.count()`, `t.period()`, `t.setPeriod(p)`; up to 8 timers on one alarm per chip |
| `mcu.spawn(fn, { core: 1, stack })` → bool, `mcu.cores()`, `mcu.coreId()`, `mcu.coreRunning()` | runs a top-level `fn` on the **second core** of the ESP32 (CYD) or the RP2040 (`spawn` returns false on the one-core chips; `cores()` says how many). Core 1 may use pins, waits, math, `print`, channels, atomics and mutexes; the compiler refuses the display, the buses, the network, the card, the flash store, the widgets and handler registration there, and refuses a plain `let` global that both cores touch |
| `mcu.channel(capacity, "int" \| "str" \| "bytes")` → `ch.send(v)`, `ch.trySend(v)`, `ch.receive()`, `ch.tryReceive()`, `ch.available()`, `ch.full()`, `ch.count()` | a queue of up to 16 values from one core (or a handler) to the other; `send` / `receive` wait (the main core runs its handlers meanwhile) |
| `mcu.atomic(v)` → `a.get()`, `a.set(v)`, `a.add(d)`, `a.sub(d)`, `a.increment()`, `a.decrement()` | an int both cores and handlers may change |
| `mcu.mutex()` → `m.lock()`, `m.tryLock()`, `m.unlock()`, `m.locked()` | a lock around a sequence of operations |
| `mcu.task(fn, { stack, priority, name })` → `task`, `fg fn()` | runs a top-level `fn` as a **task** with its own stack (2 KB by default, 192 bytes on the Uno, up to 8 tasks, 3 on the Uno). **Preemptive on every chip**: priorities 0..3 (the main program is 1), 1 ms time slices among equals, waits that free the CPU — esp-rtos on the ESP chips, the runtime's own scheduler on the RP2040, STM32 and ATmega328P (example 34). Shared variables between tasks want `mcu.atomic` / `mcu.mutex` / channels. `t.stop()`, `t.running()`, `t.name()`, `t.stackUsed()` / `stackSize()` / `switches()` (the high-water mark; not reported by esp-rtos) |
| `mcu.yield()`, `mcu.tasks()`, `mcu.taskInfo(i)`, `mcu.tasksSupported()` | let the others run; the count; a line per task (name, state, stack, switches, CPU %) |
| `mcu.delayUntil(ms)`, `t.cpu()`, `mcu.cpuMain()` | wait until `millis()` reaches `ms` (a periodic task's next slot, no drift); a task's CPU share since the scheduler started, and the main program's (−1 on the ESP chips) |
| `mcu.elapsed(since)`, `mcu.delayMicros(n)` | ms since a `millis()` value; a microsecond wait (handlers run meanwhile when it is longer than 1.5 ms) |
| `mcu.poll()` | runs the handlers of the events so far; `delay`/`delayMs` do this by themselves |
| `mcu.delay(500ms)` / `mcu.delayMs(n)` / `mcu.delayUs(n)` | wait (the chip idles between ticks where it can); handlers run meanwhile, except in waits under 1.5 ms |
| `mcu.millis()`, `mcu.micros()` | ms / µs since start (int; wrap after about 24 days / 71 minutes) |
| `mcu.temperature()`, `mcu.temperature({ offset, gain })` | the internal sensor, °C (not on the ESP32); with a calibration: reading × `gain` / 1000 + `offset` (measure two temperatures to find them) |
| `mcu.adc(pin \| "temp" \| "vref" \| "analog0")`, `mcu.analog(pin, { samples, resolution, range })` → `adc.read()`, `adc.millivolts()`, `adc.bits()` | raw value (12-bit, 10-bit on the ATmega328P) / mV; `samples` averages that many conversions, `resolution` rescales `read()` to 1..16 bits, `range: "1V"` is the ATmega328P's 1.1 V reference or the ESP chips' 0 dB attenuation (for small signals; the Pico and STM32 have a fixed 3.3 V range); `"analog0"`… the chip's analog inputs in table order — on the CYD the light sensor, at the 1 V range |
| `adc.onChange(h, { delta, every })`, `adc.onAbove(v, h)`, `adc.onBelow(v, h)` | events from a reading sampled every `every` (50 ms): moved by `delta` (8) or more, crossed `v` upwards / downwards; the handler may take the reading: `(v) => …` |
| `mcu.pwm(pin, { freq: 1000 })` → `pwm.duty(0..100)`, `pwm.dutyFine(0..10000)`, `pwm.off()` | starts at duty 0; `freq` in Hz |
| `mcu.i2c({ sda, scl, freq: 100000 })` → `i2c.write(addr, b)`, `i2c.read(addr, n)`, `i2c.writeRead(addr, b, n)`, `i2c.probe(addr)` | master; 7-bit addresses; `write`/`probe` return `bool` (acknowledged), the reads return `bytes` |
| `mcu.spi({ sck, mosi, miso, freq: 1000000, mode: 0, bitOrder: "msb", cs })` → `spi` | a **device** on an SPI bus (master, mode 0–3, MSB or LSB first — the RP2040 reverses bits in software —, an optional chip select driven low around each transfer). Several `mcu.spi` on the same pins are several devices: the unit takes each one's clock / mode / order when it transfers. `s.transfer(b)` (the bytes clocked in), `s.write(b)`, `s.read(n, fill)` (`fill` 0 by default; 0xFF for flash and SD cards), `s.writeRead(cmd, n, fill)` (the command out, then n bytes in, under one chip select), `s.transferByte(x)`, `s.select()` / `s.deselect()` (hold the chip select over several calls), `s.freq()` (the clock the divider really gives), `s.mode()` |
| `mcu.bytes(n)`, `[1, 2, 3]`, `b[i]`, `b.len()`, `b.push(x)`, `b.text()` | `bytes` values (64 bytes, 32 on the AVR, `--bytes`) |
| `print(...)` / `mcu.serial.print(...)` | to the console, 115200 8N1, with CR LF |
| `mcu.serial.write(...)` | the same without the line end |
| `mcu.uart(unit, { tx, rx, baud, parity, stopBits, de, turnaround })` → `uart` | a **second UART** (the unit number is the chip's; both or neither pin; 9600 8N1 by default; `parity` `"none"` / `"even"` / `"odd"`, `stopBits` 1 or 2). `de`: an RS-485 direction pin driven high while a frame goes out and dropped `turnaround` µs after the last stop bit (bytes that arrive meanwhile are dropped: half duplex). Up to two beyond the console. `p.print(...)` / `p.write(...)` (as for the console; `bytes` go out raw), `p.read()` (−1 when empty), `p.available()`, `p.readBytes()`, `p.readLine(timeout)` (`""` on timeout; 1 s by default), `p.flush()` (waits for the last bit), `p.baud()`, `p.onReceive(h, { immediate })` (immediate on the RP2040 and STM32, whose UARTs interrupt; the ESP FIFOs are polled). Received bytes wait in a 128-byte queue per port. See [UART beyond the console](#uart-beyond-the-console) |
| `mcu.crc16(bytes)` | the Modbus RTU CRC (polynomial 0xA001, initial 0xFFFF) as an int; its low byte goes first on the wire |
| `pin.onInterrupt(mode, h, { immediate, debounce, priority })` | `mode` `"rising"` / `"falling"` / `"change"` / `"low"` / `"high"`; `h` inside the interrupt when `immediate` (restrictions above), else at the next poll; `debounce` as `onPress`; `priority` 0..3 (NVIC chips). `pin.detachInterrupt()`, `pin.off()` / `pin.on()` (mask / unmask, keeping the handler), `pin.pulseCount()` (every event, counted in the ISR) / `pin.resetPulseCount()` |
| `mcu.critical(f)`, `mcu.interrupts(on)`, `mcu.inInterrupt()` | an atomic section (a `fn` or `() => { … }`, waits refused inside); all interrupts masked / unmasked (no ticks, console or handlers meanwhile); whether this code runs inside an immediate handler |
| `mcu.isrQueue(capacity)` → `channel of int` | a queue an immediate handler fills with `trySend` and the main program (or a task) empties with `receive` / `tryReceive` / `available` (the Uno's hold 4) |
| `mcu.handled(h)`, `mcu.missed(h)` | how often handler `h` ran, and how many of its events merged into one because the earlier one had not run yet |
| `mcu.resetReason()` → `str` | why the chip started: `"power-on"`, `"reset-pin"`, `"software"`, `"watchdog"`, `"brown-out"`, `"deep-sleep"` (ESP), `"usb"` (the C3's USB-JTAG reset) or `"unknown"` (the Uno after a bootloader start: Optiboot passes the flags on in r2, which the runtime reads) |
| `mcu.reset()` | a software reset (the console is flushed first) |
| `mcu.watchdog(timeout)` → `watchdog` | a hardware watchdog (STM32 IWDG, RP2040 WATCHDOG, ATmega328P WDT, ESP RTC watchdog) that resets the chip unless `w.feed()` runs within `timeout`; `w.timeout()` is the period the hardware gave. It cannot be stopped |
| `mcu.rfid.mfrc522({ cs, reset, sck, mosi, miso, freq })`, `mcu.rfid.pn532({ sda, scl, address })` → `rfid` | an RFID / NFC reader: `r.version()`, `r.scan()` (the card's UID as bytes, none without a card), `r.present()`, `r.readBlock(n, key)`, `r.writeBlock(n, bytes16, key)`, `r.halt()`; example 29 |
| `mcu.zigbee.xbee(unit, { tx, rx, baud, … })` → `zigbee` | an XBee in API mode on a second UART (the options of `mcu.uart`): `x.send(address, data)`, `x.broadcast(data)`, `x.reply(data)`, `x.receive(timeout)`, `x.from()`, `x.rssi()`, `x.at(cmd)`, `x.setAt(cmd, value)`, `x.atOk()`, `x.address()`; example 32 |
| `mcu.ble.advertise({ name, data, interval, connectable })`, `mcu.ble.stop()`, `mcu.ble.scan(duration)` → int, `mcu.ble.deviceName(i)` / `deviceAddress(i)` / `deviceRssi(i)` / `deviceData(i)` / `deviceSeen(i)`, `mcu.ble.address()` | Bluetooth LE on the ESP boards: a beacon, and a scan that lists the devices heard; example 31 |
| `mcu.lora({ cs, reset, dio0, freq, sf, bw, cr, power, syncWord, paBoost, sck, mosi, miso })` → `lora` | an SX1276/SX1278 LoRa radio: `r.send(bytes \| str)`, `r.receive(timeout)`, `r.available()`, `r.rssi()`, `r.snr()`, `r.rssiNow()`, `r.version()`, `r.sleep()`, `r.standby()`; example 30 |
| `mcu.usb.keyboard()` → `keyboard`, `mcu.usb.mouse()` → `mouse` | USB HID devices (Pico, STM32F4 Black Pill): `kb.type(str)`, `kb.press(key)` (held), `kb.tap(key)`, `kb.release()`, `kb.ready()`; `m.move(dx, dy)`, `m.click(b)`, `m.press(b)`, `m.release()`, `m.scroll(n)`, `m.ready()` — each returns whether the host took the report (false while no host has configured the device). Keys and limits: example 28 |
| `mcu.deepSleep(duration, { wake: pin })` | low-power sleep for `duration`, or until `wake` changes (see example 27 for what each chip does); the ESP chips restart the program afterwards, the others continue with `millis` moved on |
| `mcu.serial.read()` | next received byte as an int, or `-1` |
| `mcu.serial.available()` | `bool` |
| `mcu.serial.flush()` | waits until everything queued has been sent |
| `mcu.serial.readLine()` | waits for a line, returns it as a `str` (without CR LF; handlers run meanwhile) |
| `mcu.serial.readBytes()` | everything received so far, as `bytes` |
| `mcu.serial.onReceive(h)` | `h` runs after bytes arrive (`{ immediate: true }` except on the ESP chips) |
| `mcu.display({ rotation, … })` | the board's TFT (ESP32-2432S028), or one on any ESP board with `{ driver: "ili9341" \| "st7789", sck, mosi, miso, cs, dc, backlight, width, height, invert, bgr, mirror, freq }`; rotation 0..3 (default 1, landscape) |
| `display.fill(c)`, `pixel(x, y, c)`, `rect` / `fillRect(x, y, w, h, c)`, `line(x0, y0, x1, y1, c)`, `circle` / `fillCircle(x, y, r, c)`, `text(x, y, s, c, { size: 1..3, bg })`, `width()`, `height()`, `backlight(b)` | drawing; `text` takes a `str` or any printable value and returns the x after it |
| `mcu.rgb(r, g, b)` | an RGB565 color (int) |
| `mcu.touch({ xMin, xMax, yMin, yMax })` | the XPT2046 touch controller of the board (or `{ clk, mosi, miso, cs, irq }`); the options are the raw readings at the screen's edges in landscape |
| `touch.touched()`, `touch.x()`, `touch.y()`, `touch.rawX()`, `touch.rawY()`, `touch.pressure()`, `touch.onTouch(h)`, `touch.onRelease(h)` | `touched()` reads it now; x / y in display pixels for the display's rotation; the handlers are checked every 20 ms |

### microSD card: `mcu.sd`

A FAT16 / FAT32 card in SPI mode on the chip's SPI master (`embedded-sdmmc`, pure
Rust); not on the ATmega328P (2 KB of RAM). Operations are synchronous; one that
fails returns `false` / `-1` / `""` and leaves the reason in `card.error()`. Paths are
`"/dir/file.ext"` with **8.3 names** (up to 8 characters, a dot, 3; the driver creates
short names only; long names are listed by their short form).

| Call | Result |
| --- | --- |
| `mcu.sd({ sck, mosi, miso, cs, freq })` → `sd` | the board's SPI pins and, on the ESP32-2432S028, its slot's CS (GPIO5); elsewhere `cs` is required; `freq` is the data clock (20 MHz; the card is initialized at 400 kHz) |
| `card.mount()`, `card.unmount()`, `card.mounted()` | `mount` probes the card (fails in milliseconds without one), initializes it and opens the first partition |
| `card.size()`, `card.free()`, `card.label()`, `card.type()` | KB (free space from the FAT32 FSInfo sector; -1 on FAT16), the volume label, `"SD"` / `"SDHC"` |
| `card.list(dir)` → count, `card.entry(i)`, `card.entrySize(i)`, `card.entryIsDir(i)` | the entries of a directory, one at a time |
| `card.exists(p)`, `card.isDir(p)`, `card.fileSize(p)`, `card.mkdir(p)`, `card.remove(p)`, `card.rename(a, b)` | `remove` takes files and empty directories; `rename` copies and removes (the FAT driver has no rename) |
| `card.readText(p)` → str, `card.write(p, ...)`, `card.append(p, ...)`, `card.writeLine` / `appendLine(p, ...)` | whole-file helpers; the data is written like `print` (bytes go out raw), up to 512 bytes per call |
| `card.open(p, "r" \| "w" \| "a")` → `file` | streaming: `f.read(n)` → bytes (empty at the end), `f.readLine()` → str, `f.write(...)`, `f.writeLine(...)`, `f.eof()`, `f.size()`, `f.position()`, `f.seek(pos)`, `f.close()`; 4 files open at a time |
| `card.error()` | why the last operation failed: `no card (nothing answers on the SPI pins)`, `not a FAT16 / FAT32 card`, `not found`, `the card is full`, `invalid name (8.3 names …)`, … |

Cost: about 34 KB of flash on the ESP32 (example 19 is 123 KB), 15 KB on the Pico
and STM32 (the `sd` test program is 34 / 18.5 KB), and about 2.5 KB of RAM (a
512-byte block cache, the FAT state, a 512-byte write buffer). Not done: MMC / eMMC
(`embedded-sdmmc` initializes SD cards only — CMD8 + ACMD41; MMC's CMD1 path would
need another card layer, and no module is attached to test it) and the ESP32's native
4-bit SDMMC host (no driver in esp-hal 1.2; on the CYD its pins are the display's
anyway).

### The chip's flash: `mcu.storage` (keys) and `mcu.fs` (files)

A small log-structured store ("fogufs", in the runtime, pure Rust, unit-tested on a
RAM flash) in a region at the end of the chip's flash: two units, records appended,
the newest record of a name wins, the live records are copied to the other unit when
one fills up (so every erase is spread over both). A record whose write a reset
interrupted is ignored. Keys and files share one namespace: a file name starts with
`/`, a key does not; names are up to 48 characters. A value or file is **one record**:
at most 4 KB (1 KB on the STM32F1, 128 bytes on the Uno), and `append` rewrites the
file; this is for settings, counters and small logs, not for streams (use the card).

| Chip | Region | Each unit | Largest file |
| --- | --- | --- | --- |
| ESP32-C3, ESP32 | flash offset 0x3F0000 (64 KB below the 4 MB mark; the app partition ends at 0x110000) | 32 KB | 4 KB |
| RP2040 | the last 64 KB of the 2 MB flash | 32 KB | 4 KB |
| STM32F4 | sectors 4 and 5 (0x08010000; the program must stay below, which `build` checks) | 64 KB | 4 KB |
| STM32F1 | the last 4 KB (pages of 1 KB) | 2 KB | 1 KB |
| ATmega328P | the 1 KB EEPROM | 512 B | 128 B |

| Call | Result |
| --- | --- |
| `mcu.storage.set(key, ...)`, `get(key)` → str, `getInt(key, default)`, `has(key)`, `remove(key)`, `keys()` → count, `key(i)`, `clear()` | values are text, written like `print`; `getInt` parses the value |
| `mcu.fs.write(p, ...)`, `writeLine(p, ...)`, `append(p, ...)`, `appendLine(p, ..., { max })` | `max`: a rotating log — over `max` bytes the oldest lines are dropped |
| `mcu.fs.readText(p)` → str, `read(p, from, n)` → bytes, `lines(p)` → count, `line(p, i)` → str | reading whole, in chunks, or by line |
| `mcu.fs.exists(p)`, `size(p)`, `remove(p)`, `rename(a, b)`, `list(prefix?)` → count, `entry(i)`, `entrySize(i)`, `format()`, `free()`, `total()` | `free` / `total`: bytes of the current unit |
| `mcu.fs.copyTo(card, from, to)` | copies a flash file to the microSD card in chunks |
| `mcu.storage.error()` / `mcu.fs.error()` | why the last call failed |

Cost: about 10 KB of flash (example 20: C3 98 KB, CYD 96 KB, Pico 27.7 KB, NUCLEO
14.3 KB, Uno 16.2 KB) and 8.3 KB of RAM on the 32-bit chips (two 4 KB buffers: the
file being appended and the data being written; 300 bytes on the Uno).

### Widgets: `mcu.ui`

A widget layer on `mcu.display()` and `mcu.touch()` (create both first). Each call
returns a `widget`; its events are ordinary handlers (they run at `delay` / `poll`
like the others). Touch is read every 20 ms, debounced (two readings in a row) and
hit-tested with the calibrated coordinates (6 px of slack around each widget).

| Call | Widget |
| --- | --- |
| `mcu.ui.button({ x, y, w, h, text, color, textColor, size, onClick })` | a push button: drawn pressed while the finger is on it; `onClick` on release inside it |
| `mcu.ui.toggle({ text, checked, onChange })`, `mcu.ui.checkbox({ … })` | a switch / a check box; `onChange((on: bool) => …)` |
| `mcu.ui.radio({ text, group, checked, onChange })` | one of a group (same `group` and screen): checking one unchecks the others |
| `mcu.ui.slider({ w, min, max, value, step, onChange })` | dragged by the finger; `onChange((v) => …)` while it moves |
| `mcu.ui.stepper({ min, max, value, step, onChange })` | `−` value `+` |
| `mcu.ui.progress({ w, h, min, max, value })` | a bar (`setValue` moves it) |
| `mcu.ui.label({ text, size, color })` | text that `setText(...)` replaces |
| `mcu.ui.input({ text, numeric, onChange, onSubmit })` | a text field: a tap opens a full-screen QWERTY keyboard (shift, `123` symbols, space, backspace, OK, X) or, with `numeric: true`, a keypad; `onSubmit((s: str) => …)` on OK |
| `mcu.ui.select({ items: "A\|B\|C", value, onChange })` | a dropdown: a tap opens the list (scrolls when long); `onChange((k) => …)` gets the index, `text()` the item |
| `mcu.ui.list({ items, rows, value, onChange })` | a list on the screen with ▲ ▼ to scroll |
| `mcu.ui.tabs({ items: "Home\|Setup", onChange })` | a tab bar on every screen: a tap shows that screen (`mcu.ui.show(n)`) |
| `mcu.ui.panel({ x, y, w, h, dir: "row" \| "column", gap, padding, text })` | a frame that places the widgets created with `{ in: panel }`: side by side (wrapping to the next line) or one under the other |
| `mcu.ui.dialog({ text, ok, cancel, onClose })` | a message box: `dialog.open()` shows it over the screen; `onClose((ok: bool) => …)` |
| `mcu.ui.show(n)`, `mcu.ui.screen()` | the screens: every widget belongs to one (`screen: n`, default the current one, or its panel's); `show` clears the display and draws that screen |
| `mcu.ui.theme({ bg, fg, accent, on, size })` | colors (RGB565, `mcu.rgb(…)`) and font size (1..3) of the widgets created afterwards |
| `w.value()`, `w.setValue(v)`, `w.checked()`, `w.setChecked(b)`, `w.text()`, `w.setText(...)` | read or set from code: redraws only that widget, without raising `onChange`; `setText` takes values like `print` |
| `w.show()`, `w.hide()`, `w.visible()`, `w.enable()`, `w.disable()`, `w.enabled()`, `w.setColor(c)`, `w.open()` | a disabled widget is drawn grey and ignores touch; `open()` opens a dialog, an input's keyboard or a select's list |
| `w.onClick(h)`, `w.onChange(h)`, `w.onSubmit(h)`, `w.onClose(h)` | the same events as the options; a handler's parameter is the value (int), `(on: bool)`, `(s: str)` or `(w: widget)`, by its annotation |

Cost: the widgets add about 26 KB of flash to a display program (example 17 is
134 KB with all of them) and a table of 40 widgets of about 190 bytes (7.6 KB of
RAM); creating one widget is about 100–200 bytes of code. A program that draws but
creates no widget does not link any of it. Items of `select` / `list` / `tabs` are
string literals kept in flash; texts are `str` values (64 bytes, `--text`).

Every pin is resolved at compile time: a pin without the peripheral asked for is a
compile error that lists the pins that have it. Frequencies out of range, an index
past the end of a `bytes` value or a value over 255 stop the program with a message.
The LEDs of the Blue Pill and Black Pill are active low (`low()` turns them on).
On the ESP32, GPIO34–39 are input only: `output()` on them stops the program with a message.

### UART beyond the console

`mcu.uart(...)` opens one of the units below (the console's own unit is not offered):

| Board | Units for `mcu.uart` | Default (no unit, no pins) |
| --- | --- | --- |
| NUCLEO-F401RE / F411RE (console USART2) | USART1 TX PA9 or PB6 + RX PA10 or PB7; USART6 TX PC6 or PA11 + RX PC7 or PA12 | USART1 PA9 / PA10 |
| Black Pill (console USART1) | USART2 PA2 / PA3; USART6 PC6 or PA11 / PC7 or PA12 | USART2 PA2 / PA3 |
| Blue Pill (console USART1) | USART2 PA2 / PA3; USART3 PB10 / PB11 | USART2 PA2 / PA3 |
| Pico | UART0 TX GP0 / 12 / 16 / 28 + RX GP1 / 13 / 17 / 29 (not with `--console uart`, which takes GP0 / GP1); UART1 TX GP4 / 8 / 20 / 24 + RX GP5 / 9 / 21 / 25 | UART1 GP8 / GP9 |
| Uno / Nano | a **software UART** on any two pins (D0 / D1 are the console) | TX D3 / RX D2 |
| ESP32-C3 boards | UART1 on any pins (GPIO matrix) | TX GPIO21 / RX GPIO20 (the pins marked TX / RX on the SuperMini; with `--console uart` they are the console: pick others) |
| ESP32-DevKitC | UART1 and UART2 on any pins (GPIO34–39 are input-only: RX only) | UART2 TX GPIO17 / RX GPIO16 |
| CYD | the same | UART2 TX GPIO22 / RX GPIO27 (the CN1 connector: GND, 22, 27, 3.3 V) |

The hardware units receive by interrupt (RP2040, STM32) or from the chip's 128-byte
FIFO at every `delay` / `poll` / read (ESP; a byte burst longer than that between two
poll points overflows the FIFO: keep the loop polling, or use a task). 300 to
2,000,000 baud (the usual rates up to 921600 are exact or within 1 % on every chip).

**The ATmega328P's software UART** (its only hardware UART is the console): TX is
bit-banged with interrupts off for the frame (about 1 ms at 9600 baud, so `millis`
may lose a tick per byte sent); RX is sampled **only while the program is inside
`read()` / `readLine()` / `available()`** (each call waits up to 2 ms for a start bit,
then takes the frame with interrupts off) — a byte that arrives during a `delay` or a
`print` is lost, and the port cannot hear its own echo (a TX→RX jumper reads nothing
back; a device that answers a few milliseconds after the request works). 300 to 9600
baud, 8N1 only (no parity, 1 stop bit). The console interrupts delay the start-bit
detection by up to 0.3 bit at 9600 baud, which the sampling point allows for.

**RS-232** is the same UART behind a level shifter (MAX3232 and the like): wire the
shifter's TTL side to TX / RX; nothing changes in the program. **RS-485** is half
duplex on one pair: a transceiver (MAX485, SP3485, …) with a direction pin (DE and
/RE tied together) goes to `{ de: pin }` — the runtime raises it 10 µs before the
first start bit, waits for the last stop bit to leave the shift register (`flush`),
then drops it after `turnaround` µs (0 by default; some slaves want 50–100 µs after
the frame). Bytes seen on RX while DE is high (the transceiver's own echo) are
dropped. A Modbus RTU frame is address, function, data and `mcu.crc16` (low byte
first); example 25 builds one. A 120 Ω terminator at each end of a long bus, and the
transceiver's A/B pair, are the usual wiring.

### Networking (ESP32-C3, ESP32)

On the ESP boards (`esp32c3-*`, `esp32-devkitc`, `esp32-2432s028`) the `mcu` module
has Wi-Fi, a TCP/IP stack and ESP-NOW. Everything is polled at `delay` / `poll`
points like the other events, so a network handler runs between two statements of
the program, never in the middle of one. The names follow Fogu's own `fogu:net`,
`fogu:http`, `fogu:websocket` and `fogu:mqtt` where the subset allows. Calls that
send take their data like `print` does (strings, templates, numbers, bools, one after
the other, no separators; a `bytes` value goes out as its raw bytes), so a page or a
payload can be longer than a `str`; what is received comes back as a `str` (cut at its capacity) or `bytes`.

| Call | Result |
| --- | --- |
| `mcu.wifi.connect(ssid, password, { timeout: 15s })` | joins a network (WPA2, or open with `""`), waits for an address (DHCP); `bool` |
| `mcu.wifi.accessPoint(ssid, password)` | a network of its own: the board is 192.168.4.1 and hands out 192.168.4.2… (password 8+ characters, or none) |
| `mcu.wifi.connected()`, `ip()`, `mac()`, `rssi()`, `disconnect()` | state; `ip` / `mac` are `str` |
| `mcu.wifi.error()` | why the last `connect` failed: the driver's reason (`NoAccessPointFound`, `AuthenticationFailed`, …), `timeout` or `no address (DHCP)`; `""` after a success |
| `mcu.wifi.scan()` → count, `mcu.wifi.scanSsid(i)`, `mcu.wifi.scanRssi(i)` | networks in range |
| `mcu.net.resolve(host)` | the address of a name (DNS of the network), `""` when unknown |
| `mcu.net.tcpConnect(host, port, { timeout })` → `tcp` | a TCP client; `open()` is false when it failed |
| `tcp.write(...)`, `tcp.writeLine(...)`, `tcp.read()` → bytes, `tcp.readLine({ timeout })` → str, `tcp.available()`, `tcp.open()`, `tcp.peer()`, `tcp.close()`, `tcp.onData(h)` | a stream; `read` does not wait |
| `mcu.net.tcpListen(port, (conn) => …)` | a TCP server: the handler gets each new connection |
| `mcu.net.udpBind(port)` → `udp` | `udp.sendTo(host, port, ...)` (`"255.255.255.255"` broadcasts), `udp.read()` → bytes, `udp.from()`, `udp.fromPort()`, `udp.available()`, `udp.onReceive(h)` |
| `mcu.http.serve(port, (req) => …)` | an HTTP/1.1 server; the handler runs once per request |
| `req.method()`, `req.path()`, `req.query(name)`, `req.header(name)`, `req.body()`, `req.form(name)` | the request (`str`; query and form values are %-decoded) |
| `req.html(...)`, `req.text(...)`, `req.json(...)`, `req.send(...)` + `{ status: 404, type: "image/svg+xml" }` | the answer (`send` is HTML); a handler that does not answer sends 204 |
| `mcu.http.get(url, { timeout })`, `mcu.http.post(url, ...body, { type, timeout })` → `response` | a plain-HTTP client: `status()`, `ok()`, `text()` (str), `body()` (bytes) |
| `mcu.websocket.listen(port, (ws) => …)` → server | the handler runs for each message: `ws.text()`, `ws.data()`, `ws.send(...)`; `server.send(...)` sends to every client, `server.clients()` counts them |
| `mcu.websocket.connect("ws://host:port/path", { timeout })` → `websocket` | a client: `send(...)`, `onMessage((ws) => …)`, `text()`, `data()`, `open()`, `close()` |
| `mcu.mqtt.connect("mqtt://host:1883", { clientId, username, password, keepAlive: 60s, timeout })` → `mqtt` | MQTT 3.1.1 (QoS 0 out, QoS 0/1 in): `publish(topic, ..., { retain })`, `subscribe(filter, (msg) => …)` with `msg.topic()`, `msg.text()`, `msg.data()` (`+` and `#` wildcards), `connected()`, `close()` |
| `mcu.espnow.start({ channel })` → `espnow` | ESP-NOW: `send(mac, ...)` (true when the peer acknowledged), `broadcast(...)`, `addPeer(mac)`, `removePeer(mac)`, `onReceive((m) => …)` with `m.from()`, `m.text()`, `m.data()`, `m.rssi()`; MACs are written `"AA:BB:CC:DD:EE:FF"`, up to 250 bytes per message |

What it is built on: `esp-radio` (Espressif's Wi-Fi / ESP-NOW driver and blobs, with
the `esp-rtos` scheduler and a 96 KB `esp-alloc` heap) and `smoltcp` for TCP/IP, DHCP
and DNS; HTTP, WebSocket (with its SHA-1 handshake) and MQTT are written in the
runtime. A program that uses the network is about 540–590 KB (the Wi-Fi blobs) and
needs about 125 KB of RAM; a program without it does not include any of this. No
TLS (no `https://`, `wss://`, `mqtts://`), no Bluetooth, IPv4 only, at most 16
sockets and connections at a time.

### Boards

| `--board` | Chip | LED | Button | Console (`print`) | Flashing |
| --- | --- | --- | --- | --- | --- |
| `nucleo-f401re` (default, also `mbed`) | STM32F401RE, 512 KB / 96 KB | PA5 (LD2) | PC13 (B1, active low) | USART2 PA2/PA3 = ST-Link virtual COM port | ST-Link drive `NOD_F401RE` |
| `nucleo-f411re` | STM32F411RE, 512 KB / 128 KB | PA5 | PC13 | USART2 PA2/PA3 | ST-Link drive `NODE_F411RE` |
| `nucleo-f446re` | STM32F446RE, 512 KB / 128 KB (runs at 84 MHz) | PA5 | PC13 | USART2 PA2/PA3 | ST-Link drive `NODE_F446RE` — **built only, not run on hardware yet** |
| `nucleo-f103rb` | STM32F103RB, 128 KB / 20 KB | PA5 | PC13 | USART2 PA2/PA3 | ST-Link drive `NODE_F103RB` — **built only, not run on hardware yet** |
| `bluepill` | STM32F103C8, 64 KB / 20 KB | PC13 (active low) | PA0 | USART1 PA9/PA10 | STM32 serial bootloader |
| `blackpill-f401` | STM32F401CC | PC13 (active low) | PA0 | USART1 PA9/PA10 | STM32 serial bootloader |
| `blackpill-f411` | STM32F411CE | PC13 (active low) | PA0 | USART1 PA9/PA10 | STM32 serial bootloader |
| `pico` | RP2040, 2 MB / 256 KB | GP25 | GP15 (none on the board: wire a button to GND) | the Pico's USB (CDC serial port); `--console uart` for UART0 GP0 (TX) / GP1 (RX) | UF2 drive `RPI-RP2` (BOOTSEL once; later uploads reset it through the USB console) |
| `uno` | ATmega328P, 32 KB / 2 KB | D13 | D2 (wire a button to GND) | USART0 D1/D0 = the USB port | Optiboot, STK500v1 at 115200 |
| `nano` | ATmega328P | D13 | D2 (wire) | the USB port | Optiboot, 115200 (Nanos with the new bootloader) |
| `nano-old` | ATmega328P | D13 | D2 (wire) | the USB port | ATmegaBOOT, 57600 (old Nanos and most clones) |
| `esp32c3-devkitm` | ESP32-C3 (4 MB flash) | GPIO8 (a WS2812, see example 2) | GPIO9 (BOOT, active low) | UART0 GPIO21/GPIO20 = the USB-serial chip | ESP ROM bootloader |
| `esp32c3-supermini` | ESP32-C3 (4 MB flash) | GPIO8 (blue, active low) | GPIO9 (BOOT, active low) | the C3's USB-Serial-JTAG (GPIO18/19 = the USB port); `--console uart` for UART0 GPIO21/GPIO20 | ESP ROM bootloader |
| `esp32-devkitc` | ESP32 (4 MB flash) | GPIO2 (most clone boards) | GPIO0 (BOOT, active low) | UART0 GPIO1/GPIO3 = the USB-serial chip | ESP ROM bootloader |
| `esp32-2432s028` (`cyd`) | ESP32-WROOM-32 (4 MB) + 2.8" 320×240 ILI9341 TFT + XPT2046 touch | GPIO4 (red of the RGB LED, active low; green GPIO16, blue GPIO17) | GPIO0 (BOOT) | UART0 = the CH340 (micro-USB) | ESP ROM bootloader |
| `esp32-2432s028-2usb` (`cyd2usb`) | the same with USB-C and micro-USB: an ST7789 display controller | as above | as above | as above | ESP ROM bootloader |

**Platforms.** Boards are grouped by what they are to the person holding them, which
decides how they are flashed: `fogu mcu boards --platform mbed` (or `arduino`, `pico`,
`esp`, `stm32`) lists one group.

| Platform | Boards | How it is flashed |
| --- | --- | --- |
| `mbed` | the NUCLEO boards (Arm Mbed Enabled) | the debug probe (ST-Link / DAPLink) shows up as a USB drive with `MBED.HTM`: the tool finds it and copies the `.bin`; the same probe is the console's serial port. `--board mbed` is the default one |
| `arduino` | Uno, Nano | the Arduino bootloader (STK500v1) over the USB port |
| `pico` | Raspberry Pi Pico | the boot ROM's `RPI-RP2` drive (UF2) |
| `esp` | ESP32-C3 and ESP32 boards | the ROM bootloader over the USB-serial port |
| `stm32` | Blue Pill, Black Pill | the chip's serial bootloader, with a USB-serial adapter |

The default backend compiles programs for these boards itself (no Mbed OS, no C++
toolchain) and flashes them through the probe's drive. Since 0.7.0 there is also an
**Mbed OS backend**: see [Mbed OS projects](#mbed-os-projects-fogu-mcu-mbed).

Pin names: STM32 `"PA5"`; Pico `"GP15"` (or `"GPIO15"`); Arduino `"D2"`…`"D13"`,
`"A0"`…`"A5"` or the port names `"PB5"`; ESP `"GPIO4"` (or `"IO4"`). The console
pins cannot be used as GPIO; neither can the ESP flash pins (GPIO12–17 on the C3,
6–11 on the ESP32) or the crystal/reset pins of the Arduino.

### Peripheral pins

| Chip | ADC (`mcu.adc`) | PWM (`mcu.pwm`) | I2C (`mcu.i2c`, default first) | SPI (`mcu.spi`: SCK/MOSI/MISO, default first) |
| --- | --- | --- | --- | --- |
| STM32F4 (NUCLEO, Black Pill) | PA0–PA7, PB0, PB1, PC0–PC5; `"temp"`, `"vref"` | TIM1 PA8–PA11; TIM2 PA0–PA3, PA5, PA15, PB3, PB10; TIM3 PA6, PA7, PB0, PB1, PB4, PB5, PC6–PC9; TIM4 PB6–PB9 | NUCLEO: I2C1 PB9/PB8; Black Pill: PB7/PB6; also I2C2 SDA PB3 or PB11 + SCL PB10, I2C3 SDA PC9 or PB4 + SCL PA8 | SPI1 PA5/PA7/PA6 or PB3/PB5/PB4; SPI2 PB13/PB15/PB14; SPI3 PC10/PC12/PC11 |
| STM32F1 (Blue Pill) | PA0–PA7, PB0, PB1, PC0–PC5; `"temp"`, `"vref"` | TIM1 PA8–PA11; TIM2 PA0–PA3; TIM3 PA6, PA7, PB0, PB1; TIM4 PB6–PB9 | I2C1 PB7/PB6 (or PB9/PB8); I2C2 PB11/PB10 | SPI1 PA5/PA7/PA6; SPI2 PB13/PB15/PB14 |
| RP2040 (Pico) | GP26–GP29; `"temp"` | every GPIO (16 slices × A/B: GP2n and GP2n+1 share a frequency) | I2C0 GP4/GP5 (also GP0/1, 8/9, 12/13, 16/17, 20/21); I2C1 GP2/3, 6/7, 10/11, 14/15, 18/19, 26/27 | SPI0 GP18/GP19/GP16 (SCK 2/6/18/22, MOSI 3/7/19/23, MISO 0/4/16/20); SPI1 SCK 10/14/26, MOSI 11/15/27, MISO 8/12 |
| ATmega328P (Uno, Nano) | A0–A5, `"A6"`/`"A7"` on a Nano; `"temp"`, `"vref"` (1.1 V) | D3, D9, D10, D11 (Timer1/Timer2; Timer0 on D5/D6 is the clock) | A4/A5 (TWI) | D13/D11/D12 |
| ESP32-C3 | GPIO0–GPIO4 (ADC1); `mcu.temperature()` | any output pin (LEDC) | GPIO0/GPIO1 default, any two pins | GPIO4/GPIO6/GPIO5 default, any pins (SPI2) |
| ESP32 | GPIO32–GPIO39 (ADC1) | any output pin (LEDC; not GPIO34–39) | GPIO21/GPIO22 default, any two pins | GPIO18/GPIO23/GPIO19 default, any pins (SPI2) |
| ESP32-2432S028 | the LDR on GPIO34; GPIO35 (P3, input only) | GPIO22, GPIO27 (CN1), the RGB LED 4/16/17, the speaker amplifier GPIO26 | GPIO22/GPIO27 (CN1) default | GPIO18/GPIO23/GPIO19 = the microSD slot (CS GPIO5) |

ADC values: 12 bits (0..4095), 10 bits on the ATmega328P; `millivolts()` uses the
measured supply (STM32, through VREFINT), 3.3 V (Pico, ESP) or 5 V / 1.1 V (Arduino).
A PWM frequency the timer of that pin cannot produce, or an I2C frequency outside
10–400 kHz, stops the program with a message.

`--chip f103cb` (also `f103rb`, `f401rc`, `f401cc`, `f401ce`, `f411re`, `f411ce`)
changes the memory size of an STM32 board while keeping its pins.

Clocks (`fogu mcu boards` lists them): STM32F401 84 MHz and F411 100 MHz through the
PLL from the board's external clock (the NUCLEO's 8 MHz from the ST-Link) or the
internal HSI; STM32F1 72 MHz from the 8 MHz crystal, 64 MHz from HSI/2 when no
crystal starts; Pico 125 MHz (PLL from the 12 MHz crystal); ATmega328P 16 MHz
crystal; ESP32-C3 160 MHz, ESP32 240 MHz (esp-hal). `--clock` changes the STM32 and
RP2040 clocks, including back to the HSI / crystal without the PLL.

The CYD's pins come from the board's schematic as collected by the community
reference (github.com/witnessmenow/ESP32-Cheap-Yellow-Display, `PINS.md` and
`DisplayConfig/`): display on the HSPI pins (SCK 14, MOSI 13, MISO 12, CS 15, DC 2,
backlight 21), touch CLK 25, MOSI 32, MISO 39, CS 33, IRQ 36. The display uses SPI3
(VSPI) through the GPIO matrix at 40 MHz, so `mcu.spi()` (SPI2) stays free for the
microSD slot or other devices. The variant with two USB connectors ("CYD2USB") has an
ST7789: use `--board esp32-2432s028-2usb` (or `mcu.display({ driver: "st7789" })`).
Other "yellow" boards with other sizes (ESP32-3248S035, -2432S024, …) are not CYDs:
give their pins to `mcu.display({ … })` / `mcu.touch({ … })` on `esp32-devkitc`.

### What was tested, and how

| Board / feature | Built | Checked without hardware | On hardware |
| --- | --- | --- | --- |
| `nucleo-f401re` | yes | — | **yes, in 0.2–0.3** (blink and counter through the drive; primes, sums and uptimes) — **at the HSI clock, before the PLL**; the PLL code and `--clock` since then: built only (`--clock 16` gives that earlier clock back) |
| `bluepill`, `blackpill-*` | yes | AN3155 protocol against a scripted port, incl. Readout / Write Unprotect frames (unit tests) | no |
| `pico` | yes | boot2 CRC (every `--boot2` image), vector table, UF2 format (unit tests); in the **rp2040js** emulator (boot2 skipped, UART console): blink at 125, 48, 133 and 12 MHz (`--clock`; rp2040js does not model clock speeds, so this checks the set-up and the 1 µs timer, not the frequency), serial echo, runtime error, `str` values and `readLine`, immediate and normal pin events while a handler busy-waits, `serial.onReceive` | **no** |
| `uno` | yes | reset vector, size, STK500v1 framing (unit tests); in **avr8js**: blink, echo / runtime error, `str`, immediate events, `onReceive`, D5 PWM (1000 Hz, duty within one count) | **yes (Arduino Uno R3, Optiboot 4.4, 2026-11-04)**, every example that builds for it: 01 blink (`tick` every 500 ms), 05 serial commands (`1?0?t?` typed with `--send` → `led true`, `led false`, …), 06 non-blocking (`blinks=10` per 2 s, about 245 000 loop turns per 2 s), 07 primes (2, 3, 5, 7, 11, 13 at 250 ms steps), 08 software PWM (runs; it fades the LED and prints nothing), 09 runtime error (`integer overflow` at line 14 after step 30), 11 temperature (21–22 °C), 12 events (the 1 s timer: `1 s, 0 presses`, …), 13 I2C scan (`0 device(s)`: nothing is wired); 03 and 04 and the presses of 12 need a push button on D2, which is not wired; 02 and 10 do not build for the Uno (an ESP pin name, no PWM on D13). Also: STK500v1 upload, verify and start (10.6 KB in 3.1 s); D5 PWM 25 % read back as 24 %; pull-up; ADC, `vref` (1104 mV), temperature 20–21 °C (after the fix below) and its calibration; `every` (15 in 1.5 s), `millis` (1501 ms); pin-change events, immediate and normal (output-pin edges); `serial.onReceive` / `readBytes` / `str` / `int()` with `--send` |
| `nano`, `nano-old` | yes | as the Uno | no |
| `esp32c3-supermini` | yes (incl. networking: 514 KB) | ESP-IDF image layout (bootloader / partition table / app header, chip ID); the generated Rust (unit tests) | **yes (an ESP32-C3 SuperMini-type board: rev 0.4, 4 MB, console on the chip's USB-Serial-JTAG, 2026-11-05)**: `detect` (chip, MAC, flash size), flashing through the ROM bootloader (the USB port re-enumerates during the reset: the tool now waits for it), 01 blink (ticks every 500 ms on the USB console), 05 serial commands with typed input, 09 runtime error at the right line, 11 temperature (48 °C from the C3's sensor, uncalibrated), 12 events (the timer), 13 I2C scan (0 devices), 18 MAC (= the bootloader's), **ESP-NOW with the CYD** (below). Wi-Fi station: the board did not find the test network (see the C3 note under Wi-Fi) |
| `esp32c3-devkitm` | yes | same | no (the same chip and runtime, UART0 console through its CP2102) |
| `esp32-devkitc` | yes (with `espup`) | same | the CYD below is an ESP32 |
| `esp32-2432s028` (CYD) | yes | the generated display and touch Rust (unit tests) | **yes (ESP32-D0WD v3.1, 4 MB, CH340 on COM4, 2026-11-04)**: flashing through the ROM bootloader from the Windows build, console, timing (500 ms ticks), the red LED; the display driver starts and draws (320 × 240 reported; what the screen shows: see below); **Wi-Fi scan** (5–6 networks with their levels), `mcu.wifi.mac()` (= the ROM's MAC), **ESP-NOW broadcast** (sent, `true`) |
| Wi-Fi station and the clients | yes (C3, ESP32, CYD) | the generated Rust (unit tests) | **yes, on the CYD (2026-11-04)**, on a 2.4 GHz phone-style hotspot (address 10.62.166.218, −12…−55 dBm): `wifi.connect` (DHCP), `net.resolve` (DNS), **HTTP GET** http://example.com/ → 200 (a chunked body: decoding added after this run showed the chunk sizes), **HTTP POST** to httpbin.org → 200 with the form echoed, **TCP client** to tcpbin.com:4242 → its echo line, **UDP** NTP query to pool.ntp.org → 48-byte server reply (mode 4), **WebSocket client** to ws://websocket-echo.com → echo received, **MQTT** to broker.hivemq.com both ways with a client on the PC: the board received all 3 messages the PC published and answered each within about 150 ms, the PC received the board's answers and a message every 2 s. test.mosquitto.org did not answer on port 1883 from this place (from the PC either); ws://echo.websocket.org accepts only `wss://` now. `wifi.error()` gave `NoAccessPointFound` while the PC's own hotspot was on 5 GHz |
| Wi-Fi servers (HTTP, TCP, UDP, WebSocket) | yes | the generated Rust (unit tests) | **partly**: example 14 on the CYD joined the hotspot and reported `http://10.62.166.218/` for the user's phone; the PC was on another network, so the HTTP, TCP, UDP and WebSocket servers were not driven from the PC |
| microSD (`mcu.sd`) | yes (CYD 123 KB, C3 107 KB, Pico 34 KB, STM32 18.5 KB) | the generated Rust and the default pins (unit test) | **partly**: on the CYD (its slot, no card inserted) and on the C3 (nothing wired) `mount()` fails at once with `no card (nothing answers on the SPI pins)`; the file operations wait for a card (pending). `mcu.spi()` on the ESP32 was exercised for real on the way (1 MHz, 400 kHz, 100 kHz transfers) |
| Analog (`mcu.analog`: averaging, resolution, 1 V range, `onChange` / `onAbove` / `onBelow`) | yes | the generated Rust (unit test) | **yes** (example 21): Uno A0 floating at 379 raw / 1853 mV, 10-bit 386, spread 84 over 20 readings, `onChange` fired on the drift (379 → 193); C3 GPIO0 floating at about 2200 raw, no change while nobody touched it (`skip`); CYD GPIO34 (light sensor): 0 at the 3.3 V range in room light (its signal is below 150 mV), so `"analog0"` on the CYD selects the 1 V range — the covered-sensor check is pending. Found on the way: dropping esp-hal's ADC driver after a conversion powered the ADC down for good (reads of 0 after the second conversion); the driver is kept now |
| Tasks (`mcu.task`, `fg`) — the first, cooperative version; preemptive since 0.5.0 (the scheduler row below) | yes (every board) | the generated Rust (unit test); **rp2040js** ran the cooperative scheduler for real: 6 ok / 0 failed, 30 blinks and 15 samples in 3 s, stacks used 172–268 of 2048 bytes, 61 / 31 / 600 switches; **avr8js** the same program on the Uno | **yes**: **CYD** (esp-rtos, preemptive) 6 ok / 0 failed — 31 blinks, 16 samples, the status every 500 ms, the echo task at priority 2; **Uno** (cooperative, 3 tasks of 160 bytes) 6 ok / 0 failed — 30 blinks, 15 samples with real A0 readings (367 → 332), stacks used 67 / 115 / 75 of 160 bytes, 61 / 31 / 572 switches; C3: pending (the board dropped off USB) |
| RFID / NFC (`mcu.rfid`: MFRC522, PN532) | yes (every board) | the generated Rust and the option checks (unit test) | **builds only**: no reader module here. The Uno (COM5) ran example 29 without a module: `skip reader` (the version register read 0 / 0xFF on the empty bus, the program did not hang) |
| Preemptive scheduler on the RP2040 / STM32 / Uno (PendSV + SysTick, the AVR tick frame), priority inheritance with lock hand-off, `delayUntil`, CPU shares | yes (every board) | the generated Rust (unit test); **rp2040js** ran examples 24 (6 / 6) and 34 (8 / 9: busy task 73 % of the CPU, high task ≤ 1 ms late, lock wait ≤ 1 ms, jitter ≤ 1 ms; the ISR-queue check fails there because rp2040js fires no TIMER alarm — example 22 fails the same way); **avr8js** example 24 6 / 6 | **yes on the Uno (COM5)**: example 24 6 / 6 (sampler stack 155 of 192), example 34 9 / 9 — see the numbers in its section. STM32: built only |
| Interrupts (`pin.onInterrupt`, levels, priorities, off/on, `pulseCount`, `mcu.critical`, `mcu.interrupts`, `mcu.isrQueue`, handled/missed counts) | yes (every board) | the generated Rust, the EXTI-line conflict, the level refusal on the STM32, a wait inside `mcu.critical` refused (unit test); **avr8js** ran example 33: the ISR count, queue, off/on, critical and masked sections, the polled handler (its Timer1 alarm model gave 0 ticks for the 1 kHz timer: an emulator gap, the real Uno gives 1004) | **yes on the Uno (COM5)**: example 33 12 ok / 0 failed — 200 edges counted in the ISR, latency ≤ 48 µs, queue, off / on, critical section and masked interrupts (the Uno's pin-change loses paired edges, as documented), polled handler 10 run / 0 merged, 1 kHz immediate timer 1004 ticks in 503 ms. STM32, Pico, ESP: built only (the C3 / CYD latency numbers wait for the boards) |
| Zigbee (`mcu.zigbee`: XBee API frames) | yes (every board) | the generated Rust (unit test) | **builds only**: no XBee here. The Uno (COM5) ran example 32 without one: `skip xbee` after the 1 s AT timeout |
| Bluetooth LE (`mcu.ble`: beacon, scan) | yes (C3 224 KB, ESP32 204656) | the generated Rust (unit test) | **not yet**: the C3 (COM7) and the CYD (COM6) were off USB while this was built; the two-board test (each sees the other's `fogu-ble` beacon) and a phone's scanner check wait for them |
| LoRa (`mcu.lora`: SX1276/SX1278) | yes (every board) | the generated Rust and the option checks (unit test) | **builds only**: no module here. The Uno (COM5) ran example 30 without one: `skip radio` (the version register read 0) |
| USB keyboard and mouse (`mcu.usb`) | yes (Pico 28 KB with the console, Black Pill 23–26 KB) | the generated Rust and the refusals (unit test) | **no** (builds only): no Pico or Black Pill here; rp2040js's USB model does not enumerate a composite device |
| Deep sleep, watchdog, resets (`mcu.deepSleep`, `mcu.watchdog`, `mcu.reset`, `mcu.resetReason`) | yes (every board) | the generated Rust (unit test); **avr8js** with the watchdog and the EEPROM, the CPU rebuilt at each watchdog reset: 5 ok / 1 failed — power-on, the software reset (RAM mark) and the watchdog reset reported right, the watchdog fed and then biting; the "slept 1 s" check fails there because the emulator's Timer0 keeps counting in power-down (2066 ms); **rp2040js**: not run — the emulator stalls in the sleep path (PLL off + WFI) and its boot ROM lacks the flash routines the example's store needs, so the RP2040 side is built only | **yes on the Uno (COM5)**: 6 ok / 0 failed — "brown-out" reported after the upload (what Optiboot 4.4 passed on in r2), 1 s of power-down measured as 1040 ms by the moved-on `millis`, `mcu.reset()` → "software", a 1 s watchdog fed for 1.5 s then biting → "watchdog". STM32: builds only (Stop mode with the RTC wake-up timer / alarm, IWDG). ESP: builds only (esp-hal deep sleep, RTC watchdog) — the C3 and the CYD were off USB |
| Flasher: port found by USB id, busy-port retry, ESP 460800 baud with fallback, `--no-verify`, rates | yes | — | **partly, on the Uno (COM5)**: `flash --board uno` without `--port` picked COM5 ("using COM5 (Arduino)"), wrote and verified 8852 bytes in 2.6 s; `detect` the same; with a monitor holding COM5 the flash waited ("COM5 is in use … waiting for it") and went on when the monitor closed 2 s later, and gave the clear error when the port stayed held; with no ESP board plugged, `detect --board esp32c3-supermini` listed the ports instead of guessing. Not run yet: the ESP at 460800 and its fallback (the C3 and the CYD were off USB) — the 460800 rate was used by hand earlier on the CYD's CH340 with `--baud` |
| SPI devices (`cs`, `bitOrder`, `read` fill, `writeRead`, `select`, `freq`) | yes (every board) | the generated Rust (unit test); **rp2040js** with SPI0 looped back: 13 ok / 0 failed of the real checks — 992,063 Hz reported for 1 MHz, modes 0–3, LSB first, fill bytes, `writeRead`, chip select held and automatic (the two timing checks fail there: the emulator clocks 32 bytes in 20 µs); **avr8js** with the hardware SPI looped back: 15 ok / 0 failed — modes, LSB first, fill bytes, `writeRead`, the chip select, and 32 bytes in 436 µs at 1 MHz / 196 µs at 8 MHz (the divider reports 1,000,000 and 8,000,000 Hz) | **partly**: the **Uno** (COM5) ran example 26 — clock 1,000,000 Hz, mode 0, loopback `skip` (no jumper yet). The C3 and the CYD were off USB; the CYD's SD example (the same driver through `xfer`) builds. A jumper MOSI→MISO (Uno D11→D12, C3 GPIO6→GPIO5) runs the whole test |
| Second UART, RS-485 (`mcu.uart`, `mcu.crc16`) | yes (every board) | the unit / pin tables (unit tests); the generated Rust; **rp2040js** with UART1 looped back to itself: 9 ok / 0 failed of the real checks — the divisor gave 9600 baud, `ping 1` read back, 3 raw bytes, `onReceive` twice, a line after `flush` (the emulator sends in no time, so the "flush waited 24 ms" check fails there: 23 µs); **avr8js** with a decoder on D3 and a feeder on D2 that answers 2 ms after the Uno stops sending: 10 ok / 0 failed — the bit-banged frames decode at 9600 baud and 23 back-to-back bytes were received right while the console interrupt ran | **partly**: the **Uno** (COM5) ran example 25 — CRC, baud, idle 3 ok / 0 failed, loopback `skip` (a software UART cannot hear its own echo). The CYD and the C3 were off USB when this was built: the hardware units (PL011, USART, esp-hal) are **built only**; a jumper from TX to RX on the C3 (GPIO21→GPIO20) or the CYD (GPIO22→GPIO27) runs the whole test. No RS-485 transceiver here: the DE sequence is untested on a bus |
| Second core (`mcu.spawn`, channels, atomics, mutexes) | yes (CYD, Pico, and the one-core chips take the `skip` path) | the generated Rust, the shared-global and main-core-peripheral checks (unit test) | **yes on the CYD** (example 23, 9 ok / 0 failed): core 1 reported its id over a str channel, counted the 2262 primes below 20000 and sent 10 progress reports; the atomic counter it incremented read 2262 on core 0; core 0's twenty 50 ms blinks took at most 50 ms meanwhile; the mutex was free again. The Pico path builds (no Pico here); the C3 and the Uno ran the one-core path (channel, atomic, mutex) |
| Hardware timers (`mcu.timer`) | yes (every board) | the generated Rust and the PWM conflicts (unit test) | **yes** (example 22, 14 ok / 0 failed on each): **Uno** 1 ms immediate timer 1000 ticks in 1 s, gaps 996..1004 µs (±4 µs jitter), one-shot at 50 ms, `delayMicros(500)` = 524 µs; **CYD** 999 ticks, gaps 837..1001 µs (one tick up to 163 µs late, the next early), 505 µs; **C3** 999 ticks, gaps 856..1001 µs, 502 µs. On all three the immediate timer kept its rate while the main loop spun (499–500 ticks in a busy 500 ms); normal timers ran 10× in 105 ms of `delay`, 30× during a 300 ms `while` loop and 30× during `delayMicros(300000)`, with no burst afterwards |
| Flash store (`mcu.storage`, `mcu.fs`) | yes (every board) | the fogufs core on a RAM flash: write / read / overwrite / remove / list, collection when a unit fills, mount after a "reset", an interrupted record, oversized records (4 unit tests); the generated Rust | **yes**: C3 SuperMini (COM7): the boot counter and the log survive resets (boot 1 → 3 → 5 → 7; each `run` resets twice: the flasher and the USB-JTAG port opening), the rotating log keeps its last lines; Uno (COM5, the EEPROM): boot 1 → 2 across a re-upload, the log grows; CYD (COM6): boot 1 → 2 → 3 across runs, 2 files and 2 keys listed, 32,104 of 32,760 bytes free. Found on the way: the ESP ROM reads flash by whole words — the first run showed garbage until the reads were aligned |
| ESP-NOW, both directions | yes | — | **yes, between the C3 SuperMini and the CYD (2026-11-05)**: each board broadcast "hello N" every 5 s and the other printed it with the sender's MAC and RSSI (−56…−70 dBm, 1–2 m apart); the C3 answered each one with a unicast `send(m.from(), …)` which the CYD received; `send` / `broadcast` returned true; nothing was lost over 70 s (example 16 on the CYD, a variant that replies on the C3) |

The CYD's screen and touch were checked by looking at the board: _(pending: colors,
orientation, touch mapping)_.

Bugs found by these runs and fixed: on the AVR, `a * b` could corrupt two bytes of the
caller's stack (compiler_builtins' `__mulosi4` writes a 4-byte overflow flag where
LLVM reserved a 2-byte C `int`; present since 0.1, seen as a `for x in [1, 7, 2, 1]`
loop reading zeros) — the AVR multiplies through a 64-bit product now; the AVR
temperature read −196 °C (the AREF capacitor still at 5 V after switching to the 1.1 V
reference) — it waits for the reference now; on the RP2040 a pin used only through
`onEdge` could report both edges in rp2040js (the pad's input enable is set now).

Untested on hardware means: the code follows the datasheets and the reference tools
(the Pico SDK's clock and UART set-up, espflash, esp-hal's and esp-radio's examples),
but nobody has watched it run on that board yet. Please report what happens.


**0.6.0 – 0.7.0** — bit operators, sized numbers, `char`, `pin.onChange` / `onClick` / `onDblClick`, the
`toolchain` command and the `mbed` platform with `nucleo-f446re` and `nucleo-f103rb`:

- the generated Rust is covered by unit tests (77 pass); examples 35 and 36 build for the
  NUCLEO-F401RE / F446RE / F103RB, the Blue Pill, the Pico, the Uno, the ESP32-C3 and the ESP32;
- **in the emulators** (`tests/emu/`: `bun install`, then `bun uno.ts file.hex seconds events` /
  `bun pico.ts file.bin seconds gpio events`, which press the button at the given times):
  example 36 (the self-test, with `char`) prints `29 ok, 0 failed` and then stops at its last line with
  `value out of range for its sized type` on the **Uno (avr8js)** and on the **Pico (rp2040js,
  `--console uart`)**; example 35 with one click (with contact bounce) and then a double click
  prints `click 1 (checksum 31)`, `click 2 (checksum 131)`, `double click`, `click 3 (checksum
  128)` and every change of the pin's level, on both — the interrupt path (pin-change interrupt
  on the AVR, GPIO interrupt on the RP2040) and the sampled one;
- `fogu mcu toolchain install pico` was run for real: with the target removed, `build` stops
  with the command to run, `install` adds it, and the build works again. The AVR (nightly +
  rust-src) and ESP32 (espup) installs were not exercised: they were already installed;
- **0.7.0, the Mbed OS backend**: see [Mbed OS projects](#mbed-os-projects-fogu-mcu-mbed) — five
  unit tests, one of which compiles the generated C++ with the host's g++ and runs it;
- **no board was connected for these versions**: nothing ran on hardware, and the STM32 and ESP
  families (and the two new NUCLEO boards) were built only. For the STM32 there is a Renode
  script, `tests/emu/nucleo.resc` (Renode's `stm32f4` platform, the console on `usart2`):
  `renode --disable-xwt --console -e '$elf=@app.elf; $out=@uart.txt; include @tests/emu/nucleo.resc'`.
  It was written but **not run**: the machine this was done on could not execute Renode.

### Firmware sizes

Bytes of flash from `fogu mcu build` for each example (Uno: flash / static RAM; ESP:
the app alone, about 24–29 KB more with the bootloader and partition table).

| Example | NUCLEO-F401RE | Blue Pill | Pico | Uno / Nano | ESP32-C3 | ESP32 | ESP32-2432S028 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 01-blink | 2904 | 2700 | 19512 | 3380 / 80 | 93056 | 88048 | 88048 |
| 02-blink-external-led | (ESP pin) | (ESP pin) | 19248 | (ESP pin) | 93536 | 88928 | 88928 |
| 03-button-led | 2512 | 2304 | 19196 | 888 / 11 | 93520 | 88416 | 88432 |
| 04-button-presses | 2788 | 2616 | 20700 | 3386 / 85 | 93104 | 88336 | 88336 |
| 05-serial-commands | 2324 | 2164 | 19548 | 1038 / 109 | 94000 | 88784 | 88816 |
| 06-non-blocking | 2920 | 2740 | 20804 | 3752 / 92 | 93296 | 88432 | 88432 |
| 07-counter | 3372 | 3204 | 21200 | 4862 / 80 | 93664 | 88752 | 88752 |
| 08-soft-pwm | 3156 | 3004 | 19812 | 3846 / 93 | 94016 | 89360 | 89360 |
| 09-runtime-error | 2832 | 2684 | 19476 | 3396 / 84 | 92816 | 87536 | 87536 |
| 10-hardware-pwm | 3864 | (no timer on PC13) | 19348 | (no PWM on D13) | 94928 | 90608 | 90592 |
| 11-temperature | 3012 | 2828 | 19620 | 4174 / 80 | 93136 | (no sensor) | (no sensor) |
| 12-events | 3884 | 3692 | 21304 | 4944 / 162 | 95984 | 93824 | 93840 |
| 13-i2c-scan | 3304 | 3080 | 19768 | 3880 / 80 | 101808 | 97264 | 97376 |
| 14-wifi-http-server | (no Wi-Fi) | (no Wi-Fi) | (no Wi-Fi) | (no Wi-Fi) | 514080 | 557248 | 557248 |
| 15-mqtt-client | (no Wi-Fi) | (no Wi-Fi) | (no Wi-Fi) | (no Wi-Fi) | 514640 | 556912 | 556944 |
| 16-espnow | (no Wi-Fi) | (no Wi-Fi) | (no Wi-Fi) | (no Wi-Fi) | 514096 | 561216 | 561216 |
| 17-cyd-display-touch | (no display) | (no display) | (no display) | (no display) | (no display) | (no display) | 133904 |
| 18-mac-address | (no Wi-Fi) | (no Wi-Fi) | (no Wi-Fi) | (no Wi-Fi) | 496400 | 546160 | 546160 |
| 19-sd-card | (needs `cs`) | (needs `cs`) | (needs `cs`) | (no RAM) | (needs `cs`) | (needs `cs`) | 123056 |
| 20-flash-storage | 14276 | 14060 | 27688 | 16198 / 796 | 98032 | 95744 | 95744 |
| 21-analog-read | — | — | — | 16106 / 509 | 96064 | — | 94336 |
| 22-timers | (built) | (built) | (built) | 14376 / 369 | 97120 | — | 94656 |
| 23-multicore | (built) | — | (built) | (built) | (built) | — | 95536 |
| 24-tasks | 15524 | 15420 | 29248 | 20826 / 1544 | 108640 | 107648 | 107648 |
| 25-uart-rs485 | 11024 | 10752 | 25620 | 11838 / 882 | 100752 | 97056 | 97056 |
| 26-spi-loopback | 9584 | 9340 | 25952 | 8852 / 306 | 100224 | 97648 | 97648 |
| 27-sleep-watchdog-reset | 15004 | 14840 | 28972 | 16636 / 584 | 100272 | 97744 | 97744 |
| 28-usb-keyboard-mouse | 25740 (Black Pill F401: 25556) | (no OTG) | 28120 | (no USB device) | (no USB device) | (no USB device) | (no USB device) |
| 29-rfid | 12612 | 12212 | 27168 | 14948 / 343 | 108016 | 105968 | 106032 |
| 30-lora | 9732 | 9408 | 25040 | 9984 / 227 | 98976 | 96096 | 96096 |
| 32-zigbee | 11240 | 11000 | 26200 | 12872 / 658 | 99792 | 97632 | 97632 |
| 33-interrupts | 13136 | 13012 | 27900 | 16328 / 844 | 100896 | 102320 | 102320 |
| 34-rtos | 17324 | 17180 | 31068 | 24250 / 1570 | 109040 | 107120 | 107120 |
| 31-ble | (no Bluetooth) | (no Bluetooth) | (no Bluetooth) | (no Bluetooth) | 223584 | 204656 | 204656 |

The Pico images carry the USB CDC console (rp2040-hal's USB driver, about 17 KB);
with `--console uart` they are 2–5 KB like the STM32 ones. On the Uno, strings live in
flash (read with `lpm`) and the panic messages in RAM, so programs that `print` use
about 80 B of its 2 KB. An ESP app without networking is about 90 KB, of which
38–41 KB are code and data (`build` prints both; the rest is the 64 KB alignment of
the image's flash segments); with networking 510–560 KB (the Wi-Fi blobs) and about
125 KB of RAM, most of it the 96 KB heap of the Wi-Fi driver and the sockets. The
display adds about 20 KB. Since 0.3.0 the STM32 and Pico images grew by about 50 bytes
(the build options and the output sink), the Uno ones by 6–14 bytes; example 11 on
the Uno grew by 500 bytes (the ADC waits for its reference after switching to 1.1 V).
Since 0.5.0 the STM32 and Pico images carry the UART hook of the interrupt dispatcher
(about 40 bytes); example 25 is 11 KB on the STM32 and the Uno because of `readLine`,
`str` values and the Modbus CRC, not the driver (about 1 KB).

## Mbed OS projects (`fogu mcu mbed`)

```
fogu mcu mbed app.fg                         # writes app-mbed/ for the NUCLEO-F401RE
fogu mcu mbed app.fg --board nucleo-f446re -o out/
fogu mcu mbed app.fg --print                 # the generated main.cpp only
```

writes an **Mbed OS 6 project in C++** for a board of the `mbed` platform: `main.cpp`
(generated from the Fogu program), `fogu_mbed.h` (the runtime: checked 32-bit ints,
`str`, pins, events on Mbed's `DigitalInOut` / `InterruptIn`), `CMakeLists.txt`,
`mbed_app.json` (console at 115200 baud), `mbed-os.lib` (Mbed OS 6.17) and a
`README.txt`. Build and flash it with Mbed's own tools:

```
cd app-mbed
pip install mbed-tools
mbed-tools deploy
mbed-tools compile -m NUCLEO_F401RE -t GCC_ARM --flash --sterm
```

or import the folder in Mbed Studio / Keil Studio Cloud. `fogu mcu` does not compile
it: Mbed OS needs the Arm GNU toolchain (`arm-none-eabi-gcc`).

What the backend covers, with the same rules as the default one (checked arithmetic,
runtime errors with the Fogu line, handlers run from `mcu.delay` / `mcu.poll` / the top
of a loop — never inside an interrupt):

| | |
| --- | --- |
| values | `int`, `bool`, `duration`, `str`, `char`, pins; the sized ints and their conversions |
| statements | `let` / `const`, assignment (also `+=` … `>>=`), `if` / `else`, `while`, `loop`, `for i in a..b`, `break`, `continue`, functions, `return` |
| expressions | arithmetic, comparisons, `&& \|\| !`, the bit operators, templates, `print`, `len`, `int`, `str`, `char`, `s.code()` |
| pins | `mcu.led()`, `mcu.button()`, `mcu.pin("PA5")`; `output input inputPullUp inputPullDown high low toggle write read` |
| time and events | `mcu.delay`, `mcu.delayMs`, `mcu.millis`, `mcu.poll`, `mcu.every`; `pin.onChange`, `onClick`, `onDblClick`, `onPress`, `onRelease`, `onEdge("both", …)`, with or without the interrupt |

Everything else — ADC, PWM, I2C, SPI, the serial input, `bytes`, tasks, storage,
networking — is **not in this backend**: it is a compile error with the line
(`mcu.temperature is not available on the mbed backend`), and the default backend has
it. Of the 36 examples, 10 compile for Mbed OS: 01, 03, 04, 06, 07, 08, 09, 12, 35
and 36 (the language, pins and events).

**How it was tested.** There is no Arm compiler on the machine this was written on, so
the generated C++ was never built against the real Mbed OS or run on a board. It is
compiled with the host's `g++ -std=c++17 -Wall -Wextra -Werror` against
`tests/mbed-mock/mbed.h` — a stand-in for the Mbed classes the code uses, over a
simulated clock and simulated pins — and run there by a unit test: example 36 prints
`29 ok, 0 failed` and stops at line 95 with the range error, and example 35, with a
bouncing click and then a double click, prints the three clicks with their checksums,
one `double click` and every change of the pin — the same as on the emulated Uno and
Pico. Running that test found (and fixed) a real fault: a second watcher on a button
removed the pull-up the first had set.

> **Mbed OS is retired**: Arm ended its support in July 2026. Its last release still
> builds and runs, but new projects are better served by the default backend, which
> supports the same boards without Mbed OS.

## Toolchains

`flash`, `run file.bin/.hex/.uf2`, `monitor`, `detect` and `ports` need nothing else.
`build` and `run app.fg` need Rust ([rustup.rs](https://rustup.rs)) on the machine that compiles.
The tool installs the rest for a board:

```
fogu mcu toolchain                       # what every board needs, and whether it is installed
fogu mcu toolchain install uno           # install what the Uno needs (a board, a chip or `all`)
```

```
  ready     target thumbv7em-none-eabihf                         nucleo-f401re, nucleo-f411re, nucleo-f446re, blackpill-f401, blackpill-f411
  ready     target thumbv7m-none-eabi                            nucleo-f103rb, bluepill
  ready     target thumbv6m-none-eabi                            pico
  ready     target avr-none (toolchain nightly)                  uno, nano, nano-old
  ready     target riscv32imc-unknown-none-elf                   esp32c3-devkitm, esp32c3-supermini
  ready     target xtensa-esp32-none-elf (toolchain esp)         esp32-devkitc, esp32-2432s028, esp32-2432s028-2usb
```

`install` runs the commands of this table (and nothing when the toolchain is already there):

| Boards | Install (Linux, macOS and Windows alike) |
| --- | --- |
| STM32F4 (NUCLEO, Black Pill) | `rustup target add thumbv7em-none-eabihf` |
| STM32F1 (Blue Pill) | `rustup target add thumbv7m-none-eabi` |
| Pico | `rustup target add thumbv6m-none-eabi` |
| Uno, Nano | `rustup toolchain install nightly --component rust-src` (AVR is a tier-3 target: `core` is built from source; the linker is the nightly's rust-lld — **avr-gcc is not needed**) |
| ESP32-C3 | `rustup target add riscv32imc-unknown-none-elf` |
| ESP32 | `cargo install espup --locked` (or a binary from github.com/esp-rs/espup/releases), then `espup install --targets esp32` (about 1.7 GB: the Xtensa Rust toolchain `esp` and the Xtensa GCC linker; fogu-mcu finds that linker by itself, no need to source `export-esp.sh`) |

When something is missing, `fogu mcu build` stops before cargo and prints the exact
command to run. The first program with a display or with networking downloads and
compiles those crates as well (`mipidsi`, `embedded-graphics`; `esp-radio`,
`esp-rtos`, `esp-alloc`, `smoltcp`): a few minutes once. The first build of a board downloads and compiles its crates
(STM32/Pico/AVR: under a minute; ESP: 1–2 minutes); later builds take seconds.

## Flashing each board

**NUCLEO** (ST-Link drive): `fogu mcu flash app.bin [--drive D:]` copies the image to
the drive, waits for the programming and checks for `FAIL.TXT`. The console port is
found by the ST-Link USB ID, the drive by its `DETAILS.TXT`/`MBED.HTM`. The drive
always writes from 0x08000000 (this ST-Link firmware ignores `.hex` files): an image
linked higher (e.g. above a bootloader, `--address 0x08004000` for a `.bin`) is refused
unless `--fill` is given, which pads the gap with 0xFF and so **erases** what was there.

**Blue Pill / Black Pill** (STM32 serial bootloader, AN3155): BOOT0 = 1, reset,
`fogu mcu flash app.hex --board bluepill [--port COM5] --go` (without `--port`, the one
USB-serial adapter on the PC). It syncs, reads the chip
ID, erases only the pages/sectors it writes, writes, reads back and starts the program
with `Go`. Wiring below. A chip with read or write protection (some Blue Pill clones
ship that way) refuses to be written: `--unprotect` sends Readout Unprotect and Write
Unprotect first; the chip then erases its whole flash and resets into the bootloader,
and the tool reconnects. Option bytes are never written otherwise.

**Raspberry Pi Pico** (UF2): the first time, unplug the Pico, hold **BOOTSEL**, plug it
in, release BOOTSEL: a drive `RPI-RP2` appears. `fogu mcu flash app.uf2 --board pico
[--drive E:]` copies the UF2 there; the boot ROM programs the flash and reboots into the
program (the drive disappears, which is how the tool knows it worked). From then on a
Fogu program with the USB console (the default) shows up as a serial port, and `flash`
/ `run` reboot it into BOOTSEL by themselves by opening that port at 1200 baud (the
"1200 baud touch" of the Arduino boards), wait for the drive and copy the new UF2. A
program built with `--console uart` has no USB: hold BOOTSEL again for each upload.
The `.uf2` can also be copied by hand.

**Arduino Uno / Nano** (STK500v1): `fogu mcu flash app.hex --board uno [--port COM5]`.
The tool resets the board with DTR/RTS like avrdude, syncs with the bootloader (twice,
with a reset each time), checks the signature (1E 95 0F), writes every 128-byte page,
reads them back and leaves programming mode, which starts the program. `--baud N`
overrides the bootloader speed (the bootloader's own rate is fixed: 115200 on a current
Uno / Nano, 57600 on `nano-old`, so there is nothing faster to pick).

**ESP32-C3 / ESP32** (ESP ROM bootloader, through `espflash`):
`fogu mcu flash app.bin --board esp32c3-devkitm [--port COM7]`. It puts the chip into
download mode with DTR/RTS, uploads the flasher stub, writes the bootloader, partition
table and app (skipping what is unchanged), verifies them (`--no-verify` skips it) and
resets the chip. Through a USB-serial bridge (CH340, CP2102) it talks at **460800
baud** and falls back to 115200 on the later attempts when the fast link fails; the
C3's USB-Serial-JTAG has no baud rate; `--baud N` fixes one. The `.bin` is a merged
image: on the C3 it starts at flash offset **0x0**, on the ESP32 at **0x1000** (so other
tools can write it too, e.g. `esptool.py write_flash 0x0 blink.bin`). `flash app.elf`
also works. When the link drops while connecting (seen with the CYD's CH340) or the
C3's USB port re-enumerates during the reset, the tool waits for the port and tries
again, three attempts in all; the summary line gives the rate (KB/s).

## Wiring

### Blue Pill, Black Pill: USB-serial adapter

```
  USB-serial adapter (CH340 / CP2102 / FTDI, set to 3.3 V)        STM32 board
  ┌──────────────────────┐                                   ┌─────────────────┐
  │                  TX ─┼──────────────────────────────────▶│ PA10 (USART1 RX)│
  │                  RX ◀┼───────────────────────────────────┤ PA9  (USART1 TX)│
  │                 GND ─┼───────────────────────────────────┤ GND             │
  │                3.3V ─┼─ (only if the board is not powered│ 3.3V            │
  └──────────────────────┘    by its own USB; never 5 V on 3.3V)               │
                                                             │ BOOT0 jumper    │
                                                             └─────────────────┘
  To flash: BOOT0 = 1, press RESET  →  fogu mcu flash app.hex --port COM5 --go
  To run:   BOOT0 = 0, press RESET     (or use --go once after flashing)
```

`fogu mcu run app.fg --board bluepill --port COM5` flashes through the bootloader,
jumps to the program (`Go`) and then listens on the same adapter (115200 8N1).

The NUCLEO needs no wiring: its ST-Link connects USART2 (PA2/PA3) to the virtual COM
port. Its STM32 bootloader listens on USART1 PA9/PA10 (and PD5/PD6), not PA2/PA3, so
the serial flasher cannot reach a NUCLEO through the ST-Link COM port. Use the drive.

### Raspberry Pi Pico: console

By default `print` goes to the **Pico's own USB connector**: the program is a USB CDC
serial device ("Fogu MCU console (Pico)", VID 2E8A), so no wiring is needed and `fogu
mcu run` finds the port by itself. What the program prints before a terminal opens the
port waits in a 256-byte queue, so the first lines are not lost. With
`--console uart` (`build` and `run`), `print` goes to **UART0 on GP0 (TX) and GP1 (RX)**
instead, and the image shrinks from about 19 KB to 2 KB; connect a 3.3 V USB-serial
adapter, or a second Pico running the Debug Probe firmware:

```
  adapter RX ◀── GP0 (pin 1)      adapter TX ──▶ GP1 (pin 2)      adapter GND ── GND (pin 3)
```

Then `fogu mcu monitor --port COM6`. Without an adapter the program still runs (the LED
blinks); `run` just flashes and says that there is no console port. The Pico **W** is
not supported: its LED is driven by the Wi-Fi chip.

### Arduino Uno / Nano, ESP boards

No wiring: the USB port is both the bootloader and the console (115200 8N1). On the
Arduinos D0/D1 are that serial line, so they cannot be used as GPIO. On the
ESP32-C3-DevKitM-1 use an external LED (example 2); on ESP32 boards that have one, the
blue LED is on GPIO2.

## Building in WSL, flashing from Windows

WSL cannot open COM ports or see USB drives, so build in WSL and flash with the Windows
`.exe` of the tool (`cargo build --release --target x86_64-pc-windows-gnu` in `tool/`):

```sh
# in WSL
W=/mnt/c/Users/<you>/AppData/Local/Temp/fogu-mcu; mkdir -p $W
fogu mcu build examples/01-blink.fg                         -o $W/blink        # NUCLEO → blink.bin
fogu mcu build examples/01-blink.fg --board pico            -o $W/blink-pico   # → blink-pico.uf2
fogu mcu build examples/01-blink.fg --board uno             -o $W/blink-uno    # → blink-uno.hex
fogu mcu build examples/01-blink.fg --board esp32c3-devkitm -o $W/blink-c3     # → blink-c3.bin
cp tool/target/x86_64-pc-windows-gnu/release/fogu-mcu.exe $W/
```

```powershell
# in PowerShell
cd $env:LOCALAPPDATA\Temp\fogu-mcu
.\fogu-mcu.exe ports
.\fogu-mcu.exe run blink.bin                                  # NUCLEO
.\fogu-mcu.exe run blink-pico.uf2 --board pico                # Pico (BOOTSEL the first time)
.\fogu-mcu.exe run blink-uno.hex --board uno --port COM5
.\fogu-mcu.exe run blink-c3.bin --board esp32c3-devkitm --port COM7
.\fogu-mcu.exe detect --board uno --port COM5
.\fogu-mcu.exe monitor --port COM3
```

## Troubleshooting / FAQ

**`build` stops with "install …" / "cannot run cargo".** The Rust target or toolchain
for that chip is missing. Run the command it prints (see [Toolchains](#toolchains));
for an Uno that is the nightly with `rust-src`, for an ESP32 it is `espup`.

**`error: unknown board 'x'`.** Run `fogu mcu boards` and pass one of the names exactly
(`nucleo-f401re` is the default when `--board` is left out).

**`'GPIO4' is not a pin name of …`.** Pin names are per chip; the `--board` is probably
not the board you have, or the program was written for another family (see the pin
names under [Boards](#boards)).

**`no serial ports found` / the port is not listed.** Run `fogu mcu ports`. Check the
USB cable carries data, install the CH340/CP210x driver on Windows, and on WSL flash
from Windows (above). On Linux, a "Permission denied" opening `/dev/ttyUSB0` or
`/dev/ttyACM0` usually means your user is not in the `dialout` group
(`sudo usermod -aG dialout $USER`, then log in again).

**The Arduino does not answer.** Try `--board nano-old` (57600 baud), close any other
program that holds the port (the Arduino IDE's serial monitor), or press RESET just
before the command on boards without auto-reset.

**The ESP does not enter download mode.** Hold BOOT, press and release RESET (EN),
release BOOT, then run the command.

**The Pico shows no output.** With the default USB console, the Pico must appear as a
serial port after the upload (`fogu mcu ports`: "Raspberry Pi"); on Linux it is
`/dev/ttyACM*`. The program sends only while a terminal holds the port open (DTR),
which `monitor` does. If it was built with `--console uart`, `print` goes to GP0/GP1:
wire a USB-serial adapter (see [Wiring](#raspberry-pi-pico-console)), and each upload
needs BOOTSEL.

**The Pico does not reboot into BOOTSEL for a new upload.** The 1200 baud touch needs a
running Fogu program with the USB console; after a `--console uart` build, a crash, or
on a fresh Pico, hold BOOTSEL while plugging it in.

**A C3 SuperMini shows nothing.** Build with `--board esp32c3-supermini`: its USB port is
the chip's USB-Serial-JTAG, not a UART bridge, and the DevKitM profile prints to UART0.

**The LED does not blink on the ESP32-C3-DevKitM-1.** Its LED is a WS2812; use an
external LED (example 2). The console output works either way.

**The Blue Pill LED is on when I call `low()`.** It is active low.

**`mcu.wifi.connect` returns false.** Print `mcu.wifi.error()`. The ESP chips use
2.4 GHz networks only: `NoAccessPointFound` for a network you can see from a laptop
usually means it is on 5 GHz (a Windows mobile hotspot on "Auto" band follows the
laptop's own 5 GHz connection: set it to 2.4 GHz). Check the name and password (WPA2
or open) and that the board is in range (`mcu.wifi.scan()` lists what it sees). Use `mcu.wifi.accessPoint(...)` to test
without a network: the board is then http://192.168.4.1/.

**The CYD's colors are wrong or the screen stays white.** The two-USB version has an
ST7789: `--board esp32-2432s028-2usb`. Swapped red and blue: `mcu.display({ bgr: false })`;
a negative image: `{ invert: true }`. Touch off by a few pixels: measure the raw
values at the edges with `touch.rawX()` / `rawY()` and pass them to
`mcu.touch({ xMin, xMax, yMin, yMax })`.

**A program that runs in Fogu does not compile.** It uses something outside the subset
(see [Supported Fogu subset](#supported-fogu-subset)); the error names the line.

## Limitations

What remains, and why (the earlier ones that are gone are listed below the list):

- **Handlers** run at `delay` / `poll` points and loop turns, so a normal handler
  waits for the statement that is running; `{ immediate: true }` runs pin, timer and
  serial handlers inside the interrupt, with the restrictions the compiler checks (no
  waits, no prints, no I2C / SPI / network; example 33). On the ESP chips the console
  is polled, so `serial.onReceive` is not immediate there. Interrupt priorities exist
  on the NVIC chips only (STM32, RP2040).
- **No DMA, no I2C / SPI slave**: the drivers are polled masters. `mcu.deepSleep`
  exists on every chip (see example 27 for the depth each one reaches: the Pico only
  stops its PLL). A second UART receives by interrupt on the RP2040 and STM32, from the
  FIFO at poll points on the ESP chips, and only inside `read` on the Uno (a
  software UART, 9600 baud at most, 8N1).
- **Values have fixed capacities**: `str` and `bytes` hold at most 255 bytes
  (`--text`, `--bytes`; a length byte), copied by value; no lists, maps or floats.
  The console queues are powers of two up to 16 KB (256 on the AVR, where a 16-bit
  index could not be read atomically).
- **STM32**: F1 and F4 families only (other families have other clock trees and
  peripheral blocks).
- **Pico: no second core.** The runtime's shared state (console queues, the event
  bits, the output sink) assumes one core; running Fogu code on core 1 safely needs
  the SIO spinlocks around all of it, which is not done yet. The USB console still
  costs about 17 KB of flash (`--console uart` avoids it). `--boot2` covers the flash
  chips the Pico SDK has second-stage bootloaders for; a board with yet another chip
  can try `generic_03h`. **No Pico W Wi-Fi**: its CYW43 radio needs its firmware
  blobs (about 230 KB), a PIO-based SPI link and the asynchronous `cyw43` driver,
  while this runtime is register-level and synchronous; for networking use an ESP
  board.
- **Arduino**: `int` is 32-bit as in Fogu (the language's int), which is slower on an
  8-bit core. No pull-downs: the ATmega328P has none (an external resistor, or
  `inputPullUp()` and an inverted reading). D6 cannot do PWM: it is Timer0's
  compare A, which makes the millisecond tick; D5 (Timer0's other channel) has PWM at
  1 kHz only for the same reason. The temperature sensor's factory spread is about
  ±10 °C: calibrate with `mcu.temperature({ offset, gain })`. AVR builds need the
  nightly toolchain: `avr-none` is a tier-3 Rust target whose `core` is built from
  source, which only nightly allows.
- **ESP**: no TLS; Bluetooth LE as a beacon and a scanner only (`mcu.ble`: no GATT,
  no connections — that needs a host stack); IPv4 only, at most 16 connections. ADC1 pins only: ADC2 shares its hardware
  with Wi-Fi on the ESP32 and is not calibrated on the C3. The classic ESP32 has no
  temperature sensor in this runtime (its sensor is undocumented and was removed from
  Espressif's documentation) and needs the `esp` toolchain from espup (Xtensa is not
  in upstream Rust). Images without networking are about 90 KB, of which 38–41 KB are
  code and data: the rest is the 64 KB alignment of the app's flash segments, which the
  ESP image format needs; with networking about 510–590 KB (the Wi-Fi blobs). The C3's
  USB-Serial-JTAG console keeps the last `--tx-queue` bytes while no host reads, then
  drops the oldest (it cannot tell whether a terminal is open).
- **Flashing**: the serial bootloaders never write option bytes, fuses, lock bits or
  eFuses (a wrong value can brick a chip, and eFuses cannot be undone). On the STM32,
  `--unprotect` (explicit) removes read and write protection: the chip erases all of
  its flash first, which is what makes it safe. The STM32 flasher only writes inside
  main flash. The ST-Link drive writes a `.bin` from 0x08000000; an image that starts
  higher needs the serial bootloader, or `--fill` (explicit), which pads the gap with
  0xFF and so erases it.

Gone since 0.3: the build lock (a second build into the same cache waits), the
PLL clocks and `--clock`, `--boot2`, configurable `bytes` / queue sizes, string
values, serial events, immediate handlers, PWM on D5, temperature calibration, Wi-Fi,
TCP/UDP/HTTP/WebSocket/MQTT and ESP-NOW, the CYD display and touch, and the AVR
multiplication bug (see [What was tested](#what-was-tested-and-how)).

## How it works

```
app.fg ──fogu-core Lexer/Parser──▶ Fogu AST ──compiler.rs──▶ main.rs (no_std Rust)
                                         + rt.rs (runtime: chip part + shared part), board.rs, linker files, Cargo.toml
     cargo build --release --target <chip target>                ▼
           ELF ──▶ STM32: .hex .bin │ Pico: .uf2 (+ .bin .hex) │ AVR: .hex .bin │ ESP: .bin (bootloader + partition table + app)
                                                                 ▼
 flash: ST-Link drive │ STM32 serial bootloader (AN3155) │ RPI-RP2 drive (UF2) │ Arduino bootloader (STK500v1) │ ESP ROM bootloader
                                                                 ▼
                              monitor: the serial console at 115200 8N1
```

- **One Rust binary, `fogu-mcu`** (`tool/`), for Linux and Windows; `fogu mcu` runs it
  from the package's `bin/` folder or from `tool/target/release/`. It depends on
  `fogu-core` (by path) for the lexer and parser, `serialport`, `object` (ELF) and
  `espflash` (as a library) for the ESP image format and ROM bootloader protocol. The
  Intel HEX and UF2 writers/readers and the AN3155 and STK500v1 protocols are written
  here (no objcopy, stm32flash, picotool, avrdude or esptool needed).
- **The generated firmware** is one crate per board in a cache (`~/.cache/fogu-mcu`,
  `%LOCALAPPDATA%\fogu-mcu` on Windows, or `$FOGU_MCU_HOME`) with a shared `target/`,
  so dependencies compile once; builds into one cache take turns (a lock file).
  `rt.rs` is a chip part (`tool/runtime/stm32.rs`, `rp2040.rs`, `avr.rs`, `esp.rs`),
  the optional parts a program needs (`esp_display.rs`, `esp_net.rs`), then the
  shared part (`common.rs`: printing through an output sink — the console, a `str`
  being built or a network message —, `str` and `bytes`, `**`, the events, the panic
  handler that prints the Fogu line). Each Rust line is mapped back to its Fogu line
  for runtime error messages. `board.rs` holds the build options (clock, boot2,
  capacities, queue sizes).

| Chip | Runtime | Why |
| --- | --- | --- |
| STM32F1/F4 | direct register access + `cortex-m-rt` | pins by name, one runtime for F1 and F4, 2.5–3.5 KB images, no HAL API churn |
| RP2040 | direct register access + `cortex-m-rt` + `rp2040-boot2`; `rp2040-hal`'s USB driver with `usb-device` / `usbd-serial` for the USB console only | the set-up the runtime needs (crystal, PLLs, resets, SIO, PL011 UART, TIMER, ADC, PWM, DW_apb_i2c, PL022 SPI) stays small, while `rp2040-hal`'s typed pins do not fit `mcu.pin("GP15")`. Images are 2–4 KB with the UART console, about 19 KB with the USB one |
| ATmega328P | direct register access, plus its own vector table, start-up code and `__mulsi3` in assembly | so the firmware links with **rust-lld alone**: no avr-gcc / avr-libc. Printed strings and the line map are kept in flash and read with `lpm` |
| ESP32-C3, ESP32 | `esp-hal` 1.2 for start-up, clocks, watchdogs and the UART driver; GPIO, LEDC PWM, ADC1, I2C0, SPI2 and the C3's USB-Serial-JTAG through the registers. Only in programs that use them: `mipidsi` + `embedded-graphics` for the display (`esp_display.rs`), `esp-radio` + `esp-rtos` + `esp-alloc` + `smoltcp` for the network (`esp_net.rs`) | an ESP chip needs far more set-up before `main` (watchdogs, clock tree, flash cache, app descriptor for the ESP-IDF bootloader); esp-hal and esp-radio are the maintained way to do it |

## Building the tool

```sh
cd libs/mcu/tool
cargo build --release                                   # → target/release/fogu-mcu
cargo build --release --target x86_64-pc-windows-gnu    # → target/x86_64-pc-windows-gnu/release/fogu-mcu.exe
cargo test --release                                    # unit tests: AN3155, STK500v1, UF2, HEX, ESP layout, compiler, …
```

## Files

```
libs/mcu/
  fogu.json, LICENSE, README.md
  examples/01-blink.fg … 75-lcd-parallel.fg
  drivers/*.fg                device drivers in Fogu (see Drivers)
  tests/drivers/              a test per driver: NAME.fg, NAME.json (simulated devices), NAME.expected; check.sh, run.sh
  tests/host/                 the host simulator: run.fg, harness.fg, prep.fg, mcu.fg (the simulated mcu module), sim_*.fg (devices)
  tests/emu/                  the rp2040js / avr8js runners and their device models
  tool/runtime/common.rs      shared runtime: output sink, printing, str, bytes, **, events (poll, immediate), console rings, panic handler
  tool/runtime/stm32.rs       STM32F1/F4: clocks, GPIO, USART, EXTI, ADC, timers (PWM), I2C, SPI
  tool/runtime/rp2040.rs      RP2040: boot2, XOSC/PLL clocks, SIO GPIO, GPIO interrupts, TIMER, ADC, PWM, I2C, SPI
  tool/runtime/rp2040_uart.rs   its UART0 console
  tool/runtime/rp2040_usb.rs    its USB CDC console (rp2040-hal usb), 1200 baud touch → BOOTSEL
  tool/runtime/avr.rs         ATmega328P: vectors, start-up, __mulsi3, GPIO, PCINT, USART0, Timer0, ADC, PWM, TWI, SPI
  tool/runtime/esp.rs         ESP32-C3 / ESP32 on esp-hal: GPIO, edge interrupts, UART0, time, LEDC PWM, I2C0, SPI2
  tool/runtime/esp_c3.rs      ESP32-C3: ADC1, temperature sensor, USB-Serial-JTAG console
  tool/runtime/esp_32.rs      ESP32: ADC1
  tool/runtime/esp_display.rs ESP: SPI TFT (mipidsi, embedded-graphics) and XPT2046 touch
  tool/runtime/esp_net.rs     ESP: Wi-Fi (esp-radio), smoltcp, TCP, UDP, DHCP server, HTTP, WebSocket, MQTT, ESP-NOW
  tool/runtime/tasks.rs       the preemptive scheduler (PendSV + SysTick on the Cortex-M, the tick frame on the AVR), priority hooks, CPU time
  tool/runtime/tasks_esp.rs   the same `mcu.task` API on esp-rtos (ESP chips)
  tool/runtime/cores.rs       the second core (`mcu.spawn`), channels, atomics, mutexes with priority inheritance
  tool/runtime/fs_core.rs, fs.rs   the flash store (`mcu.storage`, `mcu.fs`) and its flash drivers
  tool/runtime/sd.rs          microSD cards (embedded-sdmmc over mcu.spi)
  tool/runtime/esp_ui.rs      widgets (`mcu.ui`) on the display
  tool/runtime/zigbee.rs      mcu.zigbee: Digi XBee API frames on a second UART (transmit, receive, AT commands)
  tool/runtime/esp_ble.rs     mcu.ble: esp-radio's BLE controller through raw HCI — advertising, scanning, the devices heard
  tool/runtime/lora.rs        mcu.lora: SX1276 / SX1278 LoRa modem over SPI (send, continuous receive, RSSI / SNR)
  tool/runtime/rfid.rs        mcu.rfid: MFRC522 (SPI) and PN532 (I2C) readers, ISO 14443A anticollision, MIFARE Classic blocks
  tool/runtime/usb_hid.rs     mcu.usb: USB keyboard / mouse (usbd-hid) on the Pico's console device or the STM32F4's OTG_FS
  tool/runtime/uart.rs        mcu.uart: a second UART per chip (PL011, USART, esp-hal, a software UART on the AVR), RS-485 direction pin, Modbus CRC
  tool/src/main.rs        CLI: ports, boards, build, rust, inspect, flash, detect, monitor, run
  tool/src/compiler.rs    Fogu AST → Rust, type checks, line map, board.rs
  tool/src/periph.rs      which pins reach the ADC, PWM timers, I2C and SPI units of each chip
  tool/src/firmware.rs    firmware crate per chip, toolchain checks, cargo build, ELF → files
  tool/src/image.rs       ELF loading, Intel HEX writer/reader, vector table check
  tool/src/uf2.rs         UF2 writer/reader, RPI-RP2 drive
  tool/src/stk500.rs      STK500v1 (Arduino bootloader) protocol
  tool/src/esp.rs         ESP image layout and ROM bootloader (via espflash)
  tool/src/an3155.rs      STM32 serial bootloader protocol
  tool/src/msd.rs         ST-Link mass-storage flashing, drive discovery
  tool/src/chips.rs       chips, boards, pin names, bootloader chip IDs, flash layouts
```
