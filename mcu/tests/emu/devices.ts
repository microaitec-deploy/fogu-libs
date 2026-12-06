// Simulated devices for the driver tests (`pico-drivers.ts`, `uno-drivers.ts`):
// I2C slaves that answer with the bytes a scenario file gives them, and three
// devices on plain pins (HC-SR04, DHT11/DHT22, DS18B20) that answer with the
// timing of their datasheets. They know nothing about the drivers under test:
// a scenario is raw register bytes written by hand, and the test compares what
// the firmware prints with values worked out by hand.
//
// A scenario is a JSON file:
//   { "i2c":  [ { "addr": "0x76", "kind": "reg",    "regs": { "0xD0": [96] } },
//               { "addr": "0x40", "kind": "wide",   "regs": { "0x02": [31, 64] } },
//               { "addr": "0x44", "kind": "stream", "reply": [1, 2, 3], "replies": { "2400": [9, 9] } } ],
//     "gpio": [ { "kind": "hcsr04", "trig": 2, "echo": 3, "echo_us": 1160 },
//               { "kind": "dht", "pin": 4, "bytes": [2, 140, 1, 95, 238] },
//               { "kind": "ds18b20", "pin": 5, "scratchpad": [145, 1, 75, 70, 127, 255, 12, 16, 28] } ],
//     "log": true }
//
// I2C kinds:
//   reg     a flat register map with a pointer that moves on: the first byte
//           written is the pointer, more bytes are stored from there, reads
//           return the bytes from the pointer on (BME280, MPU6050, DS3231,
//           PCA9685, MCP23017, SSD1306 as a sink).
//   wide    one value of several bytes per pointer (INA219, ADS1115): the
//           first byte written is the pointer, more bytes replace that value,
//           reads return that value's bytes.
//   stream  no registers: every read returns `reply` from its start, or the
//           entry of `replies` whose key is the hex of the bytes written last
//           (SHT31, AHT20, BH1750, PCF8574).
// Any kind may have "on_write": { "008000": { "0x00": [57, 159] } }: when the
// bytes written in one transfer are exactly the key (hex), the registers
// listed are set — what a chip does by itself after a command (a reset that
// restores a register, a conversion that puts a new result in another).
// With "log": true every transaction is printed after the program's output:
//   [i2c] W 0x76: F4 27        [i2c] R 0x76: 0A 0B      [i2c] NACK 0x10

export type Scenario = { i2c?: any[]; gpio?: any[]; log?: boolean };

const hex2 = (b: number) => b.toString(16).toUpperCase().padStart(2, "0");
const num = (v: any) => (typeof v === "string" ? parseInt(v, v.startsWith("0x") || v.startsWith("0X") ? 16 : 10) : +v);

class Slave {
  addr: number;
  kind: string;
  regs = new Map<number, number[]>();
  reply: number[];
  replies = new Map<string, number[]>();
  onWrite = new Map<string, [number, number[]][]>();
  ptr = 0;
  first = true;
  written: number[] = [];
  lastWrite = "";
  out: number[] = [];
  pos = 0;
  constructor(spec: any) {
    this.addr = num(spec.addr);
    this.kind = spec.kind || "reg";
    for (const [k, v] of Object.entries(spec.regs || {})) {
      const bytes = (v as any[]).map(num);
      if (this.kind === "wide") this.regs.set(num(k), bytes);
      else bytes.forEach((b, i) => this.regs.set(num(k) + i, [b]));
    }
    this.reply = (spec.reply || []).map(num);
    for (const [k, v] of Object.entries(spec.on_write || {}))
      this.onWrite.set(k.toUpperCase(), Object.entries(v as any).map(([r, b]) => [num(r), (b as any[]).map(num)] as [number, number[]]));
    for (const [k, v] of Object.entries(spec.replies || {})) this.replies.set(k.toUpperCase(), (v as any[]).map(num));
  }
  begin(write: boolean) {
    if (write) {
      this.first = true;
      this.written = [];
    } else {
      this.pos = 0;
      if (this.kind === "wide") this.out = this.regs.get(this.ptr) || [];
      else if (this.kind === "stream") this.out = this.replies.get(this.lastWrite) || this.reply;
    }
  }
  setReg(r: number, bytes: number[]) {
    if (this.kind === "wide") this.regs.set(r, bytes);
    else bytes.forEach((b, i) => this.regs.set(r + i, [b]));
  }
  write(b: number) {
    this.written.push(b);
    this.lastWrite = this.written.map(hex2).join("");
    this.store(b);
    for (const [r, bytes] of this.onWrite.get(this.lastWrite) || []) this.setReg(r, bytes);
  }
  store(b: number) {
    if (this.kind === "stream") return;
    if (this.first) {
      this.ptr = b;
      this.first = false;
      if (this.kind === "wide") this.pos = 0;
      return;
    }
    if (this.kind === "wide") {
      const v = this.pos === 0 ? [] : this.regs.get(this.ptr) || [];
      v[this.pos++] = b;
      this.regs.set(this.ptr, v);
    } else {
      this.regs.set(this.ptr, [b]);
      this.ptr = (this.ptr + 1) & 0xff;
    }
  }
  read(): number {
    if (this.kind === "reg") {
      const v = (this.regs.get(this.ptr) || [0])[0];
      this.ptr = (this.ptr + 1) & 0xff;
      return v;
    }
    const v = this.out.length ? this.out[this.pos % this.out.length] : 0xff;
    this.pos++;
    return v;
  }
}

