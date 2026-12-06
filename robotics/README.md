# robotics

Robotics and embedded toolkit for [Fogu](../../lang), written in pure Fogu:
bus abstractions with simulation and real backends, sensor and display drivers,
filters and sensor fusion, PID control, motion (servos, steppers, kinematics,
odometry) and wire-protocol codecs.

It is the Fogu counterpart of the usual Arduino library collection, for programs
that run on the **host** — a PC, or a Linux board such as a Raspberry Pi — and
reach the hardware through a bus backend. (To write the firmware of the
microcontroller itself in Fogu, see the [`mcu`](../mcu) library; for the
Raspberry Pi's own GPIO, I2C and SPI, the [`gpio`](../gpio) library; for serial
ports, Modbus and USB, [`hardware`](../hardware).)
Everything else (conversion formulas, filters, protocol parsers, kinematics)
is plain computation and works anywhere.

```fogu
import { MockI2C, RegisterDevice } from "robotics/core/mock"
import { MPU6050 } from "robotics/sensors/mpu6050"
import { Madgwick } from "robotics/filters/ahrs"

let bus = new MockI2C()                    // or board.i2c() / a LinuxI2C
bus.attach(0x68, new RegisterDevice()).set(0x75, 0x68)

let imu = new MPU6050(bus)
imu.begin()?
const s = imu.read()?                        // { accel: {x,y,z}, gyro: {x,y,z}, temp }
let ahrs = new Madgwick(0.1)
ahrs.updateImu(0.0, 0.0, 0.0, s.accel.x, s.accel.y, s.accel.z, 0.01)
print(ahrs.eulerDeg())
```

## Install

```bash
fogu add robotics
```

```fogu
import { Pid } from "robotics/control/pid"        // one module (recommended)
import robotics from "robotics"                        // everything: robotics.math.crc.crc32(...)
```

Import the files you use: struct types must be imported by name, because
`new namespace.Type()` is not valid Fogu (`const T = robotics.control.pid.Pid`
followed by `new T(...)` also works).

## Design

Drivers never touch hardware directly. They receive a **bus** or **pins** that
follow three small contracts (`core/bus.fg`); any struct or map with these
methods will do:

| Contract | Methods |
| --- | --- |
| I2C bus | `write(addr, data)`, `read(addr, n)`, `writeRead(addr, data, n)` |
| SPI bus | `transfer(data)` |
| Pin | `mode("in" \| "out" \| "pullup")`, `write(level)`, `read()` |

Conventions used everywhere:

- **Errors are values.** Anything that touches a bus returns `value, nil` or
  `nil, error`; call it with `?` or `const [v, err] = …`. A missing chip is an
  error value, never a crash.
- **Time is explicit.** State machines (debounce, buttons, scheduler, stepper,
  PID) take the current time as an argument, so they are deterministic and
  testable. Driver delays go through `delayMs` of `core/bus.fg`, which the mock
  bus turns into a virtual clock.
- **Units** are SI or the datasheet's (°C, Pa, %RH, g, °/s, lux, V, A, m).

### Backends

| Backend | Module | Provides | Status |
| --- | --- | --- | --- |
| Simulation | `core/mock.fg` | `MockI2C` with `RegisterDevice` / `CommandDevice` chips, `MockSPI`, `MockPin`, `MockGPIO` | Used by the whole test suite |
| Arduino over serial | `core/firmata.fg` | Firmata 2.5 client: pins, analog in, PWM, servo, I2C (StandardFirmata sketch on the board) | Tested against the simulated board `core/firmata_sim.fg`, in memory and through a real pseudo-terminal pair (`serial.pair()` of the `hardware` library: `examples/firmata_over_serial.fg`). **Not yet run against a physical Arduino.** |
| Linux GPIO / PWM | `core/sysfs.fg` | `/sys/class/gpio`, `/sys/class/pwm` through `fogu:fs` | Tested on a fake sysfs tree. **Not yet run on a board.** |
| Linux I2C | `core/linux_i2c.fg` | `/dev/i2c-N` through libc with `fogu:ffi` (I2C_SLAVE, I2C_RDWR) | Struct layouts and the libc call paths are tested; **never run with an I2C adapter — treat as experimental.** |

