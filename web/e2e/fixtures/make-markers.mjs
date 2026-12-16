// Generates a marker WAV for the real mouth-to-ear latency run.
//
// A 120 ms 1 kHz burst every 15 s, silence in between, mono 48 kHz 16-bit.
// Chrome loops the file as its fake microphone (`--use-file-for-fake-audio-
// capture`, wired through OPENROOM_AUDIO_FILE in playwright.config.ts), so the
// receiver's speaker carries a train of markers whose period is known exactly.
// The run's analyzer finds each marker onset in a capture of the sink monitor
// and prints `onset - k*15s`; its drift over the window is the number the M2
// listening defect moved. See web/e2e/audio-latency.spec.ts.
//
//   node make-markers.mjs [out.wav] [seconds] [period]
//
// The default 660 s is a multiple of the 15 s period, so the loop point lands
// in silence and one pass spans a 600 s run. The file is ~63 MB — generated,
// never committed (the repo holds the generator, not the audio).
import { writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const RATE = 48_000;
const BURST = 0.12;
const FREQ = 1000;
const AMPLITUDE = 0.5; // of full scale: a clean marker with headroom

const out = process.argv[2] ?? join(tmpdir(), "zr-markers.wav");
const seconds = Number(process.argv[3] ?? "660");
const period = Number(process.argv[4] ?? "15");

if (seconds <= 0 || period <= 0 || period <= BURST) {
  throw new Error(`bad seconds/period: ${seconds}/${period}`);
}
if (Math.abs(seconds / period - Math.round(seconds / period)) > 1e-9) {
  throw new Error(`seconds (${seconds}) must be a whole number of periods (${period})`);
}

const frames = Math.round(RATE * seconds);
const pcm = Buffer.alloc(frames * 2);
let markers = 0;
for (let t = 0; t + BURST < seconds; t += period) {
  markers++;
  const start = Math.round(t * RATE);
  const end = Math.round((t + BURST) * RATE);
  for (let i = 0; i < end - start; i++) {
    const v = Math.sin((2 * Math.PI * FREQ * i) / RATE) * AMPLITUDE * 32767;
    pcm.writeInt16LE(Math.round(v), (start + i) * 2);
  }
}

const header = Buffer.alloc(44);
header.write("RIFF", 0);
header.writeUInt32LE(36 + pcm.length, 4);
header.write("WAVE", 8);
header.write("fmt ", 12);
header.writeUInt32LE(16, 16);
header.writeUInt16LE(1, 20);
header.writeUInt16LE(1, 22);
header.writeUInt32LE(RATE, 24);
header.writeUInt32LE(RATE * 2, 28);
header.writeUInt16LE(2, 32);
header.writeUInt16LE(16, 34);
header.write("data", 36);
header.writeUInt32LE(pcm.length, 40);

writeFileSync(out, Buffer.concat([header, pcm]));
console.log(
  `${out}: ${seconds}s, ${markers} markers of ${BURST * 1000}ms every ${period}s, ` +
    `${FREQ}Hz mono ${RATE}Hz, ${pcm.length + 44} bytes`,
);
