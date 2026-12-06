// Runs an Arduino Uno firmware (.hex) in avr8js with the simulated devices of
// a scenario (see devices.ts) on its TWI unit (A4 / A5) and pins, and prints
// the console output, then the bus log.
//   bun uno-drivers.ts <file.hex> <seconds> [scenario.json] [until]
// It stops after <seconds> of simulated time, or as soon as the firmware has
// printed a line that is exactly <until> (so a test need not idle to its end).
// Pin numbers in the scenario are Arduino numbers: 0..13 = D0..D13, 14..19 = A0..A5.
// avr8js counts the cycles of every instruction, so pulse widths and the time
// the firmware takes between two pin operations are those of a real 16 MHz chip.
import { CPU, avrInstruction, AVRIOPort, portBConfig, portCConfig, portDConfig, AVRTimer, timer0Config, timer1Config, timer2Config, AVRUSART, usart0Config, AVRTWI, twiConfig, PinState } from "avr8js";
import { readFileSync } from "node:fs";
import { I2cBus, Timers, attachGpio, type Io, type Scenario } from "./devices";

const [file, secs, scenarioFile, until] = process.argv.slice(2);
const sc: Scenario = scenarioFile && scenarioFile !== "-" ? JSON.parse(readFileSync(scenarioFile, "utf8")) : {};
const flash = new Uint8Array(0x8000);
for (const line of readFileSync(file, "utf8").split(/\r?\n/)) {
  if (line[0] !== ":") continue;
  const n = parseInt(line.substr(1, 2), 16);
  const addr = parseInt(line.substr(3, 4), 16);
  const type = parseInt(line.substr(7, 2), 16);
  if (type === 0) for (let i = 0; i < n; i++) flash[addr + i] = parseInt(line.substr(9 + 2 * i, 2), 16);
}
const cpu = new CPU(new Uint16Array(flash.buffer));
const portB = new AVRIOPort(cpu, portBConfig);
const portC = new AVRIOPort(cpu, portCConfig);
const portD = new AVRIOPort(cpu, portDConfig);
new AVRTimer(cpu, timer0Config);
new AVRTimer(cpu, timer1Config);
new AVRTimer(cpu, timer2Config);
const usart = new AVRUSART(cpu, usart0Config, 16e6);
let out = "";
let finished = false;
usart.onByteTransmit = (b) => {
  out += String.fromCharCode(b);
  if (until && b === 10 && out.endsWith(until + "\r\n") && (out.length === until.length + 2 || out[out.length - until.length - 3] === "\n")) finished = true;
};

const bus = new I2cBus(sc);
const twi = new AVRTWI(cpu, twiConfig, 16e6);
twi.eventHandler = {
  start: () => twi.completeStart(),
  stop: () => {
    bus.stop();
    twi.completeStop();
  },
  connectToSlave: (addr, write) => twi.completeConnect(bus.connect(addr, write)),
  writeByte: (v) => twi.completeWrite(bus.write(v)),
  readByte: () => twi.completeRead(bus.read()),
};

const portOf = (pin: number): [AVRIOPort, number] => (pin < 8 ? [portD, pin] : pin < 14 ? [portB, pin - 8] : [portC, pin - 14]);
const us = () => cpu.cycles / 16;
const timers = new Timers();
const log: string[] = [];
const io: Io = {
  now: us,
  at: (t, fn) => timers.add(t, fn),
  level: (pin) => {
    const [port, bit] = portOf(pin);
    const s = port.pinState(bit);
    return s === PinState.Low ? false : s === PinState.High ? true : null;
  },
  drive: (pin, high) => {
    const [port, bit] = portOf(pin);
    port.setPin(bit, high);
  },
  onChange: (pin, fn) => {
    const [port, bit] = portOf(pin);
    let last = port.pinState(bit);
    port.addListener(() => {
      const s = port.pinState(bit);
      if (s !== last) {
        last = s;
        fn();
      }
    });
  },
};
attachGpio(sc, io, log);

const end = +secs * 16e6;
while (cpu.cycles < end && !finished) {
  if (timers.next() <= us()) timers.run(us());
  avrInstruction(cpu);
  cpu.tick();
}
process.stdout.write(out);
if (sc.log) for (const l of [...bus.log, ...bus.pictures(), ...log]) console.log(l);
console.log(`[emulator] ${(cpu.cycles / 16e6).toFixed(2)} s simulated`);