There is no SPI backend for real hardware yet (Fogu has no `spidev` access and
StandardFirmata has no SPI): SPI drivers (`max7219`, `max31855`, `mcp3008`) and
`neopixel.toSpiBytes()` are verified on `MockSPI` only and need a `transfer()`
implementation from the user.

Not everything can be driven from a host. Protocols with microsecond timing
(DHT11/22, HC-SR04, WS2812, raw 1-Wire) cannot be bit-banged through sysfs or
Firmata; for those the package offers the decoding and maths
(`dht.decodePulses`, `hcsr04.distanceCm`, `neopixel` buffers) and, for the
DS18B20, a reader of the kernel's own 1-Wire driver (`/sys/bus/w1`).

## Modules

88 modules. Each file starts with a comment describing it and a usage example.

### core — buses and backends

| Module | What it is |
| --- | --- |
| `core/bus` | The contracts, `I2CDevice` (register helpers: `readU8`, `readI16BE`, `updateReg`…), `SPIDevice`, `delayMs` / `millis` with a virtual clock |
| `core/bits` | Bitwise operations (`band bor bxor shl shr bit setField toSigned bcdToDec hex`…) — Fogu has no bitwise operators |
| `core/mock` | Simulated I2C / SPI buses, register-mapped and command-driven chips, pins |
| `core/firmata` | Firmata client (`Firmata`, `board.pin(n)`, `board.i2c()`, analog, PWM, servo) |
| `core/firmata_sim` | Simulated Firmata board, optionally with a `MockI2C` behind it |
| `core/sysfs` | `SysfsGpio`, `SysfsPin`, `SysfsPwm` |
| `core/linux_i2c` | `LinuxI2C` on `/dev/i2c-N` (experimental) |

### math

| Module | What it is |
| --- | --- |
| `math/trig` | `sin cos tan asin acos atan atan2 exp ln log10 log2 pow hypot sinh cosh tanh` (about 1e-14 accurate; `fogu:math` has none of them) |
| `math/util` | Arduino helpers: `mapRange constrain min max lerp sign round`, angle wrapping, dead band, mean / stddev |
| `math/crc` | Generic CRC engine and CRC-8 (SMBus, Maxim, Sensirion), CRC-16 (CCITT, XMODEM, Kermit, Modbus, MCRF4XX, X.25), CRC-32, XOR/sum/LRC, Fletcher, Adler-32 |
| `math/matrix` | Matrices as lists: product, transpose, determinant, inverse, solve, least squares, vector helpers |
| `math/fft` | Radix-2 FFT / inverse, windows, magnitudes, major peak (arduinoFFT), Goertzel |
| `math/quaternion` | Quaternion product, Euler conversion, vector rotation, rotation matrix, slerp |

### filters and control

| Module | What it is |
| --- | --- |
| `filters/average` | `MovingAverage` (ring buffer), `RunningStats` (Welford) |
| `filters/ema` | `Ema`, RC `LowPass` / `HighPass`, `SlewLimiter`, `Hysteresis`, `Derivative` |
| `filters/median` | `MedianFilter`, `median`, `trimmedMean` |
| `filters/biquad` | Second-order low-pass, high-pass, band-pass, notch (RBJ cookbook) |
| `filters/kalman` | `Kalman1D`, `SimpleKalman` (SimpleKalmanFilter), `KalmanAngle` (TKJ angle + gyro bias) |
| `filters/complementary` | Complementary filter, roll / pitch from the accelerometer |
| `filters/ahrs` | `Madgwick` and `Mahony`, 6-axis and 9-axis |
| `control/pid` | `Pid` with the behaviour of the Arduino PID library |
| `control/autotune` | Relay auto-tuning (Ku, Tu, Ziegler–Nichols and related rules) |
| `control/onoff` | Thermostat-style control with hysteresis and minimum on/off times |

### protocols

| Module | What it is |
| --- | --- |
| `protocols/nmea` | NMEA 0183: GGA RMC GSA GSV VTG GLL, streaming `Gps`, builder, distance / course (TinyGPS++) |
| `protocols/ubx` | u-blox UBX frames, NAV-PVT, CFG-RATE / CFG-MSG |
| `protocols/mavlink` | MAVLink 1 and 2 frames with CRC_EXTRA, streaming parser, 14 `common` messages, `register()` for more. No signing, no extension fields |
| `protocols/cobs` | COBS encode / decode and stream splitter |
| `protocols/slip` | SLIP (RFC 1055) |
| `protocols/serialtransfer` | Packets compatible with the Arduino SerialTransfer library |

