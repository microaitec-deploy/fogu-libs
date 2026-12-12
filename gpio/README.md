# gpio

**GPIO, PWM, I2C and SPI for the Raspberry Pi from Fogu.** Blink LEDs, read
buttons with debounced edge events, dim lights and drive servos with PWM,
talk to I2C sensors and SPI chips, all with Fogu's errors-as-values style
and without blocking your other `fg` tasks.

```fogu
import gpio from "gpio"

let led = gpio.output(17)?
let button = gpio.input(27, { pull: "up" })?
button.on("falling", fn(ev) { led.toggle() }, { debounce: 20ms })?
```

Declare a pin, a bus, a device or a watch with `let`: its methods change it (`close()`, the next
event), and since Fogu 0.8.9 a `const` freezes the value it holds.

- Uses the **Linux GPIO character device** (`/dev/gpiochipN`). It works on
  every Raspberry Pi, including the **Pi 5**, where the old `/dev/gpiomem`
  and sysfs approaches stopped working. It also works on other Linux boards.
- Supported boards and systems: **Pi 3, 4, 5, Zero 2 W** (and CM3/CM4/CM5),
  **Raspberry Pi OS 64-bit** (Bookworm or newer) and **32-bit** (see
  [Limitations](#limitations)).
- Includes a **mock backend**: a simulated 28-line chip, I2C register
  devices and an SPI loopback. You can write and test your program on a PC,
  then run it unchanged on the Pi.
- Native core in Rust (`native/`, built on the pure-Rust
  [`gpiocdev`](https://crates.io/crates/gpiocdev) crate), reached through
  `fogu:ffi`. Prebuilt binaries ship in the package, so you don't need Rust
  to use it.

## Contents

- [Quick start on a Raspberry Pi](#quick-start-on-a-raspberry-pi)
- [Developing on a PC: the mock backend](#developing-on-a-pc-the-mock-backend)
- [Wiring notes](#wiring-notes)
- [Permissions](#permissions)
- [API](#api)
- [Examples](#examples)
- [How it works](#how-it-works)
- [Troubleshooting](#troubleshooting)
- [Limitations](#limitations)
- [Building the native library](#building-the-native-library)

## Quick start on a Raspberry Pi

1. Install Fogu with the install script from your Fogu server (the website
   shows the exact command). It picks the `linux-arm64` or `linux-armv7`
   build for your Pi:

   ```sh
   curl -fsSL https://<fogu-server>/install.sh | sh
   ```

2. Create a project and add the library:

   ```sh
   mkdir blink && cd blink
   fogu init
   fogu add gpio
   ```

3. Wire an LED: **GPIO17 (header pin 11) → 330 Ω resistor → LED long leg**,
   then **LED short leg → GND (pin 9)**.

4. Write `main.fg`:

   ```fogu
   import gpio from "gpio"
   import time from "fogu:time"

   let led = gpio.output(17)?
   for i in 0..10 {
       led.toggle()?
       time.delay(500ms)
   }
   led.close()
   ```

5. Run it: `fogu main.fg`.

If you get *permission denied*, see [Permissions](#permissions).

## Developing on a PC: the mock backend

On a machine without GPIO, switch to the simulated chip:

```sh
FOGU_GPIO_MOCK=1 fogu main.fg
```

or, in code, call `gpio.mock(true)` before opening pins. On Windows and macOS
the mock is the default, because the real backend needs Linux.

The mock simulates:

| Part | Behaviour |
| --- | --- |
| GPIO | Chip `gpiochip0` (label `fogu-mock`) with lines `GPIO0`…`GPIO27`. Outputs read back what they drive. Inputs read the level set by `gpio.mockSet(pin, v)`, or their pull resistor (up → 1, down/off → 0). Changing the level of a watched input queues edge events. With a `debounce`, the event arrives once the level has been stable for that long, the same way the kernel does it. |
| I2C | Every bus exists. Add a device with `gpio.mockI2c(bus, addr, regs?)`: 256 byte registers and an auto-incrementing register pointer, which is how most sensors and EEPROMs behave. `gpio.mockI2cRegs(bus, addr)` returns the registers so a test can check what was written. |
| SPI | A loopback, as if MISO were wired to MOSI: `transfer` returns what it sent. |
| PWM | Channels record their settings. `pwm.info()` shows them. |

```fogu
import gpio from "gpio"

gpio.mock(true)
let btn = gpio.input(27, { pull: "up" })?
let w = btn.watch("falling")?
gpio.mockSet(27, 0)                  // "press" the button
print(w.next(1s).edge)               // falling
```

The tests in `tests/` and every example run this way. Run them with
`fogu tests/run.fg` from `libs/gpio`.

## Wiring notes

- **Pin numbers are BCM GPIO numbers**: `gpio.output(17)` is GPIO17, which
  is **header pin 11**. Other ways to name a pin:
  - `"GPIO17"` or `"BCM17"`;
  - a header pin, `"PIN11"` (or `"BOARD11"`, `"P1-11"`);
  - any kernel line name from `gpio.lines()`, for example `"ID_SDA"`.

  `gpio.physical(11)` returns `17`.
- **3.3 V logic. Never put 5 V on a GPIO.** For a 5 V signal (HC-SR04 echo,
  5 V sensors, Arduino outputs), use a voltage divider (1 kΩ + 2 kΩ) or a
  level shifter.
- **Current**: a GPIO can source or sink only a few mA (around 16 mA per pin
  and about 50 mA in total). Always put a resistor (220–470 Ω) in series
  with an LED. Drive relays, motors and LED strips through a transistor,
  MOSFET or driver board, and give inductive loads a flyback diode.
- **Buttons**: wire the button between the GPIO and GND, use
  `{ pull: "up" }`, and watch `"falling"` edges. A press reads 0. Add
  `activeLow: true` if you'd rather read 1 while it is pressed.
- **Pins with other functions**: GPIO2/3 (I2C1, with fixed 1.8 kΩ pull-ups),
  GPIO7–11 (SPI0), GPIO14/15 (UART), GPIO0/1 (ID EEPROM; leave them alone).
  When an interface is enabled, the kernel owns its pins and requesting them
  as GPIOs fails with *busy*.

40-pin header (BCM numbers):

```text
           3V3  (1) (2)  5V
 GPIO2 / SDA1   (3) (4)  5V
 GPIO3 / SCL1   (5) (6)  GND
        GPIO4   (7) (8)  GPIO14 / TXD
          GND   (9) (10) GPIO15 / RXD
       GPIO17  (11) (12) GPIO18 / PWM0
       GPIO27  (13) (14) GND
       GPIO22  (15) (16) GPIO23
          3V3  (17) (18) GPIO24
GPIO10 / MOSI  (19) (20) GND
 GPIO9 / MISO  (21) (22) GPIO25
GPIO11 / SCLK  (23) (24) GPIO8 / CE0
          GND  (25) (26) GPIO7 / CE1
 GPIO0 / ID_SD (27) (28) GPIO1 / ID_SC
        GPIO5  (29) (30) GND
        GPIO6  (31) (32) GPIO12 / PWM0
GPIO13 / PWM1  (33) (34) GND
GPIO19 / PWM1  (35) (36) GPIO16
       GPIO26  (37) (38) GPIO20
          GND  (39) (40) GPIO21
```

## Permissions

On Raspberry Pi OS, `/dev/gpiochip*` belongs to the `gpio` group,
`/dev/i2c-*` to `i2c`, and `/dev/spidev*` to `spi`. The default user is
already in all three. For any other user:

```sh
sudo usermod -aG gpio,i2c,spi $USER
# then log out and back in (or: newgrp gpio)
```

Hardware PWM is configured through `/sys/class/pwm`. Raspberry Pi OS's udev
rules give that to the `gpio` group too. Running as root works, but you
shouldn't need it.

Enable the interfaces you use (then reboot):

| Interface | Enable with | Device |
| --- | --- | --- |
| I2C | `sudo raspi-config nonint do_i2c 0` or `dtparam=i2c_arm=on` | `/dev/i2c-1` (GPIO2/3) |
| SPI | `sudo raspi-config nonint do_spi 0` or `dtparam=spi=on` | `/dev/spidev0.0`, `/dev/spidev0.1` |
| Hardware PWM | `dtoverlay=pwm-2chan` (GPIO18 + GPIO19) or `dtoverlay=pwm,pin=12,func=4` | `/sys/class/pwm/pwmchip*` |

The config file is `/boot/firmware/config.txt` (Bookworm and newer) or
`/boot/config.txt` (older systems).

## API

`import gpio from "gpio"`. Functions that can fail return `value, error`.
Don't chain a method onto `?` (`f()?.x` parses as optional chaining, which
hides the error): write `const p = f()?` and then `p.x`.
Use `?` to propagate the error, or `const [v, err] = …` to handle it.
Operational problems (permission, busy line, no I2C answer, closed object)
come back as `error` values. Programming mistakes, such as a bad option
value, stop the program with a message.

### Module

| Function | Returns | Description |
| --- | --- | --- |
| `output(pin, opts?)` | `Pin` | Requests a line as an output. Options: `initial` (0), `activeLow` (false), `drive` (`"push-pull"`, `"open-drain"`, `"open-source"`), `chip`, `consumer` (`"fogu-gpio"`, shown by `gpioinfo`). |
| `input(pin, opts?)` | `Pin` | Requests a line as an input. Options: `pull` (`"up"`, `"down"`, `"off"`; default: leave as is), `activeLow`, `chip`, `consumer`. |
| `watch(pin, edge = "both", opts?)` | `Watch` | `input(pin, opts)` followed by `pin.watch(edge, opts)`. |
| `pwm(pin, opts?)` | `Pwm` | A hardware PWM channel. Options: `freq` (Hz) or `period`, `duty` (0–1) or `pulse` (a duration), `polarity` (`"normal"`, `"inversed"`), `enabled`, `chip`, `channel`. Pass `nil` as the pin together with `chip` and `channel`. |
| `softPwm(pin, opts?)` | `Pwm` | Software PWM on any GPIO, up to 10 kHz. Options: `freq`, `duty`, `activeLow`. |
| `i2c(bus = 1)` | `I2c` | Opens `/dev/i2c-<bus>`. |
| `spi(bus = 0, cs = 0, opts?)` | `Spi` | Opens `/dev/spidev<bus>.<cs>`. Options: `speed` (1 MHz), `mode` (0–3), `bits` (8), `lsbFirst`, `csHigh`. |
| `chips()` | list | `[{ name, label, path, lines }]`. |
| `lines(chip?)` | list | `[{ chip, offset, name, used, consumer, direction, activeLow, bias }]`. |
| `find(name)` | map or `nil` | `{ chip, offset, name }` of a named line. |
| `physical(n)` | int or `nil` | The BCM number of header pin `n`. |
| `info()` | map | `{ backend, mock, model, os, arch, version }`. `model` is, for example, `"Raspberry Pi 5 Model B Rev 1.0"`. |
| `mock(on?)` / `isMock()` | bool | Switches to or from the simulated chip, or tells which backend is active. Objects opened before the switch keep their backend. |
| `mockSet(pin, v)`, `mockGet(pin)`, `mockState(pin)`, `mockReset()`, `mockI2c(bus, addr, regs?)`, `mockI2cRegs(bus, addr)` | | Mock helpers (see above). |
| `closeAll()` | int | Releases everything. This also happens automatically at exit. |
| `bits` | module | Bit helpers (below). |
| `load()`, `libraryPath()`, `setLibrary(path)`, `nativeVersion()`, `handles()`, `platform()` | | The native library. |

### Pin

Fields: `pin` (the line offset, which is the BCM number on the Pi's header
chip), `name` (`"GPIO17"`), `chip` (`"gpiochip0"`).

| Method | Description |
| --- | --- |
| `read()` | 0 or 1. Active-low pins read inverted. |
| `write(v)` | `v` is 0/1, true/false or `"high"`/`"low"`. Outputs only. |
| `high()`, `low()`, `on()`, `off()` | Shorthands for `write`. |
| `toggle()` | Inverts an output and returns the new value. |
| `isHigh()`, `isLow()` | bool (false on errors). |
| `pulse(width = 10ms, level = 1)` | Drives `level` for `width`, then the opposite level. |
| `blink(times, on = 500ms, off = on)` | Blinks in place. |
| `setOutput(opts?)`, `setInput(opts?)` | Changes direction without releasing the line. |
| `watch(edge = "both", opts?)` | Returns a `Watch`. Options: `debounce` (a duration), `queue` (4096). The pin becomes an input. |
| `on(edge, f, opts?)` | `watch(edge, opts).each(f)`. |
| `waitFor(edge = "both", timeout?, opts?)` | Waits for one edge. Returns an `Event`, or `nil` on timeout. |
| `pwm(opts?)` | Software PWM on this pin. |
| `info()` | `{ chip, offset, name, mode, pull, activeLow, drive, watching, backend }`. |
| `close()` | Releases the line. The kernel keeps an output at its last level. |

### Watch and Event

Edge events are timestamped by the kernel and queued natively from the
moment you call `watch()`. Nothing is lost while your program is busy, up
to `queue` events. After that the oldest are dropped; see `dropped()`.

| Method | Description |
| --- | --- |
| `next(timeout?)` | Returns an `Event`, or `nil` on timeout. Returns an error once the watch or pin is closed. Waits cooperatively, so other `fg` tasks keep running. |
| `tryNext()` | An `Event`, or `nil` if nothing is queued. |
| `drain(max = 1000)` | The events queued right now. |
| `each(f)` | Calls `f(event)` in an `fg` task until the watch closes. |
| `channel(size = 256)` | The events as a `chan`. |
| `info()`, `dropped()`, `isClosed()`, `close()` | |

Event fields:

- `edge`: `"rising"` or `"falling"`;
- `value`: the level after the edge, 1 or 0;
- `rising`: bool;
- `time`: seconds as a float, and `ns`: nanoseconds as an int. Both come
  from the monotonic clock, so only differences between them are
  meaningful, and those are accurate to microseconds;
- `seq`: the event number within this watch;
- `pin`, `name`: the line.

`debounce` works like the kernel's: an edge is reported only after the line
has been stable for that long. Glitches shorter than the period are ignored,
and so is all contact bounce. On a real Pi the kernel does it (uAPI v2). If
the kernel lacks support, the watch thread does it instead.

### Pwm (hardware and software)

| Method | Description |
| --- | --- |
| `set({ freq, period, duty, pulse, polarity, enabled })` | Returns the new state. |
| `duty(x)` | `x` from 0.0 to 1.0. |
| `freq(hz)` | Keeps the duty ratio. |
| `pulse(width)` | The high time, for example `pulse(1500us)`. |
| `servo(angle, min = 1ms, max = 2ms)` | Maps 0–180° to a pulse. Use `freq: 50`. |
| `enable()`, `disable()` | |
| `info()` | `{ freq, period, duty, pulse, polarity, enabled, chip, channel, pin, … }`. Software PWM adds `cycles`. |
| `close()` | Disables the output, and unexports the channel or releases the pin. |

Hardware channels on the Pi 0–4 (`pwmchip0`): GPIO12 or GPIO18 is channel
0, GPIO13 or GPIO19 is channel 1. On the Pi 5 (RP1), GPIO12, 13, 18 and 19
are channels 0–3. `gpio.pwm(18)` finds the right chip and channel for your
board.

### I2c and I2cDevice

`let bus = gpio.i2c(1)?`, then `const dev = bus.device(0x48)`.

| Method | Description |
| --- | --- |
| `bus.scan()` | The addresses that answer (0x08–0x77), like `i2cdetect -y`. |
| `bus.read(addr, n)`, `bus.write(addr, data)`, `bus.writeRead(addr, data, n)` | Raw transfers. |
| `dev.read(n)`, `dev.write(data)` | Raw transfers for this device. `data` can be a buffer, a list of bytes, a str or an int. |
| `dev.writeRead(data, n)` | Write, then read with a repeated start. |
| `dev.readReg(reg)` | One byte, as an int. |
| `dev.readRegs(reg, n)` | A buffer. |
| `dev.writeReg(reg, value)` | `value` is one byte, a list or a buffer. |
| `dev.readU16(reg, le = false)`, `dev.readI16(reg, le = false)`, `dev.writeU16(reg, v, le = false)` | 16-bit registers, big-endian by default. |
| `dev.updateReg(reg, mask, value)` | Read-modify-write of the bits in `mask`. |
| `dev.exists()` | bool. |
| `bus.close()` | |

### Spi

| Method | Description |
| --- | --- |
| `transfer(data, speed?)` | Full duplex: returns as many bytes as were sent. |
| `write(data)` | |
| `read(n, fill = 0)` | Clocks out `n` bytes of `fill`. |
| `configure({ mode, speed, bits, lsbFirst, csHigh })` | |
| `info()` | |
| `close()` | |

### gpio.bits

Fogu has no bitwise operators, so the library provides helpers for
non-negative ints:

| Helper | Description |
| --- | --- |
| `get(v, n)` | Bit `n` of `v`. |
| `set(v, n, on = true)`, `clear(v, n)`, `toggle(v, n)` | Change one bit. |
| `and(a, b)`, `or(a, b)`, `xor(a, b)` | Bitwise operations. |
| `not(v, width = 8)` | Inverts the low `width` bits. |
| `shl(v, n)`, `shr(v, n)` | Shifts. |
| `field(v, lsb, width)`, `withField(v, lsb, width, x)` | Read or replace a bit field. |
| `update(v, mask, x)` | Takes the bits in `mask` from `x`. |
| `hex(v, digits = 2)` | For example `"0x48"`. |
| `bin(v, digits = 8)` | For example `"00001010"`. |

## Examples

Run any example in mock mode with `FOGU_GPIO_MOCK=1 fogu examples/<file>`.
Each one says how to wire it. On a Pi, run it without the variable.

| Example | What it shows | Needs on a real Pi |
| --- | --- | --- |
| `01-blink.fg` | Blink an LED | LED + resistor on GPIO17 |
| `02-button.fg` | Debounced button edges toggle an LED, with times between presses | button on GPIO27, LED on GPIO17 |
| `03-pwm-led.fg` | Fade an LED. Falls back to software PWM if hardware PWM is off | LED on GPIO18 (`dtoverlay=pwm-2chan` for hardware) |
| `04-i2c-scan.fg` | An `i2cdetect`-style bus scan, with names for well-known devices | I2C enabled, any I2C device |
| `05-traffic-light.fg` | A state machine with a pedestrian button (an event handler) | 3 LEDs (17/27/22), button on 23 |
| `06-servo.fg` | Sweep a servo with hardware PWM at 50 Hz | servo on GPIO18, `pwm-2chan` |
| `07-bme280.fg` | Read a BME280/BMP280 temperature (calibration and compensation) | BME280 on I2C at 0x76 |
| `08-spi-mcp3008.fg` | Read an MCP3008 ADC | MCP3008 on SPI0 CE0 |
| `09-ultrasonic.fg` | HC-SR04 distance from the kernel timestamps of the echo edges | HC-SR04, voltage divider on ECHO |
| `10-list-lines.fg` | `gpioinfo`: chips, lines and their users | (nothing) |

More snippets:

```fogu
// a PIR motion sensor: log each detection with its time
let pir = gpio.input(4, { pull: "down" })?
pir.on("rising", fn(e) { print("motion at", e.time) })?

// a relay board that switches on a LOW input
let relay = gpio.output(26, { activeLow: true, initial: 0 })?
relay.write(1)?        // relay on (the line goes low)

// wait up to 10 s for a button press, without blocking other tasks
let btn = gpio.input(27, { pull: "up" })?
const ev = btn.waitFor("falling", 10s, { debounce: 20ms })?
if ev == nil {
    print("nobody pressed it")
}

// a buzzer at 2 kHz, 50 % duty, for half a second
let bz = gpio.softPwm(13, { freq: 2000, duty: 0.5 })?
time.delay(500ms)
bz.close()

// an SSD1306 OLED: send a command
let bus = gpio.i2c(1)?
let oled = bus.device(0x3c)
oled.write([0x00, 0xaf])?      // control byte 0x00 (command), 0xAF = display on

// a 74HC595 shift register, bit-banged (data 5, clock 6, latch 16)
let data = gpio.output(5)?
let clk = gpio.output(6)?
let latch = gpio.output(16)?
fn shiftOut(byte) {
    for i in 0..8 {
        data.write(gpio.bits.get(byte, 7 - i))
        clk.high()
        clk.low()
    }
    latch.pulse(1ms)
}
shiftOut(0b10100101)

// events as a channel, consumed by a worker task
let w = gpio.watch(24, "both", { pull: "up", debounce: 10ms })?
const ch = w.channel()
fg fn() {
    for ev in ch {
        print(ev.edge, ev.time)
    }
}()
```

## How it works

```text
Fogu program ── fogu:ffi ── libfogu_gpio.so ──┬─ /dev/gpiochipN   (gpiocdev: line requests, edge events)
  _objects.fg     fgpio_call(json) → json      ├─ /sys/class/pwm   (hardware PWM)
  _native.fg      fgpio_release(handle)        ├─ /dev/i2c-N       (I2C_RDWR, SMBus quick)
                  fgpio_count()                └─ /dev/spidevB.C   (SPI_IOC_MESSAGE)
```

- Each request is one small JSON call. Pins, watches, PWM outputs and buses
  are native handles, released by `close()`. Anything still open when the
  process exits is released by an `atexit` hook: line requests go back to
  the kernel and PWM outputs are disabled.
- `fogu:ffi` calls are synchronous and can't call back into Fogu. So a
  watched line gets a **native thread** that blocks on the kernel's event
  queue and pushes timestamped events into a queue. The Fogu side drains it
  in batches. While the queue is empty it sleeps with `time.delay` (1 ms,
  backing off to 5 ms), so the cooperative scheduler is never blocked and
  other `fg` tasks keep running.
- Software PWM is a native thread toggling the line on its own timeline.
- Library lookup, in order: `FOGU_GPIO_LIB` (a file or folder);
  `native/target/release/` (a local build); `native/lib/<os>-<arch>/` (the
  prebuilt `linux-x64`, `linux-arm64`, `linux-armv7` and `windows-x64`
  binaries of the package); `native/lib/`. Each is looked for in the project,
  `libs/gpio`, `fogu_modules/gpio`, `$FOGU_LIBS`, `$FOGU_HOME/libs` and
  `$FOGU_HOME/fogu_modules/gpio@*`. Files that exist but don't load, such as
  a binary for another architecture, are skipped.

## Troubleshooting

| Message or symptom | Fix |
| --- | --- |
| `permission denied on /dev/gpiochip0` | `sudo usermod -aG gpio $USER`, then log out and back in. |
| `no GPIO chip found (/dev/gpiochip*)` | Not a Pi or Linux board with GPIO. Use the mock backend: `FOGU_GPIO_MOCK=1`. |
| `GPIO17 … is busy: already used by "…"` | Another program (or another `Pin` in yours) holds it, or a driver or overlay does (`w1-gpio`, I2C, SPI, UART, `gpio-fan`…). See `gpio.lines()` or `gpioinfo`. Close the other user, or pick another pin. |
| `/dev/i2c-1 not found` | Enable I2C: `sudo raspi-config nonint do_i2c 0`, then reboot. |
| `i2c-1: no device answered at 0x48` | Check the wiring (SDA to SDA, SCL to SCL, power, GND), the address (`bus.scan()`), and the pull-ups (the Pi has them on GPIO2/3). |
| `/dev/spidev0.0 not found` | Enable SPI: `sudo raspi-config nonint do_spi 0`, then reboot. |
| `no PWM controller /sys/class/pwm/pwmchip0` | Add `dtoverlay=pwm-2chan` to `/boot/firmware/config.txt` and reboot. On a Pi 5, check the pin with `pinctrl get 18` (it should show a PWM function). |
| `GPIO17 has no hardware PWM` | Use `gpio.softPwm(17)`, or move to GPIO12/13/18/19. |
| `the native library libfogu_gpio.so was not found` / `cannot load the native library for linux-armv7` | The package has no binary for your platform. Build it (see below), or point `FOGU_GPIO_LIB` at it. |
| `version 'GLIBC_2.34' not found` | Your OS is older than the prebuilt binary (Pi OS Bullseye or older). Upgrade to Bookworm, or build the library on the Pi. |
| Edges are missed or doubled | Add `debounce: 10ms`–`50ms`. Check `w.dropped()`. Use a pull resistor so the input doesn't float. |
| Servo jitters | Use hardware PWM (`gpio.pwm`) rather than `softPwm`. |

## Limitations

- **Linux only** for real hardware. On Windows and macOS only the mock works.
- **32-bit Pi OS (armv7)**: the package ships no prebuilt `linux-armv7`
  binary yet, because the release machine lacks the ARM 32-bit C
  cross-linker. Build the library on the Pi (see below). The code itself
  is portable.
- The prebuilt `linux-arm64` library needs glibc 2.34 or newer, that is,
  Raspberry Pi OS **Bookworm** or later.
- With a 32-bit userland on a 64-bit kernel (the default for 32-bit Pi OS on
  a Pi 4/5), make sure Fogu itself is the `armv7` build.
- Software PWM stops at 10 kHz and jitters by tens of µs under load. It is
  fine for LEDs, buzzers and fans, but not for servos or motor ESCs.
- Hardware PWM requires the right `dtoverlay` and pin function, which the
  library can't set at run time. Polarity changes are not supported by
  every controller.
- SPI transfers are limited by the spidev buffer: 4096 bytes by default.
  Raise it with `spidev.bufsiz=65536` in `cmdline.txt`.
- No UART (use `fogu:serial` or the `hardware` lib), no 1-Wire (use the
  kernel's `w1-gpio` driver and read `/sys/bus/w1`), no I2C/SPI slave mode.
- Mock debounce events are produced when the watch is polled (on the next
  `next()` or `drain()`), so their timestamps are exact but delivery can be
  a few ms later.
- `close()` leaves an output at its last level, as the kernel does. To be
  safe, drive it to a known level before closing.

## Building the native library

You need Rust (<https://rustup.rs>). On the Pi itself:

```sh
cd libs/gpio/native        # or fogu_modules/gpio@*/native in a project
cargo build --release      # → target/release/libfogu_gpio.so (found automatically)
cargo test --release       # unit tests (mock backend)
```

Cross-compiling from an x86_64 Linux PC uses only a C linker, because every
dependency is pure Rust (`native/.cargo/config.toml` names the linkers):

```sh
sudo apt install gcc-aarch64-linux-gnu gcc-arm-linux-gnueabihf
rustup target add aarch64-unknown-linux-gnu armv7-unknown-linux-gnueabihf
cargo build --release --target aarch64-unknown-linux-gnu      # Pi OS 64-bit
cargo build --release --target armv7-unknown-linux-gnueabihf  # Pi OS 32-bit
cargo build --release --target x86_64-pc-windows-gnu          # mock-only DLL
```

`server/publish-libs.sh gpio` packs these as `native/lib/linux-arm64/`,
`native/lib/linux-armv7/`, `native/lib/` (Linux x64) and `native/lib/`
(Windows).

## License

MIT, Edmilson Soares.
