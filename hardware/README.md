# hardware

Talk to physical devices from Fogu: **serial ports** (RS-232/RS-485,
USB-serial adapters, Arduino, GPS, modems), **Modbus** (TCP and RTU, client
and server), **raw USB** (control, bulk and interrupt transfers) and
**HDMI-CEC** (switch a TV on, change its input, turn the volume up). Use it
for data loggers, PLC and meter polling, test benches, device simulators,
kiosk and home-automation scripts. Device I/O runs in a native Rust core
(no libudev, libusb or libCEC needed to build it) and waits cooperatively, so
other `fg` tasks keep running while a read is pending.

## Quick start

```sh
fogu add hardware
```

```fogu
// 01 — List the serial ports of this machine (USB-serial adapters, Arduinos,
// built-in COM ports). Runs anywhere; an empty list just means none is plugged in.
import serial from "hardware/serial"

const ports = serial.list()?
if len(ports) == 0 {
    print("no serial ports found")
}
for p in ports {
    print(p.name, p.type, p.product ?? "")
}
```

Declare a port, a Modbus client or server or a USB device with `let`: its methods change it
(`close()`), and since Fogu 0.8.9 a `const` freezes the value it holds.

Output on a machine with nothing plugged in (here WSL2, which sees no serial
devices):

```text
no serial ports found
```

With a USB-serial adapter you get one line per port, e.g.
`/dev/ttyUSB0 usb FT232R USB UART`. No hardware at hand? Examples 2, 4, 6,
7 and 10 below run without any.

## Examples

Every example is a runnable file in [`examples/`](examples). Run them from
that folder with `fogu <file>`. Outputs below are real runs; those marked
**needs a device** are checked with `fogu check` but need the hardware.

### 1. List serial ports

See the Quick start above ([`examples/01-list-ports.fg`](examples/01-list-ports.fg)).

### 2. Serial I/O without hardware (virtual port pair)

`serial.pair()` gives two connected virtual ports, the easiest way to learn
the read/write API and to test serial code (Linux and macOS).
[`examples/02-virtual-loopback.fg`](examples/02-virtual-loopback.fg)

```fogu
// 02 — Talk to a serial port without any hardware: serial.pair() gives two
// connected virtual ports (Unix pseudo-terminals). Whatever one writes, the
// other reads — handy for learning the API and for tests. Not on Windows.
import serial from "hardware/serial"

const [a, b] = serial.pair()?
print("virtual port:", b.name)

a.write("hello\r\n")?                 // a str, a buffer or a list of byte ints
print(b.readLine(1s)?)                // one line, without the line ending

const frame: list<u8> = [0x01, 0x02, 0xFF]   // a typed list: one byte per element, 0..255 only
a.write(frame)?
print(b.read(16, 200ms)?)             // raw bytes: whatever arrived in 200 ms

a.write("temp=21.5;")?
print(b.readUntil(";", 1s)?.text())   // up to and including the delimiter

const [_line, err] = b.readLine(100ms) // nothing more was sent
print("timeout is an error value:", err)

a.close()
b.close()
```

```text
virtual port: /dev/pts/9
hello
<buffer 3 bytes: 01 02 ff>
temp=21.5;
timeout is an error value: error: serial: timed out waiting for a line
```

### 3. Read lines from a device

**Needs a device.** Print every line a GPS receiver, Arduino or scanner
sends, and decode GPS fixes.
[`examples/03-read-lines.fg`](examples/03-read-lines.fg)

```fogu
// 03 — Open a real port and print every line a device sends (a GPS receiver,
// an Arduino printing sensor values, a barcode scanner…).
// NEEDS A DEVICE. Usage:  fogu 03-read-lines.fg /dev/ttyUSB0 9600
//                         fogu 03-read-lines.fg COM3 115200        (Windows)
import serial from "hardware/serial"

// The i-th command-line argument, or a default.
fn arg(i, def) {
    if len(Fogu.args) > i {
        return Fogu.args[i]
    }
    return def
}

const path = arg(0, "/dev/ttyUSB0")
const baud = int(arg(1, "9600"))

const [port, err] = serial.open(path, { baud: baud, timeout: 2s })
if err != nil {
    print(`cannot open ${path}: ${err.message}`)
    Fogu.exit(1)
}
print(`reading ${port.name} at ${baud} baud (Ctrl+C to stop)`)

loop {
    const [line, rerr] = port.readLine(5s)
    if rerr != nil {
        print("(no data for 5 s)")
        continue
    }
    if line.starts_with("$GPGGA") || line.starts_with("$GNGGA") {
        const f = line.split(",")
        print("GPS fix:", f[2], f[3], f[4], f[5], "satellites:", f[7])
    } else {
        print(line)
    }
}
```

Without the device it reports the error value and exits:

```text
cannot open /dev/ttyUSB0: serial.open: /dev/ttyUSB0: No such file or directory
```

### 4. Command and response (AT commands)

The request/response pattern of modems and instruments. Pass a port to use a
real modem (**needs a device**); without arguments it talks to a simulated
modem running as an `fg` task on a virtual pair.
[`examples/04-command-response.fg`](examples/04-command-response.fg)

