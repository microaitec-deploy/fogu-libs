// Runs a Raspberry Pi Pico firmware (.bin, console on UART0) in rp2040js and
// presses the button on a GPIO.
//   bun pico.ts <file.bin> <seconds> <gpio> <events>
// events: "t_ms:level,…" — the level of the pin (pull-up: 1 released, 0 pressed).
// The second-stage bootloader is skipped: execution starts at the vector table
// (flash + 0x100), as the boot ROM would leave it.
import { Simulator, GPIOPinState } from "rp2040js";
import { readFileSync } from "node:fs";

const [file, secs, pinArg, evs] = process.argv.slice(2);
const sim = new Simulator();
const clock = sim.clock;
const mcu = sim.rp2040;
mcu.logger = { debug() {}, info() {}, warn() {}, error() {} } as any;
const bin = readFileSync(file);
mcu.flash.set(bin, 0);
let out = "";
mcu.uart[0].onByte = (b) => {
  out += String.fromCharCode(b);
};
const pin = +(pinArg || 15);
mcu.gpio[pin].setInputValue(true);
let led = false;
let toggles = 0;
mcu.gpio[25].addListener((state) => {
  const on = state === GPIOPinState.High;
  if (on !== led) {
    led = on;
    toggles++;
  }
});

const view = new DataView(bin.buffer, bin.byteOffset, bin.byteLength);
mcu.core.VTOR = 0x10000100;
mcu.core.SP = view.getUint32(0x100, true);
mcu.core.PC = view.getUint32(0x104, true) & ~1;

const events = (evs || "")
  .split(",")
  .filter(Boolean)
  .map((e) => {
    const [t, l] = e.split(":");
    return { at: +t * 1e6, level: l === "1" };
  });
const cycleNanos = 1e9 / 125e6;
const end = +secs * 1e9;
let now = 0;
let next = 0;
while (now < end) {
  while (next < events.length && now >= events[next].at) {
    mcu.gpio[pin].setInputValue(events[next].level);
    next++;
  }
  let dt: number;
  if (mcu.core.waiting) {
    dt = Math.max(clock.nanosToNextAlarm, cycleNanos);
    if (next < events.length) dt = Math.min(dt, Math.max(events[next].at - now, cycleNanos));
    dt = Math.min(dt, 1e6);
  } else {
    dt = mcu.core.executeInstruction() * cycleNanos;
  }
  clock.tick(dt);
  now += dt;
}
process.stdout.write(out);
console.log(`[emulator] ${(now / 1e9).toFixed(2)} s simulated, LED toggled ${toggles} time(s)`);