/// An SSD1306 display ("kind": "ssd1306"): it follows the commands and keeps
/// the display RAM (page addressing and horizontal addressing), and the log
/// ends with its state and a picture of the region "dump": [x, y, width, height]
/// ('#' for a lit pixel), as a module mounted the usual way shows it (segment
/// remap A1 and COM scan C8: RAM column 0 on the left, bit 0 of page 0 on top).
class Ssd1306 {
  addr: number;
  kind = "ssd1306";
  ram = new Uint8Array(128 * 8);
  page = 0;
  col = 0;
  colStart = 0;
  colEnd = 127;
  pageStart = 0;
  pageEnd = 7;
  mode = 2;
  on = false;
  inverted = false;
  remap = 0xa0;
  scan = 0xc0;
  contrast = 0x7f;
  multiplex = 0x3f;
  comPins = 0x12;
  pump = 0x10;
  control = -1;
  pending: number[] = [];
  dumpRegion: number[] | null;
  constructor(spec: any) {
    this.addr = num(spec.addr);
    this.dumpRegion = spec.dump ? spec.dump.map(num) : null;
  }
  begin(write: boolean) {
    if (write) {
      this.control = -1;
      this.pending = [];
    }
  }
  write(b: number) {
    if (this.control < 0) {
      this.control = b;
      return;
    }
    if (this.control === 0x40) {
      this.ram[this.page * 128 + this.col] = b;
      if (this.mode === 2) this.col = (this.col + 1) & 127;
      else if (++this.col > this.colEnd) {
        this.col = this.colStart;
        if (++this.page > this.pageEnd) this.page = this.pageStart;
      }
      return;
    }
    // commands: some take arguments
    this.pending.push(b);
    const c = this.pending[0];
    const args = c === 0x21 || c === 0x22 ? 2 : [0x81, 0xa8, 0xd3, 0xd5, 0xd9, 0xda, 0xdb, 0x8d, 0x20].includes(c) ? 1 : 0;
    if (this.pending.length <= args) return;
    const a = this.pending.slice(1);
    this.pending = [];
    if (c >= 0xb0 && c <= 0xb7) this.page = c & 7;
    else if (c <= 0x0f) this.col = (this.col & 0xf0) | c;
    else if (c <= 0x1f) this.col = ((c & 0x0f) << 4) | (this.col & 0x0f);
    else if (c === 0x20) this.mode = a[0];
    else if (c === 0x21) [this.colStart, this.colEnd, this.col] = [a[0], a[1], a[0]];
    else if (c === 0x22) [this.pageStart, this.pageEnd, this.page] = [a[0], a[1], a[0]];
    else if (c === 0x81) this.contrast = a[0];
    else if (c === 0xa8) this.multiplex = a[0];
    else if (c === 0xda) this.comPins = a[0];
    else if (c === 0x8d) this.pump = a[0];
    else if (c === 0xa0 || c === 0xa1) this.remap = c;
    else if (c === 0xc0 || c === 0xc8) this.scan = c;
    else if (c === 0xa6 || c === 0xa7) this.inverted = c === 0xa7;
    else if (c === 0xae || c === 0xaf) this.on = c === 0xaf;
  }
  read(): number {
    return 0xff;
  }
  dump(): string[] {
    const out = [
      `[ssd1306] on=${this.on} inverted=${this.inverted} remap=${hex2(this.remap)} scan=${hex2(this.scan)} mode=${this.mode} contrast=${hex2(this.contrast)} multiplex=${hex2(this.multiplex)} com=${hex2(this.comPins)} pump=${hex2(this.pump)}`,
    ];
    if (this.dumpRegion) {
      const [x0, y0, w, h] = this.dumpRegion;
      for (let y = y0; y < y0 + h; y++) {
        let line = "";
        for (let x = x0; x < x0 + w; x++) line += (this.ram[(y >> 3) * 128 + x] >> (y & 7)) & 1 ? "#" : ".";
        out.push(line);
      }
    }
    return out;
  }
}