```fogu
// 04 — Send a command and wait for the answer: the request/response pattern
// of modems (AT commands), lab instruments (SCPI) and most serial protocols.
//
//   fogu 04-command-response.fg /dev/ttyUSB0   a real modem (NEEDS A DEVICE)
//   fogu 04-command-response.fg                a simulated modem on a virtual pair (Unix)
import serial from "hardware/serial"

// A tiny fake modem on the other end of a virtual pair, run as a background task.
fn fakeModem(port) {
    loop {
        const [cmd, err] = port.readLine(10s)
        if err != nil {
            return
        }
        const reply = match cmd {
            "AT" => "OK\r\n"
            "ATI" => "Fogu Virtual Modem\r\nRevision 1.0\r\nOK\r\n"
            "AT+CSQ" => "+CSQ: 18,99\r\nOK\r\n"
            _ => "ERROR\r\n"
        }
        port.write(cmd + "\r\n" + reply)    // echo + answer, like a real modem
    }
}

let port = nil
if len(Fogu.args) > 0 {
    port = serial.open(Fogu.args[0], { baud: 115200, timeout: 2s })?
} else {
    const [a, b] = serial.pair()?
    fg fakeModem(b)
    port = a
}

// Sends one command and collects the reply lines until "OK" or "ERROR".
fn command(cmd) {
    port.clear()                          // drop stale input first
    port.write(cmd + "\r\n")?
    const reply = []
    loop {
        const line = port.readLine(2s)?   // a timeout returns the error to the caller
        if line == "" || line == cmd {
            continue                      // blank lines and the modem's echo
        }
        if line == "OK" {
            return reply, nil
        }
        if line.starts_with("ERROR") || line.starts_with("+CME ERROR") {
            return nil, error(`${cmd}: ${line}`)
        }
        reply.push(line)
    }
}

print(command("AT")?)
print(command("ATI")?)
print(command("AT+CSQ")?)

const [_r, err] = command("AT+NOPE")
print("bad command:", err)
port.close()
```

```text
[]
[Fogu Virtual Modem, Revision 1.0]
[+CSQ: 18,99]
bad command: error: AT+NOPE: ERROR
```

### 5. Modbus TCP device simulator

A Modbus slave that serves a changing temperature and counter and reports
what clients write: something to develop against before the real PLC
arrives. [`examples/05-modbus-simulator.fg`](examples/05-modbus-simulator.fg)

```fogu
// 05 — A Modbus TCP slave (server) that simulates a small device: a temperature
// in holding registers 0-1 (float), a counter in register 2, and a "pump" coil
// that clients can switch. Point any Modbus tool (or example 06/09) at it.
//
//   fogu 05-modbus-simulator.fg            runs until Ctrl+C
//   fogu 05-modbus-simulator.fg 5          stops after 5 seconds
//
// Port 1502 is used because ports below 1024 (the standard 502) need root.
import modbus from "hardware/modbus"
import time from "fogu:time"

let srv = modbus.server("0.0.0.0:1502", { unit: 1 })?
print(`Modbus TCP simulator on port ${srv.port} (unit 1)`)

let seconds = -1
if len(Fogu.args) > 0 {
    seconds = int(Fogu.args[0])
}

let tick = 0
while seconds < 0 || tick < seconds {
    // The server answers clients on its own threads from these tables;
    // the program only updates them.
    const temp = 20.0 + float(tick % 10) * 0.5
    srv.setHolding(0, modbus.fromFloat(temp))
    srv.setHolding(2, [tick])
    // What clients wrote since the last call:
    for c in srv.changes() {
        print(`client wrote ${c.table}[${c.address}] = ${c.values}`)
    }
    tick += 1
    time.delay(1s)
}
srv.close()
print("simulator stopped")
```

Output of `fogu 05-modbus-simulator.fg 8` while a client wrote coil 0 and
holding register 10:

```text
Modbus TCP simulator on port 1502 (unit 1)
client wrote coils[0] = [true]
client wrote holding[10] = [42]
simulator stopped
```

### 6. Modbus TCP client: read and write registers

Read holding/input registers and discrete inputs, decode floats and signed
values, write registers and coils. Self-contained (it starts its own
simulated slave). [`examples/06-modbus-client.fg`](examples/06-modbus-client.fg)

```fogu
// 06 — A Modbus TCP client: read and write the registers of a PLC, meter or
// drive. Self-contained: it starts its own simulated slave on a free local
// port first. To use a real device, delete the server lines and connect to
// its address, e.g. modbus.connect("192.168.0.10:502", { unit: 1 }).
import modbus from "hardware/modbus"

// --- a simulated device (stands in for the real one) ---
let srv = modbus.server("127.0.0.1:0")?        // port 0: pick a free port
srv.setHolding(0, modbus.fromFloat(21.5))        // temperature, float over 2 registers
srv.setHolding(2, [1234])                        // a counter
srv.setInputs(0, [65535])                        // a signed value: -1 as 16 bits
srv.setDiscrete(0, [true, false, true])          // digital inputs

// --- the client ---
let plc = modbus.connect("127.0.0.1:" + str(srv.port), { unit: 1, timeout: 2s })?

const regs: list<u16> = plc.readHolding(0, 3)?   // registers are 0..65535: a compact list, 2 bytes each
print("raw holding 0..2:", regs)
print("temperature:", modbus.toFloat(regs.slice(0, 2)))
print("counter:", regs[2])
print("input 0 as int16:", modbus.toInt16(plc.readInputs(0, 1)?[0]))
print("digital inputs:", plc.readDiscrete(0, 3)?)

plc.writeRegister(10, 500)?                      // a setpoint
plc.writeCoil(0, true)?                          // start the pump
plc.writeRegisters(20, modbus.fromInt32(-100000))?
print("written:", plc.readHolding(10, 1)?, plc.readCoils(0, 1)?, modbus.toInt32(plc.readHolding(20, 2)?))

// A Modbus exception is an error value, not a crash:
const [_v, err] = plc.readHolding(9999, 5)
print("out of range:", err)

plc.close()
srv.close()
```

```text
raw holding 0..2: [16812, 0, 1234]
temperature: 21.5
counter: 1234
input 0 as int16: -1
digital inputs: [true, false, true]
written: [500] [true] -100000
out of range: error: modbus: exception 2 (illegal data address)
```