### motion

| Module | What it is |
| --- | --- |
| `motion/servo` | Angle ↔ pulse ↔ duty ↔ PCA9685 ticks, easing curves (ServoEasing), timed moves |
| `motion/stepper` | Port of AccelStepper, 2-wire / 4-wire outputs, trapezoid and minimum-jerk profiles |
| `motion/kinematics` | Differential, mecanum, 3-wheel omni, swerve, Ackermann |
| `motion/odometry` | `Pose`, differential and mecanum odometry, pure pursuit |
| `motion/ik` | 2-link arm and 3-DOF leg inverse / forward kinematics |

### sensors, converters and I/O chips

| Module | Chip(s) |
| --- | --- |
| `sensors/bme280` | BME280, BMP280 — temperature, pressure, humidity |
| `sensors/bmp180` | BMP180, BMP085 |
| `sensors/sht31` | SHT30 / SHT31 / SHT35 |
| `sensors/aht20` | AHT20 / AHT21 / AHT25 |
| `sensors/htu21d` | HTU21D, Si7021, SHT21 |
| `sensors/mcp9808` · `sensors/lm75` | Precision temperature sensors |
| `sensors/mlx90614` | Infrared thermometer |
| `sensors/max31855` | Thermocouple amplifier (SPI) |
| `sensors/ds18b20` | Scratchpad decoding, and the Linux 1-Wire sysfs reader `W1Bus` |
| `sensors/dht` | DHT11 / DHT22 frame and pulse decoding (no pin access) |
| `sensors/bh1750` · `sensors/tsl2561` | Ambient light |
| `sensors/tcs34725` · `sensors/apds9960` | Colour (and proximity; no gesture engine) |
| `sensors/sgp30` · `sensors/ccs811` | TVOC / eCO2 |
| `sensors/scd30` · `sensors/scd4x` | CO2 |
| `sensors/mpu6050` | MPU-6050 (also MPU-6500 / 9250 basic registers) |
| `sensors/adxl345` · `sensors/lis3dh` | Accelerometers |
| `sensors/hmc5883l` · `sensors/qmc5883l` · `sensors/compass` | Magnetometers, heading, tilt compensation, hard-iron calibration |
| `sensors/bno055` | 9-axis orientation sensor |
| `sensors/vl53l0x` | Time-of-flight distance (port of the Pololu / ST init sequence) |
| `sensors/hcsr04` | Ultrasonic echo time → distance (no pin access) |
| `sensors/ina219` · `sensors/ina226` | Current / power monitors |
| `sensors/ads1115` · `sensors/mcp3008` | ADCs (I2C, SPI) |
| `sensors/pcf8574` · `sensors/mcp23017` | I/O expanders whose `pin(n)` follows the Pin contract |
| `sensors/pca9685` | 16-channel PWM / servo driver |

### displays

| Module | What it is |
| --- | --- |
| `displays/framebuffer` · `displays/font5x7` | GFX-style monochrome framebuffer: lines, rectangles, circles, triangles, bitmaps, text, `toAscii()` |
| `displays/ssd1306` | SSD1306 OLED over I2C, SH1106 variant |
| `displays/hd44780` | Character LCD behind a PCF8574 backpack (LiquidCrystal_I2C) |
| `displays/max7219` | LED matrices and 7-segment digits (SPI) |
| `displays/neopixel` | WS2812 / SK6812 colour maths, gamma, HSV, effects, byte and SPI bit streams |

### input, storage, util

| Module | What it is |
| --- | --- |
| `input/debounce` | Bounce2 semantics |
| `input/button` | Click, double / multi click, long press (OneButton) |
| `input/encoder` | Quadrature decoder and detented rotary encoder |
| `input/keypad` | Matrix keypad scanning over pins |
| `input/joystick` | Calibration, dead zone, expo, arcade mixing |
| `storage/ds3231` · `storage/ds1307` · `storage/datetime` | Real-time clocks, alarms, NVRAM, UNIX time conversion |
| `storage/eeprom` | 24LCxx / AT24Cxx with page-aware writes and typed helpers |
| `util/scheduler` | Periodic and one-shot tasks (TaskScheduler / Ticker / SimpleTimer) |
| `util/timing` | `Interval`, `Stopwatch`, `RateLimiter`, `Watchdog` |

