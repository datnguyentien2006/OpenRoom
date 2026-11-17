// Generates fixtures/tone.wav — the known audio signal the fake capture device
// plays (Chrome's --use-file-for-fake-audio-capture loops the file).
//
// A pure 440 Hz sine at 48 kHz mono/16-bit. Deterministic on purpose: the audio
// gate's verdict is "the receiver decoded real audio", and a known tone keeps
// the WAV in the repo tiny (192 KB) and regenerable with `node make-tone.mjs`.
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const RATE = 48_000;
const SECONDS = 2;
const FREQ = 440;
const AMPLITUDE = 0.6; // of full scale: loud enough for a real energy reading

const frames = RATE * SECONDS;
const pcm = Buffer.alloc(frames * 2);
for (let i = 0; i < frames; i++) {
  const v = Math.sin((2 * Math.PI * FREQ * i) / RATE) * AMPLITUDE * 32767;
  pcm.writeInt16LE(Math.round(v), i * 2);
}

const header = Buffer.alloc(44);
header.write("RIFF", 0);
header.writeUInt32LE(36 + pcm.length, 4);
header.write("WAVE", 8);
header.write("fmt ", 12);
header.writeUInt32LE(16, 16); // fmt chunk size
header.writeUInt16LE(1, 20); // PCM
header.writeUInt16LE(1, 22); // mono
header.writeUInt32LE(RATE, 24);
header.writeUInt32LE(RATE * 2, 28); // byte rate
header.writeUInt16LE(2, 32); // block align
header.writeUInt16LE(16, 34); // bits per sample
header.write("data", 36);
header.writeUInt32LE(pcm.length, 40);

const out = join(dirname(fileURLToPath(import.meta.url)), "tone.wav");
writeFileSync(out, Buffer.concat([header, pcm]));
console.log(`${out}: ${SECONDS}s ${FREQ}Hz mono ${RATE}Hz, ${pcm.length + 44} bytes`);