/// An HD44780 character display behind a PCF8574 backpack ("kind": "hd44780",
/// "size": [columns, rows]; P0 = RS, P2 = E, P3 = backlight, P4..P7 = D4..D7).
/// It takes a nibble at every falling edge of E, starts in 8-bit mode as the
/// chip does after power-up, and keeps the display memory. The log ends with
/// the nibbles it got in 8-bit mode, the commands since, its state, the
/// custom characters that were defined and the text on each row (a custom
/// character 0..7 shows as a subscript digit).
class Hd44780 {
  addr: number;
  kind = "hd44780";
  cols: number;
  rows: number;
  port = 0xff;
  fourBit = false;
  hi = -1;
  ddram = new Uint8Array(0x80).fill(0x20);
  cgram = new Uint8Array(64);
  cgUsed = new Set<number>();
  ac = 0;
  cg = false;
  display = false;
  cursor = false;
  blink = false;
  twoLines = false;
  early: string[] = [];
  commands: string[] = [];
  constructor(spec: any) {
    this.addr = num(spec.addr);
    [this.cols, this.rows] = (spec.size || [16, 2]).map(num);
  }
  begin(_write: boolean) {}
  write(b: number) {
    const fell = (this.port & 0x04) !== 0 && (b & 0x04) === 0;
    const data = this.port >> 4;
    const rs = this.port & 1;
    this.port = b;
    if (!fell) return;
    if (!this.fourBit) {
      if (rs) {
        // a PCF8574 powers up with every pin high, E included: the first byte written
        // ends that "pulse" with RS high, which the chip takes as a character (cleared later)
        this.ddram[this.ac++] = (data << 4) | 0x0f;
        return;
      }
      this.early.push(data.toString(16).toUpperCase());
      if (data === 2) this.fourBit = true;
      return;
    }
    if (this.hi < 0) {
      this.hi = data;
      return;
    }
    const v = (this.hi << 4) | data;
    this.hi = -1;
    if (rs) {
      if (this.cg) {
        this.cgUsed.add((this.ac & 63) >> 3);
        this.cgram[this.ac & 63] = v;
        this.ac = (this.ac + 1) & 63;
      } else {
        this.ddram[this.ac] = v;
        this.ac++;
        if (this.ac === 0x28) this.ac = 0x40;
        else if (this.ac >= 0x68) this.ac = 0;
      }
      return;
    }
    this.commands.push(hex2(v));
    if (v === 0x01) {
      this.ddram.fill(0x20);
      this.ac = 0;
      this.cg = false;
    } else if (v >= 0x80) {
      this.ac = v & 0x7f;
      this.cg = false;
    } else if (v >= 0x40) {
      this.ac = v & 0x3f;
      this.cg = true;
    } else if (v >= 0x20) this.twoLines = (v & 0x08) !== 0;
    else if (v >= 0x08 && v < 0x10) [this.display, this.cursor, this.blink] = [(v & 4) !== 0, (v & 2) !== 0, (v & 1) !== 0];
    else if (v === 0x02 || v === 0x03) this.ac = 0;
  }
  read(): number {
    return this.port;
  }
  dump(): string[] {
    const out = [
      `[lcd] 8-bit nibbles: ${this.early.join(" ")}; commands: ${this.commands.join(" ")}`,
      `[lcd] 4-bit=${this.fourBit} two-lines=${this.twoLines} display=${this.display} cursor=${this.cursor} blink=${this.blink} backlight=${(this.port & 0x08) !== 0}`,
    ];
    for (const slot of [...this.cgUsed].sort())
      out.push(`[lcd] char ${slot}: ${[...this.cgram.slice(slot * 8, slot * 8 + 8)].map(hex2).join(" ")}`);
    for (let r = 0; r < this.rows; r++) {
      const base = (r & 1 ? 0x40 : 0) + (r >= 2 ? this.cols : 0);
      let line = "";
      for (let c = 0; c < this.cols; c++) {
        const v = this.ddram[base + c];
        line += v < 8 ? String.fromCharCode(0x2080 + v) : v >= 0x20 && v < 0x7f ? String.fromCharCode(v) : "?";
      }
      out.push(`[lcd] |${line}|`);
    }
    return out;
  }
}

