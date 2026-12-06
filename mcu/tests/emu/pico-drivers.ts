// Runs a Raspberry Pi Pico firmware (.bin, built with --console uart) in
// rp2040js with the simulated devices of a scenario (see devices.ts) on its
// I2C units and pins, and prints the console output, then the bus log.
//   bun pico-drivers.ts <file.bin> <seconds> [scenario.json] [until]
// It stops after <seconds> of simulated time, or as soon as the firmware has
// printed a line that is exactly <until> (so a test need not idle to its end).
// Pin numbers in the scenario are GPIO numbers. Both I2C units see the same
// simulated bus. The second-stage bootloader is skipped, as in pico.ts.
import { Simulator, GPIOPinState } from "rp2040js";
import { readFileSync } from "node:fs";
import { I2cBus, Timers, attachGpio, type Io, type Scenario } from "./devices";

const [file, secs, scenarioFile, until] = process.argv.slice(2);
const sc: Scenario = scenarioFile && scenarioFile !== "-" ? JSON.parse(readFileSync(scenarioFile, "utf8")) : {};
const sim = new Simulator();
const clock = sim.clock;
const mcu = sim.rp2040;
mcu.logger = { debug() {}, info() {}, warn() {}, error() {} } as any;
const bin = readFileSync(file);
mcu.flash.set(bin, 0);
let out = "";
let finished = false;
mcu.uart[0].onByte = (b) => {
  out += String.fromCharCode(b);
  if (until && b === 10 && out.endsWith(until + "\r\n") && (out.length === until.length + 2 || out[out.length - until.length - 3] === "\n")) finished = true;
};

const bus = new I2cBus(sc);
for (const i2c of mcu.i2c) {
  i2c.onStart = () => i2c.completeStart();
  i2c.onConnect = (addr, mode) => i2c.completeConnect(bus.connect(addr, mode === 0));
  i2c.onWriteByte = (v) => i2c.completeWrite(bus.write(v));
  i2c.onReadByte = () => i2c.completeRead(bus.read());
  i2c.onStop = () => {
    bus.stop();
    i2c.completeStop();
  };
}

let now = 0; // nanoseconds
const timers = new Timers();
const log: string[] = [];
const io: Io = {
  now: () => now / 1000,
  at: (us, fn) => timers.add(us, fn),
  level: (pin) => {
    const s = mcu.gpio[pin].value;
    return s === GPIOPinState.Low ? false : s === GPIOPinState.High ? true : null;
  },
  drive: (pin, high) => mcu.gpio[pin].setInputValue(high),
  onChange: (pin, fn) => {
    mcu.gpio[pin].addListener(() => fn());
  },
};
attachGpio(sc, io, log);

const view = new DataView(bin.buffer, bin.byteOffset, bin.byteLength);
mcu.core.VTOR = 0x10000100;
mcu.core.SP = view.getUint32(0x100, true);
mcu.core.PC = view.getUint32(0x104, true) & ~1;

const cycleNanos = 1e9 / 125e6;
const end = +secs * 1e9;
while (now < end && !finished) {
  timers.run(now / 1000);
  let dt: number;
  if (mcu.core.waiting) {
    dt = Math.max(clock.nanosToNextAlarm, cycleNanos);
    dt = Math.min(dt, Math.max(timers.next() * 1000 - now, cycleNanos), 1e6);
  } else {
    dt = mcu.core.executeInstruction() * cycleNanos;
  }
  clock.tick(dt);
  now += dt;
}
process.stdout.write(out);
if (sc.log) for (const l of [...bus.log, ...bus.pictures(), ...log]) console.log(l);
console.log(`[emulator] ${(now / 1e9).toFixed(2)} s simulated`);