## Arduino libraries and where they went

The package was built from a list of popular Arduino libraries. Device
libraries map to the module of their chip (table above); the rest:

| Arduino library | In `robotics` |
| --- | --- |
| Wire, SPI, digitalWrite / pinMode | `core/bus` contracts and the backends |
| Firmata | `core/firmata` (the host side) |
| Adafruit BME280 / BMP280 / Unified Sensor, SparkFun BME280 | `sensors/bme280` |
| DHT sensor library | `sensors/dht` (decoding only) |
| OneWire + DallasTemperature | `sensors/ds18b20` (`W1Bus` uses the kernel driver) |
| Adafruit MPU6050, MPU6050_light, I2Cdev | `sensors/mpu6050` |
| Adafruit PWM Servo Driver, Servo, ServoEasing | `sensors/pca9685`, `motion/servo` |
| AccelStepper, Stepper | `motion/stepper` |
| PID, PID AutoTune, QuickPID | `control/pid`, `control/autotune` |
| SimpleKalmanFilter, KalmanFilter (TKJ) | `filters/kalman` |
| MadgwickAHRS, MahonyAHRS, Adafruit AHRS | `filters/ahrs` |
| RunningAverage, RunningMedian, movingAvg, Smoothed, Filters | `filters/average`, `filters/median`, `filters/ema`, `filters/biquad` |
| arduinoFFT | `math/fft` |
| BasicLinearAlgebra, MatrixMath | `math/matrix` |
| CRC, FastCRC, CRC32 | `math/crc` |
| TinyGPS, TinyGPS++, NeoGPS, SparkFun u-blox | `protocols/nmea`, `protocols/ubx` |
| MAVLink | `protocols/mavlink` |
| SerialTransfer, PacketSerial | `protocols/serialtransfer`, `protocols/cobs`, `protocols/slip` |
| Adafruit GFX, Adafruit SSD1306, U8g2 (basic drawing) | `displays/framebuffer`, `displays/ssd1306` |
| LiquidCrystal, LiquidCrystal I2C | `displays/hd44780` |
| LedControl, MD_MAX72XX | `displays/max7219` |
| Adafruit NeoPixel, FastLED (colour maths) | `displays/neopixel` |
| Bounce2, OneButton, Encoder, RotaryEncoder, Keypad | `input/*` |
| RTClib, DS3231, DS1307RTC, TimeLib | `storage/ds3231`, `storage/ds1307`, `storage/datetime` |
| EEPROM, extEEPROM | `storage/eeprom` |
| TaskScheduler, Ticker, SimpleTimer, elapsedMillis | `util/scheduler`, `util/timing` |

### Covered by the standard library

These are not reimplemented; use the `fogu:*` module or the library named.

| Arduino library / topic | Fogu |
| --- | --- |
| PubSubClient, MQTT | `fogu:mqtt` |
| HTTPClient, WebServer, ESPAsyncWebServer | `fogu:http`, `fogu:web` |
| WebSockets, Socket.IO | `fogu:websocket`, `fogu:socketio` |
| ArduinoJson | `fogu:json` |
| ArduinoJWT | `fogu:jwt` |
| Crypto, AES, SHA, base64 | `fogu:crypto`, `bytes(x, "base64")` / `buffer.base64()` |
| NTPClient, Time | `fogu:time` (the host clock is already synchronised) |
| ModbusMaster, ArduinoModbus | the `hardware` library (`hardware/modbus`) |
| SoftwareSerial, HardwareSerial | the `hardware` library (`hardware/serial`) |
| USB host | the `hardware` library (`hardware/usb`) |
| Ethernet, WiFi, TCP / UDP clients | `fogu:net` |
| SD, SPIFFS, LittleFS, Preferences | `fogu:fs`, `fogu:kv` |
| Regexp, string helpers | `fogu:regex`, str methods |
| Logging | `fogu:log` |
| Cron-style alarms (TimeAlarms) | `fogu:cron` |
| NATS, Kafka, AMQP clients | `fogu:nats`, `fogu:kafka`, `fogu:rabbitmq` |