/// The I2C bus as the two emulators see it: connect, write bytes, read bytes, stop.
export class I2cBus {
  slaves: (Slave | Ssd1306 | Hd44780)[];
  quiet: Set<number>;
  log: string[] = [];
  cur: Slave | Ssd1306 | Hd44780 | null = null;
  dir = "W";
  bytes: number[] = [];
  addr = 0;
  constructor(sc: Scenario) {
    this.slaves = (sc.i2c || []).map((s) => (s.kind === "ssd1306" ? new Ssd1306(s) : s.kind === "hd44780" ? new Hd44780(s) : new Slave(s)));
    // "log": false on a device keeps its transfers out of the log (a display's pixel data)
    this.quiet = new Set((sc.i2c || []).filter((s) => s.log === false).map((s) => num(s.addr)));
  }
  /// What the devices have to show at the end (a display's picture).
  pictures(): string[] {
    return this.slaves.flatMap((s) => (s instanceof Ssd1306 || s instanceof Hd44780 ? s.dump() : []));
  }
  flush() {
    if (this.cur && !this.quiet.has(this.addr) && (this.bytes.length || this.dir === "W")) this.log.push(`[i2c] ${this.dir} 0x${hex2(this.addr)}:${this.bytes.map((b) => " " + hex2(b)).join("")}`);
    this.bytes = [];
  }
  connect(addr: number, write: boolean): boolean {
    this.flush();
    this.cur = this.slaves.find((s) => s.addr === addr) || null;
    this.addr = addr;
    this.dir = write ? "W" : "R";
    if (!this.cur) this.log.push(`[i2c] NACK 0x${hex2(addr)}`);
    else this.cur.begin(write);
    return !!this.cur;
  }
  write(b: number): boolean {
    if (!this.cur) return false;
    this.bytes.push(b);
    this.cur.write(b);
    return true;
  }
  read(): number {
    const v = this.cur ? this.cur.read() : 0xff;
    this.bytes.push(v);
    return v;
  }
  stop() {
    this.flush();
    this.cur = null;
  }
}

/// What a device on plain pins needs from an emulator. Times are microseconds
/// of simulated time; `level` is what the firmware drives (null: the pin is an
/// input); `drive` sets what an input pin reads.
export interface Io {
  now(): number;
  at(us: number, fn: () => void): void;
  level(pin: number): boolean | null;
  drive(pin: number, high: boolean): void;
  onChange(pin: number, fn: () => void): void;
}

/// HC-SR04: a trigger pulse of at least 10 µs, then (after the 8-cycle burst,
/// about 460 µs) the echo pin is high for `echo_us`.
function hcsr04(spec: any, io: Io, log: string[]) {
  const trig = num(spec.trig), echo = num(spec.echo);
  let rose = -1;
  io.drive(echo, false);
  io.onChange(trig, () => {
    const l = io.level(trig);
    if (l === true) rose = io.now();
    else if (l === false && rose >= 0) {
      const width = io.now() - rose;
      rose = -1;
      log.push(`[hcsr04] trigger ${width >= 10 ? "ok" : "too short"} (${Math.round(width)} us)`);
      if (width < 10 || spec.echo_us == null) return;
      const t0 = io.now() + 460;
      io.at(t0, () => io.drive(echo, true));
      io.at(t0 + num(spec.echo_us), () => io.drive(echo, false));
    }
  });
}