### 7. Modbus RTU over a serial line

The same client API over RS-485. Pass a port for a real bus (**needs a
device**); without arguments a simulated energy meter answers on a virtual
pair. [`examples/07-modbus-rtu.fg`](examples/07-modbus-rtu.fg)

```fogu
// 07 — Modbus RTU: the same client API over an RS-485 serial line (energy
// meters, VFDs, temperature controllers). Open the serial port with the bus
// settings, then wrap it with modbus.rtu().
//
//   fogu 07-modbus-rtu.fg /dev/ttyUSB0     a real RS-485 bus (NEEDS A DEVICE)
//   fogu 07-modbus-rtu.fg                  a simulated slave on a virtual pair (Unix)
import serial from "hardware/serial"
import modbus from "hardware/modbus"

let port = nil
if len(Fogu.args) > 0 {
    // Typical RS-485 settings; check your device's manual.
    port = serial.open(Fogu.args[0], { baud: 9600, parity: "none", stopBits: 1, timeout: 1s })?
} else {
    const [a, b] = serial.pair()?
    let slave = modbus.rtuServer(b, { unit: 3 })   // a simulated meter at address 3
    slave.setInputs(0, modbus.fromFloat(230.4))      // voltage
    slave.setInputs(2, modbus.fromFloat(4.75))       // current
    port = a
}

// A float32 has ~7 significant digits: round for display.
fn round2(x) { return float(int(x * 100.0 + 0.5)) / 100.0 }

let meter = modbus.rtu(port, { unit: 3, timeout: 1s })
const v = modbus.toFloat(meter.readInputs(0, 2)?)
const i = modbus.toFloat(meter.readInputs(2, 2)?)
print(`voltage ${round2(v)} V, current ${round2(i)} A, power ${round2(v * i)} W`)

// One port can serve several slaves on the same bus: change the unit.
meter.unit = 4
const [_x, err] = meter.readInputs(0, 2)
print("unit 4:", err)

meter.close()
port.close()
```

```text
voltage 230.4 V, current 4.75 A, power 1094.4 W
unit 4: error: modbus: timed out waiting for the response
```

### 8. List USB devices

Find a device's vendor/product id before opening it for raw transfers.
[`examples/08-usb-list.fg`](examples/08-usb-list.fg)

```fogu
// 08 — List the USB devices on this machine with their vendor/product ids,
// the first step before opening one for raw transfers (see the README).
// Runs anywhere; inside WSL or a container the list may be empty.
import usb from "hardware/usb"

const devices = usb.list()?
print(`${len(devices)} USB device(s)`)
for d in devices {
    print(d.id, d.speed, d.manufacturer ?? "?", "-", d.product ?? "?")
}

// Open one by vendor/product id; a missing device is an error value.
const [_dev, err] = usb.open({ vid: 0x2341, pid: 0x0043 })   // an Arduino Uno
if err != nil {
    print("Arduino Uno:", err.message)
}
```

Output in WSL2 (only the virtual host controllers are visible):

```text
2 USB device(s)
1d6b:0002 high Linux 5.15.146.1-microsoft-standard-WSL2 vhci_hcd - USB/IP Virtual Host Controller
1d6b:0003 super Linux 5.15.146.1-microsoft-standard-WSL2 vhci_hcd - USB/IP Virtual Host Controller
Arduino Uno: usb.open: no matching device
```

With a device attached, raw transfers look like this (**needs a device**,
here an Arduino Uno):

```fogu
let dev = usb.open({ vid: 0x2341, pid: 0x0043 })?
print(dev.endpoints())               // [{address: 2, direction: out, type: bulk, …}, …]
let itf = dev.claim(0)?              // claim interface 0
itf.bulkOut(0x02, [1, 2, 3])?
print(itf.bulkIn(0x81, 64, 1s)?)     // <buffer …>
itf.close()
dev.close()
```

### 9. Control a TV with HDMI-CEC

**Needs a device**: a CEC-capable HDMI port (`/dev/cec0`, e.g. a Raspberry
Pi) or a Pulse-Eight USB-CEC adapter with libCEC's `cec-client` on `PATH`.
[`examples/09-hdmi-cec.fg`](examples/09-hdmi-cec.fg)

```fogu
// 09 — Control a TV over the HDMI cable with HDMI-CEC: discover the devices,
// wake the TV, switch it to our input, turn the volume up, then watch the bus.
// NEEDS A DEVICE: a board with a CEC-capable HDMI port (/dev/cec0, e.g. a
// Raspberry Pi) or a Pulse-Eight USB-CEC adapter with libCEC's cec-client on PATH.
// Without one, try it against the fake cec-client used by the tests:
//   PATH=../tests/fixtures:$PATH fogu 09-hdmi-cec.fg
import hdmi from "hardware/hdmi"

print("CEC adapters (/dev/cec*):", hdmi.devices())

const [cec, err] = hdmi.open({ name: "Fogu" })   // /dev/cec0 if present, else cec-client
if err != nil {
    print("no CEC adapter:", err.message)
    Fogu.exit(1)
}
print(`we are logical address ${cec.logicalAddress} at ${cec.physicalAddress} (${cec.backend})`)

for d in cec.scan()? {
    print(`  ${d.address}: ${d.device} "${d.name}" power=${d.power}`)
}

cec.on()?                           // wake the TV
cec.activeSource()?                 // "watch me": the TV switches to our input
print("TV power:", cec.powerStatus("tv")?)
cec.volumeUp()?                     // goes to the audio system (or the TV)

// Incoming messages are polled (there are no callbacks).
const msg = cec.receive(2s)?
if msg != nil {
    print("received:", msg)
}
cec.close()
```