### Out of scope

| Item | Reason |
| --- | --- |
| Betaflight, ArduPilot, PX4, iNav, Marlin, GRBL, Tasmota, ESPHome, WLED | Complete firmwares for microcontrollers, not libraries; talk to them with `protocols/mavlink`, `fogu:mqtt` or `fogu:http` |
| FreeRTOS, ChibiOS, Mbed OS tasks | The host OS and Fogu's `fg` tasks take their place |
| ESP32 / AVR / STM32 core libraries (timers, interrupts, sleep modes, watchdog fuses, DMA) | Tied to the microcontroller's hardware |
| FastLED / NeoPixel signal output, IRremote, raw OneWire, DHT bit-banging, HC-SR04 trigger/echo, software PWM | Need microsecond timing a host cannot give through sysfs or Firmata; only their maths is provided |
| TFT / e-paper drivers (ILI9341, ST7789, GxEPD), LVGL, TFT_eSPI | High-rate SPI displays and a GUI toolkit; no SPI backend yet |
| Audio (I2S, Mozzi, Talkie), camera (ESP32-CAM), TensorFlow Lite Micro | Host programs use the OS, `fogu:image` and the `datascience` library instead |
| LoRa / RF24 / CC1101 radio drivers, CAN (MCP2515), Bluetooth / BLE stacks | Need SPI or controller-level access; candidates once an SPI backend exists |
| Names that are subjects, not libraries (Science, Biology, Aquarium, Robotics, Home automation…) | Nothing concrete to implement |
| Sensors not listed above | Not written yet; `I2CDevice` and `RegisterDevice` make a new driver and its test short |

## Examples

```bash
cd libs/robotics
fogu examples/weather_station.fg      # BME280 + SSD1306 on the mock bus, ASCII screenshot
fogu examples/imu_fusion.fg           # MPU-6050 -> Madgwick / complementary filter
fogu examples/pid_heater.fg           # relay auto-tune, then PID on a simulated heater
fogu examples/robot_drive.fg          # differential drive kinematics + encoder odometry
fogu examples/gps_track.fg            # NMEA stream in chunks, distance travelled
fogu examples/mavlink_telemetry.fg    # heartbeat, arm command, attitude, position
fogu examples/arduino_firmata.fg [port]   # blink, analog read, I2C scan (simulated without a port)
fogu examples/raspberry_gpio.fg [gpio]    # sysfs blink + PWM fade (needs a Linux board)
```

`examples/firmata_over_serial.fg` (the Firmata client through a real
pseudo-terminal pair) needs the native part of the `hardware` library. With
`hardware` installed (`fogu add hardware`) it is found by itself. **Known
limitation:** run from this source tree, next to an unbuilt or uninstalled
`hardware`, it stops with "the native library libfogu_hardware.so was not
found"; build `libs/hardware/native` and point at it:

```bash
FOGU_HARDWARE_LIB=../hardware/native/target/release/libfogu_hardware.so fogu examples/firmata_over_serial.fg
```

## Tests

```bash
cd libs/robotics
fogu test                 # every tests/*.test.fg
fogu --no-jit test        # same results on the interpreter alone
```

The tests simulate each chip at register level (calibration data and raw
readings from the datasheets) and compare the drivers' output with values
computed independently. Protocol codecs are checked against published test
vectors and frames built by separate Python implementations. No test needs
hardware; none of the drivers has been run on a physical device yet, so
expect to find the kind of problem only real silicon shows (timing, clock
stretching, undocumented start-up states).

## Memory

Since 0.2.0 the library stores its bulk numeric data in the sized lists of
Fogu 0.8.3 (`list<float>`, `list<int>`, `list<u8>`), which keep 8, 8 and 1
bytes per element instead of the 24 of an ordinary list. **Fogu 0.8.3 or later
is required.** Names, signatures and result shapes are unchanged, and programs
that pass valid data print exactly what they printed before; all floating-point
data stays 64-bit, so results are bit-identical.

Fields whose storage changed (they still read, index, iterate, compare and
print as lists):