/// DHT11 / DHT22: the host holds the line low (at least `start_ms`, 1 ms for a
/// DHT22 and 18 ms for a DHT11), releases it, and the sensor answers 80 µs
/// low, 80 µs high, then 40 bits: 50 µs low and 26 µs (0) or 70 µs (1) high.
function dht(spec: any, io: Io, log: string[]) {
  const pin = num(spec.pin);
  const bytes: number[] = (spec.bytes || []).map(num);
  const need = num(spec.start_ms ?? 1) * 1000;
  let fell = -1;
  let busy = false;
  io.drive(pin, true);
  io.onChange(pin, () => {
    if (busy) return;
    const l = io.level(pin);
    if (l === false) fell = io.now();
    else if (fell >= 0) {
      const held = io.now() - fell;
      fell = -1;
      if (held < need) {
        log.push(`[dht] start too short (${Math.round(held)} us)`);
        return;
      }
      log.push(`[dht] start ok (${Math.round(held)} us)`);
      busy = true;
      let t = io.now() + 30;
      const seg = (high: boolean, us: number) => {
        io.at(t, () => io.drive(pin, high));
        t += us;
      };
      seg(false, 80);
      seg(true, 80);
      for (const b of bytes)
        for (let i = 7; i >= 0; i--) {
          seg(false, 50);
          seg(true, (b >> i) & 1 ? 70 : 26);
        }
      seg(false, 50);
      io.at(t, () => {
        io.drive(pin, true);
        busy = false;
      });
    }
  });
}

/// DS18B20 on a 1-Wire bus: reset / presence, then the ROM command 0xCC (skip
/// ROM) and the function commands 0x44 (convert) and 0xBE (read the 9 bytes
/// of `scratchpad`). A slot starts when the host pulls the line low; the
/// device samples a write slot 30 µs later and holds a read 0 for 30 µs.
function ds18b20(spec: any, io: Io, log: string[]) {
  const pin = num(spec.pin);
  const pad: number[] = (spec.scratchpad || []).map(num);
  let fell = -1;
  let rx = 0, rxBits = 0;
  let tx: number[] = [], txBit = 0;
  let holding = false;
  let slotBusy = -1;
  io.drive(pin, true);
  const byteIn = (b: number) => {
    log.push(`[1wire] command ${hex2(b)}`);
    if (b === 0xbe) {
      tx = pad.slice();
      txBit = 0;
    }
  };
  io.onChange(pin, () => {
    const l = io.level(pin);
    const now = io.now();
    if (l === false) {
      fell = now;
      if (now < slotBusy) return;
      slotBusy = now + 55;
      if (txBit < tx.length * 8) {
        // a read slot: a 0 is held low for 30 µs from the falling edge
        const bit = (tx[txBit >> 3] >> (txBit & 7)) & 1;
        txBit++;
        if (!bit) {
          holding = true;
          io.drive(pin, false);
          io.at(now + 30, () => {
            holding = false;
            io.drive(pin, true);
          });
        }
        return;
      }
      // a write slot (or the start of a reset): sample 30 µs after the edge
      const edge = now;
      io.at(now + 30, () => {
        if (fell !== edge && io.level(pin) !== false) {
          // released and pulled low again within 30 µs: slots too short
          log.push("[1wire] slot shorter than 30 us");
        }
        const bit = io.level(pin) === false ? 0 : 1;
        io.at(edge + 70, () => {
          if (io.level(pin) === false && fell === edge) return; // still low: a reset, not a slot
          rx |= bit << rxBits;
          if (++rxBits === 8) {
            byteIn(rx);
            rx = 0;
            rxBits = 0;
          }
        });
      });
    } else if (fell >= 0 && !holding) {
      const low = now - fell;
      if (low >= 480) {
        log.push(`[1wire] reset (${Math.round(low)} us)`);
        rx = 0;
        rxBits = 0;
        tx = [];
        txBit = 0;
        slotBusy = now + 300;
        io.at(now + 30, () => io.drive(pin, false));
        io.at(now + 130, () => io.drive(pin, true));
      }
    }
  });
}

export function attachGpio(sc: Scenario, io: Io, log: string[]) {
  for (const spec of sc.gpio || []) {
    if (spec.kind === "hcsr04") hcsr04(spec, io, log);
    else if (spec.kind === "dht") dht(spec, io, log);
    else if (spec.kind === "ds18b20") ds18b20(spec, io, log);
    else throw new Error(`unknown gpio device '${spec.kind}'`);
  }
}

/// A timer wheel in simulated microseconds.
export class Timers {
  list: { at: number; fn: () => void }[] = [];
  add(at: number, fn: () => void) {
    this.list.push({ at, fn });
    this.list.sort((a, b) => a.at - b.at);
  }
  next(): number {
    return this.list.length ? this.list[0].at : Infinity;
  }
  run(now: number) {
    while (this.list.length && this.list[0].at <= now) this.list.shift()!.fn();
  }
}