Without an adapter:

```text
CEC adapters (/dev/cec*): []
no CEC adapter: hdmi.open: no /dev/cec device and cannot run 'cec-client' (libCEC): No such file or directory (os error 2)
```

Against the fake `cec-client` of the tests
(`PATH=../tests/fixtures:$PATH fogu 09-hdmi-cec.fg`), which plays a TV and a
soundbar:

```text
CEC adapters (/dev/cec*): []
we are logical address 4 at 1.0.0.0 (cec-client)
  0: TV "Living Room TV" power=on
  5: Audio system "Soundbar" power=on
TV power: on
```

### 10. Poll a device and log to CSV

A data logger: read a Modbus device every second and append rows to a CSV
file; a failed read is logged and the loop goes on.
[`examples/10-poll-to-csv.fg`](examples/10-poll-to-csv.fg)

```fogu
// 10 — A data logger: poll a Modbus device every second and append each sample
// to a CSV file. A read that fails (cable pulled, device rebooting) is logged
// and the loop carries on.
//
//   fogu 05-modbus-simulator.fg &          start the simulator (or use a real device)
//   fogu 10-poll-to-csv.fg 127.0.0.1:1502 5
//   (arguments: address, number of samples; 0 = forever)
import modbus from "hardware/modbus"
import fs from "fogu:fs"
import time from "fogu:time"

fn arg(i, def) {
    if len(Fogu.args) > i {
        return Fogu.args[i]
    }
    return def
}

const address = arg(0, "127.0.0.1:1502")
const samples = int(arg(1, "5"))
const file = "samples.csv"

let plc = modbus.connect(address, { unit: 1, timeout: 1s })?
if !fs.exists(file) {
    fs.writeText(file, "time,temperature,counter\n")?
}

// One sample as a map. Note: readHolding returns a plain list on success, so
// `const [regs, err] = plc.readHolding(...)` would destructure the list itself.
// Use `?` inside a function and return `value, nil` explicitly instead.
fn sample() {
    const regs: list<u16> = plc.readHolding(0, 3)?   // what comes back: registers, 0..65535
    return { temperature: modbus.toFloat(regs.slice(0, 2)), counter: regs[2] }, nil
}

let n = 0
while samples == 0 || n < samples {
    const now = time.Date().toISOString()
    const [s, err] = sample()
    if err != nil {
        print(now, "read failed:", err.message)
    } else {
        const row = `${now},${s.temperature},${s.counter}`
        fs.append(file, row + "\n")?
        print(row)
    }
    n += 1
    time.delay(1s)
}
plc.close()
print(`${n} polls done, data in ${file}`)
```

Output with the simulator of example 5 running (`fogu 05-modbus-simulator.fg 2 &`
then `fogu 10-poll-to-csv.fg 127.0.0.1:1502 4`); the simulator stops after
two seconds, so the last two reads fail:

```text
2026-10-29T12:25:31.440Z,20.0,0
2026-10-29T12:25:32.476Z,20.5,1
2026-10-29T12:25:33.478Z read failed: modbus: the connection was closed
2026-10-29T12:25:34.479Z read failed: modbus: send failed: Broken pipe (os error 32)
4 polls done, data in samples.csv
```

## Importing

```fogu
import serial from "hardware/serial"
import modbus from "hardware/modbus"
import usb from "hardware/usb"
import hdmi from "hardware/hdmi"
```

or `import hw from "hardware"`, which gathers them: `hw.serial`, `hw.modbus`,
`hw.usb`, `hw.hdmi`, `hw.version`.

## API reference

"· error" means an `error` value is returned on an operational failure (use
`const [v, err] = …` or `?`); programming errors (wrong argument types)
stop the program with `panic`.

### hardware/serial

| Function / method | Result |
| --- | --- |
| `serial.list()` | `[{ name, type, vid, pid, serialNumber, manufacturer, product }]` · error |
| `serial.open(path, { baud = 9600, dataBits = 8, parity = "none", stopBits = 1, flow = "none", timeout = 1s })` | SerialPort · error |
| `serial.pair()` | `[a, b]` · error — two connected virtual ports (Unix) |
| fields `port.name · port.open` | |
| `port.write(str \| buffer \| [bytes])` | int · error |
| `port.read(max = 4096, timeout) · readText(max, timeout)` | buffer · str — what arrived before the timeout (maybe nothing) |
| `port.readLine(timeout) · readUntil(delimiter, timeout)` | str · buffer · error — a timeout is an error value |
| `port.available() · clear() · flush() · setBaud(n) · setDtr(on) · setRts(on) · signals()` | `signals`: `{ cts, dsr, ri, cd }` |
| `port.close() · free() · handle() · toString()` | |

### hardware/modbus

Addresses are 0-based (the PDU address). A Modbus exception or a timeout is
an `error` value.

