// Runs an Arduino Uno firmware (.hex) in avr8js and presses the button on D2.
//   bun uno.ts <file.hex> <seconds> <events>
// events: "t_ms:level,t_ms:level,…" — the level of D2 (the button is wired to
// GND with a pull-up: 1 = released, 0 = pressed).
import { CPU, avrInstruction, AVRIOPort, portBConfig, portCConfig, portDConfig, AVRTimer, timer0Config, timer1Config, timer2Config, AVRUSART, usart0Config, PinState } from "avr8js";
import { readFileSync } from "node:fs";

const [file, secs, evs] = process.argv.slice(2);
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
new AVRIOPort(cpu, portCConfig);
const portD = new AVRIOPort(cpu, portDConfig);
new AVRTimer(cpu, timer0Config);
new AVRTimer(cpu, timer1Config);
new AVRTimer(cpu, timer2Config);
const usart = new AVRUSART(cpu, usart0Config, 16e6);
let out = "";
usart.onByteTransmit = (b) => {
  out += String.fromCharCode(b);
};
let led = 0;
let toggles = 0;
portB.addListener(() => {
  const s = portB.pinState(5) === PinState.High ? 1 : 0;
  if (s !== led) {
    led = s;
    toggles++;
  }
});

const events = (evs || "")
  .split(",")
  .filter(Boolean)
  .map((e) => {
    const [t, l] = e.split(":");
    return { at: Math.round(+t * 16000), level: l === "1" };
  });
portD.setPin(2, true);
const end = +secs * 16e6;
let next = 0;
while (cpu.cycles < end) {
  while (next < events.length && cpu.cycles >= events[next].at) {
    portD.setPin(2, events[next].level);
    next++;
  }
  avrInstruction(cpu);
  cpu.tick();
}
process.stdout.write(out);
console.log(`[emulator] ${(cpu.cycles / 16e6).toFixed(2)} s simulated, LED toggled ${toggles} time(s)`);