| Field | Holds | Before -> after |
|---|---|---|
| `MovingAverage.buf` | the window, `size` samples | 24 -> 8 bytes per sample (`list<float>`) |
| `Stopwatch.laps` | one int per lap, unbounded | 24 -> 8 bytes per lap (`list<int>`) |
| `Strip.pixels` (neopixel) | one packed colour per LED | 24 -> 8 bytes per pixel (`list<int>`) |
| `CobsStream.pending`, `SlipStream.pending` | the bytes of the packet being received | 24 -> 1 byte per byte (`list<u8>`) |
| `RegisterDevice.regs` (mock) | the register file / EEPROM image, `size` entries | 24 -> 8 bytes per register (`list<int>`) |
| `Crc.table` | 256 entries per algorithm, up to 10 algorithms cached | 6 KB -> 2 KB per table (`list<int>`) |

Results that are now packed lists: `fft.window` and `Fft.magnitudes`
(`list<float>`), the rows of `matrix.mul` and `matrix.inverse` and the vector
of `matrix.mulVec` / `solve` / `leastSquares` (`list<float>`),
`cobs.encodeList` and `font5x7.glyph` / `glyphOf` / `columns` (`list<u8>`).
Internal tables (`core/bits`, the neopixel gamma table, the 5x7 font, the
VL53L0X tuning table) and the working buffers of the COBS and SLIP codecs are
packed as well.

What this changes for a caller: a packed list only accepts its own kind of
value. Storing a string or `nil` in one of the lists above, a float in an int
list, or a value outside 0..255 in a byte list is now a type error instead of
being kept; an int stored in a `list<float>` reads back as a float (`2`
becomes `2.0`). `concat`, `map` and `filter` on them return ordinary lists.

Kept as ordinary lists on purpose: `matrix.zeros` / `identity` / `diag` /
`add` / `sub` / `scale` / `transpose` / `copy` (a matrix of ints, or one a
caller fills with ints, must keep printing ints), `MedianFilter.buf` (it holds
the samples as given, and is a handful of values), the working arrays of
`fft.transform` (packing them made the transform about 2% slower), and the
small per-frame lists of the MAVLink, UBX, SerialTransfer and Firmata codecs.
To get the saving for large matrices or FFT inputs, declare your own data
packed: `const samples: list<float> = []`.

Measured on Linux x86-64 with Fogu 0.8.3 (peak resident memory and CPU time,
0.1.0 -> 0.2.0, runs interleaved, best of several; an empty program takes
about 7.5 MB):

| Case | Peak memory | CPU time |
|---|---|---|
| `MovingAverage(500000)`, 1.2 M updates (+ a `MedianFilter`) | 37.1 -> 26.9 MB | 2.63 -> 2.40 s |
| `RegisterDevice(1000000)` + a `Stopwatch` with 1 M laps | 72.6 -> 45.2 MB | 1.89 -> 1.68 s |
| COBS and SLIP: encode, decode and stream 300 kB | 78.7 -> 60.7 MB | 0.98 -> 0.97 s |
| `Strip(150000)`: rainbow, rotate, fade, SPI bytes | 48.8 -> 44.5 MB | 1.60 -> 1.60 s |
| `Fft(32768)`: windows and magnitudes | 27.5 -> 26.0 MB | 1.43 -> 1.39 s |

No benchmarked operation became slower; `Strip.fill`, `colorWipe`,
`theaterChase` and `slip.encode` became faster.

## Notes for contributors

A few properties of Fogu that shape the code:

- No bitwise operators: use `core/bits`.
- `fogu:math` has no trigonometry: use `math/trig`.
- `expr?.method()` is optional chaining; write `(expr?).method()` to propagate
  an error and then call a method.
- A function that propagates an error with `?` returns the pair `[nil, err]`,
  so test failures with `const [_, err] = f()`.
- Map keys are strings; `export`, `select` and `from` are reserved words and
  cannot be method or field names.
- A new driver: take the bus in `new(bus, addr = …)`, build an `I2CDevice`,
  return `value, nil` / `nil, error`, and write `tests/<name>.test.fg` with a
  `RegisterDevice` or `CommandDevice` playing the chip.

MIT licence, like Fogu.