| Function / method | Result |
| --- | --- |
| `modbus.connect("host:port", { unit = 1, timeout = 3s })` | ModbusClient · error (port 502 when omitted) |
| `modbus.rtu(serialPort, { unit = 1, timeout = 3s })` | ModbusClient |
| fields `c.unit` (may be changed) `· c.address` | |
| `c.readCoils(addr, n) · readDiscrete(addr, n)` | list of bool (a compact `list<bool>`, see [Memory](#memory)) · error |
| `c.readHolding(addr, n) · readInputs(addr, n)` | list of int 0..65535 (a compact `list<u16>`) · error |
| `c.writeCoil(addr, bool) · writeCoils(addr, [bools]) · writeRegister(addr, v) · writeRegisters(addr, [values])` | nil · error |
| `modbus.server("host:port", { coils, discrete, holding, inputs, unit }) · rtuServer(serialPort, opts)` | ModbusServer · error (10000 of each table by default; port 0 picks a free port) |
| fields `srv.address · srv.port` | |
| `srv.setHolding(addr, values) · setInputs · setCoils · setDiscrete · getHolding(addr, n) · getInputs · getCoils · getDiscrete` | `get*`: `list<u16>` (registers) or `list<bool>` (coils, discrete) |
| `srv.changes()` | `[{ table, address, values }]` — the writes clients made since the last call (`values`: `list<u16>` or `list<bool>`) |
| `modbus.toFloat(regs, { swap }) · fromFloat(f, { swap }) · toInt32 · toUint32 · fromInt32 · toInt16` | 32-bit values over two registers, big-endian words (`swap: true` for little-endian word order); pure Fogu; `fromFloat`/`fromInt32` give a `list<u16>` |
| `c.close() · srv.close()` (also `free() handle() toString()`) | |

A server answers on native threads from its own tables; the program changes
them with `set*`/`get*` and polls `changes()` for what clients wrote (there
are no request callbacks).

### hardware/usb

| Function / method | Result |
| --- | --- |
| `usb.list()` | `[{ vid, pid, id, bus, address, manufacturer, product, serial, class, speed, interfaces }]` · error |
| `usb.open({ vid, pid, serial }) · usb.open(vid, pid)` | UsbDevice · error (fields: those of `list()`) |
| `dev.endpoints() · dev.claim(interface = 0, { detach = true }) · dev.reset() · dev.close()` | `claim` → UsbInterface · error |
| `itf.controlIn({ type = "vendor", recipient = "device", request, value, index }, length, timeout)` | buffer · error |
| `itf.controlOut(setup, data, timeout)` | int · error |
| `itf.bulkIn(endpoint, length, timeout) · interruptIn(…)` | buffer · error |
| `itf.bulkOut(endpoint, data, timeout) · interruptOut(…) · setAlt(n)` | int · error |
| field `itf.number`; `itf.close()` | releases the interface |

### hardware/hdmi

Logical addresses: 0 TV, 4 playback, 5 audio system, 15 broadcast (or
`"tv"`, `"audio"`, `"broadcast"`).

| Function / method | Result |
| --- | --- |
| `hdmi.open(device = "/dev/cec0", { backend = "kernel" \| "cec-client", name = "Fogu", type = "playback" })` | Cec · error |
| `hdmi.devices() · hdmi.keys` | list |
| fields `cec.logicalAddress · physicalAddress · backend` | |
| `cec.on(addr = TV) · standby(addr = broadcast) · off` | nil · error |
| `cec.activeSource() · inactiveSource() · setInput(n \| "2.0.0.0")` | nil · error |
| `cec.volumeUp() · volumeDown() · mute() · key(name \| code, addr)` | nil · error |
| `cec.powerStatus(addr) · osdName(addr) · vendor(addr) · physicalAddressOf(addr)` | str \| nil · error |
| `cec.scan()` | `[{ address, device, name, power }]` · error |
| `cec.send(addr, opcode, [params], { reply }) · receive(timeout = 1s)` | `{ from, to, opcode, params }` \| nil · error |
| `cec.close()` | stops `cec-client` / closes `/dev/cecN` |

`hdmi.open()` uses `/dev/cec0` when it exists (Linux), otherwise
`cec-client`; force one with `{ backend: "kernel" }` or
`{ backend: "cec-client" }`.

### Every module

`load() · loadLibrary() · setLibrary(p) · libraryPath() · handles() ·
freeAll() · cooperative(on?) · nativeVersion()` — see
[Native library](#native-library) below.

### Timeouts

| Operation | Timeout |
| --- | --- |
| serial reads | the argument, else the port's `timeout` (default 1s) |
| `modbus.connect` and requests | the client's `timeout` (default 3s) |
| USB transfers | the argument (default 1s) |
| HDMI-CEC | ~0.6 s per message, 1.5 s when a reply is awaited; `receive(timeout)` (default 1s); `hdmi.open` with `cec-client` up to 15 s |

## Platforms

| Part | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Serial port names | `/dev/ttyUSB0`, `/dev/ttyACM0`, `/dev/ttyS0` | `/dev/cu.usbserial-…` (use `cu.*`, not `tty.*`, to open without waiting for DCD) | `COM3` (`\\.\COM10` and up also work) |
| Serial permissions | the user must be in the `dialout` (Debian/Ubuntu) or `uucp` (Arch) group | none | none |
| `serial.list()` | from sysfs | IOKit | SetupAPI |
| `serial.pair()` (virtual ports) | yes (pseudo-terminals) | yes | **no**: returns an error value |
| USB access | needs a udev rule giving the user the device (e.g. `SUBSYSTEM=="usb", ATTR{idVendor}=="2341", MODE="0660", GROUP="plugdev"`); `claim()` detaches a kernel driver by default | a kernel driver may own the interface (no detaching); HID devices are usually not claimable | the device must use the **WinUSB** driver (install it with Zadig or a WinUSB INF); `bus` is 0 |
| HDMI-CEC | kernel CEC API (`/dev/cecN`: Raspberry Pi, many ARM boards, some GPUs; the user needs access, usually the `video` group) or `cec-client` | `cec-client` (libCEC, Pulse-Eight USB adapter) | `cec-client.exe` (libCEC; add its folder to `PATH`) |
| `hdmi.devices()` | the `/dev/cec*` files | `[]` | `[]` |

## Troubleshooting

**`Permission denied` opening `/dev/ttyUSB0` (Linux).** Add yourself to the
group that owns the device and log in again:
`sudo usermod -aG dialout $USER` (Arch: `uucp`). Check with
`ls -l /dev/ttyUSB0`.

**The port is busy** (`Device or resource busy`, or `Access is denied` on
Windows). Another program holds it
(a serial monitor, the Arduino IDE, `ModemManager`, a second copy of your
script). Close it; on Ubuntu, `ModemManager` grabs new USB modems for a few
seconds after they are plugged in. Inside one program, `close()` a port
before opening it again — ports are not closed automatically (see
[Native handles](#native-handles-are-not-garbage-collected)).

**Which name on Windows?** `COM3`, `COM4`… (see Device Manager or
`serial.list()`). From `COM10` up, `\\.\COM10` also works.

**macOS: `open` hangs.** Use `/dev/cu.*`, not `/dev/tty.*`.

**`serial: timed out waiting for a line`.** Nothing (or no line ending)
arrived within the timeout. Check the baud rate, the line ending the device
sends (`readUntil("\r", …)` if it sends only CR) and the wiring (TX↔RX
crossed). Use `port.read(64, 1s)` to see the raw bytes.

**`modbus: timed out waiting for the response`.** Wrong unit id, wrong
serial settings (baud, parity) on RTU, or the device is not reachable. On
RS-485, check A/B polarity and termination. Raise `timeout` for slow devices.

**`modbus: exception 2 (illegal data address)`.** The register is not
mapped on the device. Addresses here are 0-based: the "40001" of a manual is
holding register `0`.

**Floats look wrong.** The device may use little-endian word order:
`modbus.toFloat(regs, { swap: true })`.

**`usb.open: no matching device` but `usb.list()` shows it**, or a
permission error: on Linux add a udev rule; on Windows install WinUSB with
Zadig. In WSL2, attach the device with `usbipd` first.

**`hdmi.open: no /dev/cec device and cannot run 'cec-client'`.** No kernel
CEC adapter and libCEC is not installed (or not on `PATH`).

**`const [v, err] = c.readHolding(...)` gives a number in `v`.** On success
these calls return the plain list (as the standard library does), so
destructuring takes the list apart. Destructure only where you expect the
error, or wrap the call in a function that uses `?` and returns
`value, nil` (example 10).

**The native library is not found.** The first call stops with the list of
searched paths. Call `serial.load()` to get it as an error value, and see
[Native library](#native-library).

## Limitations

- No callbacks from native code: Modbus servers are table-based (poll
  `srv.changes()`), CEC messages are polled with `cec.receive(timeout)`.
- Native objects are not garbage-collected: call `close()` (or `freeAll()`).
- `serial.pair()` does not exist on Windows.
- USB uses nusb: no isochronous transfers; on macOS a kernel driver may keep
  an interface; on Windows only WinUSB devices can be opened.
- Every call crosses an ffi boundary as JSON (~25–50 µs); read blocks of
  registers rather than one at a time in hot loops.

## Under the hood

### Native library

The modules are Fogu code (`serial.fg`, `modbus.fg`, `usb.fg`, `hdmi.fg`,
`_objects.fg`, `_native.fg`) over a native Rust core (`native/`, a `cdylib`
built on `serialport`, `nusb` and `serde_json`) reached **only through
`fogu:ffi`**, with a small JSON-based C ABI.

The library file is looked for in this order (the first existing file is
opened, on the first call):

1. `setLibrary(path)` — called by the program (`serial.setLibrary(...)`, a file or a folder);
2. `$FOGU_HARDWARE_LIB` — a file or the folder that holds it;
3. relative to the main program's project root (`Fogu.asset`, i.e. the nearest
   `fogu.json` of the program being run), for the library itself (`.`),
   a checkout in `libs/hardware/` and a vendored `fogu_modules/hardware/`:
   `<base>/native/target/release/<file>` and `<base>/native/lib/<file>`;
4. `$FOGU_LIBS/hardware/native/{target/release,lib}/<file>`;
5. `$FOGU_HOME/libs/hardware/native/{target/release,lib}/<file>`
   (`$FOGU_HOME` defaults to `~/.fogu`);
6. `$FOGU_HOME/fogu_modules/hardware@*/native/target/release/<file>`
   (packages installed by `fogu add`).

If none exists, the first call stops the program with a message that lists the
paths and says to run `cargo build --release` in `native/`. Call
`serial.load()` (any module: `modbus.load()`, `usb.loadLibrary()`…) first to
get that as an `error` value instead; `libraryPath()` tells which file was loaded.

| OS | File |
| --- | --- |
| Linux | `libfogu_hardware.so` |
| macOS | `libfogu_hardware.dylib` |
| Windows | `fogu_hardware.dll` (no `lib` prefix) |

### Build

You need Rust (stable, edition 2024). No C compiler and no system libraries
are needed.

```sh
cd libs/hardware/native
cargo build --release
```

Cross-compiling (install the target with `rustup target add …`; the crates
are pure Rust):

```sh
cargo build --release --target x86_64-pc-windows-gnu      # → target/x86_64-pc-windows-gnu/release/fogu_hardware.dll
cargo build --release --target aarch64-unknown-linux-gnu  # → target/aarch64-unknown-linux-gnu/release/libfogu_hardware.so (Raspberry Pi 64-bit)
cargo build --release --target aarch64-apple-darwin       # on a Mac (or with osxcross)
```

A cross-compiled file is not in `target/release/`; copy it to `native/lib/`
(also searched) or point `FOGU_HARDWARE_LIB` at it.

### Tests

```sh
cd libs/hardware
fogu tests/run.fg           # output tests
cd tests && fogu test       # handles, close(), cooperative waits (handles.test.fg), compact results (packed.test.fg)
cd ../native && cargo test  # the C API and the protocol code
```

No hardware is needed: serial ports are virtual pairs, Modbus TCP runs on
`127.0.0.1`, Modbus RTU over a virtual serial pair, and HDMI-CEC talks to a
fake `cec-client` shell script (`tests/fixtures/cec-client`, put first on
`PATH` by `tests/run.fg`). USB is tested without a device (listing, opening
a missing device, argument checks); `tests/stdlib_usb.fg` needs an Arduino
and is only type-checked.

### Native handles are not garbage-collected

Ports, Modbus clients and servers, USB devices and interfaces and CEC adapters
live in the native library; the Fogu structs only hold a handle. Fogu has no
finalizers, so **every object stays open until it is closed** (a forgotten
server keeps answering) until `close()`, `freeAll()` or the end of the program:

- `x.close()` (alias `x.free()`) closes and releases one object; afterwards its
  methods return an error value (`serial: the port is closed`,
  `modbus: the client is closed`, …);
- `serial.freeAll()` (any module) closes and releases every object;
- `serial.handles()` counts the live ones (for leak checks).

A Modbus RTU client or server shares its serial port: closing the port's
`SerialPort` does not close it for them; it closes when they are closed too.

### Blocking I/O and other `fg` tasks

A call through `fogu:ffi` runs on the Fogu thread, so a blocking read would
freeze every other `fg` task. Operations that wait for a device — serial
`write read readText readLine readUntil flush`, `serial.open`, every Modbus
client request and `modbus.connect`, USB transfers, `usb.open`,
`dev.reset()`, `hdmi.open` and every `Cec` method — run on a native worker
thread. The calling task waits in slices of 10 ms and yields between them, so
other tasks keep running; the wait still ends at the operation's own timeout.
Modbus servers answer on their own native threads all the time.

`serial.cooperative(false)` (any module; one setting for the library) calls
blocking operations directly instead: a little less latency per call in
tight polling loops, but every other task is frozen until the call returns
or times out. `cooperative()` returns the setting.

### Performance

Every call crosses the ffi boundary with its arguments and result encoded as
JSON: about **25–50 µs** per call on top of the I/O. Device I/O dominates
anyway (a serial byte at 9600 baud takes ~1 ms; a Modbus request on a LAN
1–10 ms). Measured on a busy 16-core WSL2 machine (best of three runs, ms):

| Loop | old `fogu:*` | now (cooperative, default) | now (`cooperative(false)`) |
| --- | --- | --- | --- |
| 1000 × Modbus TCP `readHolding(0, 10)` on 127.0.0.1 | 115 | 227 | 180 |
| 500 × serial `write` + `readLine` on a virtual pair | 37 | 68 | 63 |

The register conversions (`toFloat`, `fromFloat`, …) are written in Fogu
and cost no native call.

### Memory

Since 0.2.0 the results whose range Modbus defines come back with sized
storage (Fogu 0.8.3 or later): the same lists, with the same elements,
printing, JSON and equality, held in a fraction of the memory. Only what is
held in bulk was retyped; each case with what it holds and its size:

| Result | Type | Per element | Why |
| --- | --- | --- | --- |
| `c.readHolding` `c.readInputs` `srv.getHolding` `srv.getInputs` | `list<u16>` | 24 → 2 bytes | up to 125 registers per read, 65536 per table; poll histories and table snapshots |
| `c.readCoils` `c.readDiscrete` `srv.getCoils` `srv.getDiscrete` | `list<bool>` | 24 → 1 byte | up to 2000 coils per read, 65536 per table |
| `values` of each `srv.changes()` entry | `list<u16>` / `list<bool>` | 24 → 2 / 1 bytes | up to 123 registers or 1968 coils per write; change logs |
| `modbus.fromFloat` `modbus.fromInt32` | `list<u16>` | 48 → 4 bytes per pair | setpoint and sample tables of many pairs |

Everything else is as before: serial and USB bytes are `buffer` values
(already one byte each), a CEC frame's `params` (at most 14 bytes, never held
in bulk) is an ordinary list, and the struct fields are single values. The
library keeps no data of its own on the Fogu side: tables, receive buffers
and frames live in the native library.

Measured with Fogu 0.8.3 on WSL2, 0.1.1 → 0.2.0, the same program (plain code,
no annotations) keeping every result. Peak memory of the process (a program
doing a single read peaks at 17.6 MB) and wall time, best of 7 interleaved runs:

| Program | 0.1.1 | 0.2.0 |
| --- | --- | --- |
| 4000 × `readHolding(0, 125)` (500,000 registers kept) | 33.1 MB · 1.23 s | 18.8 MB · 0.93 s |
| 1000 × `readCoils(0, 2000)` (2,000,000 coils kept) | 68.3 MB · 1.83 s | 20.1 MB · 0.47 s |
| 300 × `srv.getHolding(0, 10000)` (3,000,000 registers kept) | 104.6 MB · 1.95 s | 38.0 MB · 0.36 s |
| 3000 × `writeRegisters` of 100, every `changes()` entry kept | 31.2 MB · 1.13 s | 19.2 MB · 1.11 s |
| 300,000 × `fromFloat` kept, then `toFloat` of each | 76.3 MB · 2.06 s | 55.5 MB · 2.07 s |
| 20,000 × `readHolding(0, 10)`, nothing kept | 17.1 MB · 3.88 s | 16.8 MB · 3.84 s |

The reads are also faster because a result list is no longer copied element
by element on its way out of the library.

**What changes for a program.** Reading, indexing, `len`, `for`, `slice`,
printing, `json.stringify`, `==` with an ordinary list and passing the list
back to `writeRegisters` / `setHolding` / `writeCoils` / `toFloat` work as
before. Storing a value the type cannot hold is now a type error that stops
the program (`type mismatch: a list<u16> holds u16, got …`) where 0.1.x kept
it silently:

```fogu
const regs = plc.readHolding(0, 3)?
regs.push(65535)                   // fine: a register
regs.push(70000)                   // type error (also -2, 1.5, nil, "text")
const coils = plc.readCoils(0, 8)?
coils.push(1)                      // type error: only true / false
```

A program that wants to store other values in the same list (signed values
after `toInt16`, scaled floats, `nil` for "no reading") takes an ordinary
copy, which holds anything:

```fogu
const any = regs.map((x) => x)     // or regs.concat([])
any.push(-2)
const signed: list<int> = regs.map(modbus.toInt16)   // or its own compact kind
```

### C API

`native/include/fogu_hardware.h`:

```c
const char *fhw_call(const char *request_json);  /* {"op": "port.readLine", "args": [...]} → {"ok": …} | {"err": "…"} | {"fatal": "…"} */
void        fhw_release(uint64_t handle);         /* closes and frees one native object */
uint64_t    fhw_count(void);                      /* live native objects */
```

Native objects travel as `{"$h": id, "$t": "port" | "client" | "server" |
"device" | "interface" | "cec", …fields}`; buffers as `{"$b": "<hex>"}`;
durations (in requests) as `{"$d": nanoseconds}` or int milliseconds; NaN and
infinities as `{"$f": "nan" | "inf" | "-inf"}`. The string returned by
`fhw_call` belongs to the library (a thread-local buffer, valid until the next
call on that thread): callers never free it. `err` is an operational failure
(Fogu returns an `error` value), `fatal` a programming error (Fogu stops the
program). A request with `"wait": ms` runs on a library worker thread and
answers `{"job": id}` if it is not done within `ms`; `{"op": "job.wait",
"args": [id, ms]}` waits again. Operation names: `serial.*`, `port.*`,
`modbus.*`, `client.*` (args: handle, unit, …), `server.*`, `usb.*`,
`device.*`, `interface.*`, `hdmi.*`, `cec.*`, `handle.*`, `job.wait` (see the header).
Panics inside the library are caught and returned as `fatal`.

### Migrating from the old `fogu:serial`, `fogu:modbus`, `fogu:usb`, `fogu:hdmi`

This library replaces those built-in modules. The API and output are the
same (the old conformance test and the stdlib examples run unchanged except
for the imports), apart from:

| Old | Now | Why |
| --- | --- | --- |
| `import serial from "fogu:serial"` (and `modbus`, `usb`, `hdmi`) | `import serial from "hardware/serial"` | external library |
| `print(port)` showed `<native object SerialPort>` | `print(port.toString())` → `<SerialPort /dev/pts/3>` (`print(port)` shows `SerialPort{_h: …, name: …, open: …}`) | Fogu structs print as `Type{fields}`; there is no display hook |
| `typeof(port)` was `"object"` | `"struct"` | wrappers are Fogu structs |
| Objects closed when unreachable (port closed, server stopped, `cec-client` killed) | `close()` / `free()` / `freeAll()` | handles are not garbage-collected (no finalizers) |
| `srv.close()` only stopped answering: `get*`/`set*` still worked | after `close()` they return the error value `modbus: the server is closed` | `close()` releases the handle |
| `cec.close()` did nothing (`cec-client` ran until the value was collected) | `close()` stops `cec-client` / closes `/dev/cecN`; later calls return `hdmi: the adapter is closed` | as above |
| `UsbInterface` had no `close()` | `itf.close()` / `free()` releases the interface | handles |
| `client.unit = 300` failed at the assignment | the next request stops the program with the same message (`ModbusClient: only 'unit' (0..255) can be set`); other fields can be assigned but are only copies | struct fields are plain values (no setters) |
| Programming errors stopped the program with the message | same message, prefixed `panic:` (reported at `_objects.fg`) | a Fogu library stops a program with `panic` |
| A failed call used as a plain value, e.g. `print(c.readHolding(99, 5))`, printed `error: …` | prints `[nil, error: …]`; destructure (`const [v, err] = …`) or use `?` | a Fogu function returns `nil, error` as two values |
| unknown method: `method 'x' does not exist on SerialPort (…)` | Fogu's own message for a missing struct method | wrappers are structs |
| `hdmi.open` with `cec-client`: `logicalAddress` was always 15 (the `logical address(es) = Playback 1 (4)` line was misparsed), so messages were sent from "unregistered" | `logicalAddress` is the claimed address (4 above) | **bug fix** (the only output difference in the tests: `hdmi_cec_client.fg` line 2) |
| Blocking calls ran on a worker thread with no extra cost | they still do (cooperatively), with a little more latency; `cooperative(false)` to call directly | ffi calls block the Fogu thread |
| Error texts naming `fogu:serial` (`modbus.rtu: expects an open fogu:serial port`) | name `hardware/serial` | |
| Register and coil results were ordinary lists that held any value | since 0.2.0 they are `list<u16>` / `list<bool>`: same elements and output, but storing another kind of value in one is a type error (see [Memory](#memory)) | memory: 2 or 1 bytes per element instead of 24 |

### Layout

```
hardware/
  fogu.json  main.fg  serial.fg  modbus.fg  usb.fg  hdmi.fg
  _objects.fg     wrapper structs, JSON encoding/decoding, cooperative waits
  _native.fg      library lookup and the fogu:ffi calls
  native/         Rust crate fogu_hardware (cdylib) + include/fogu_hardware.h
  examples/       01-…10-*.fg, the examples above
  tests/          *.fg + *.out (expected output), handles.test.fg, packed.test.fg, run.fg,
                  fixtures/cec-client (a fake libCEC client), fixtures/packed_store.fg
```

## License

MIT © 2026 Edmilson Soares — see [LICENSE](LICENSE).
