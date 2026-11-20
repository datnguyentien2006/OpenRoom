// Generates the media fixtures the client-load harness replays into a real
// browser: two H.264 simulcast layers, a high-entropy H.264 worst case, and one
// Opus track.
//
// Why a fixture at all: the load generator's synthetic frames are random bytes
// inside a well-formed NAL. An SFU forwards them happily, but a browser cannot
// decode one, so a browser-side CPU measurement against synthetic publishers
// would measure nothing. These clips are encoded by Chrome's own WebCodecs
// (the same implementation the receiving page uses to decode), so "the tile
// shows a picture" is a real decode and the cost of decoding it is real.
//
// Each layer is written as an Annex-B byte stream plus a JSON index of access
// units, so the Rust side never has to parse NALs to find frame boundaries.
//
//   node e2e/fixtures/make-video.mjs      (cwd = web/)
//
// Reproducible in content, not byte-for-byte. The canvas pattern is a function
// of the frame number and the encoder settings are pinned, so every run encodes
// the same pictures; the bytes a given Chrome build emits are stable across runs
// on that build, but not across builds. Treat the clips as equivalent, not
// identical — a re-run on a new Chrome replaces them with equivalents.
import { chromium } from "@playwright/test";
import { mkdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const OUT = join(HERE, "..", "..", "..", "spikes", "s6-load", "assets");
const FPS = 30;
const FRAMES = 60; // two seconds: long enough for two GOPs

const LAYERS = [
  { name: "video-q", width: 320, height: 180, bitrate: 250_000 },
  { name: "video-h", width: 640, height: 360, bitrate: 700_000 },
  // The high-entropy worst case: full-frame noise plus a moving bar, at the high
  // layer's size. The two gradient layers above are what an encoder compresses
  // to almost nothing, so they understate decode cost; this one spends the bits
  // (Chrome's encoder, a 3 Mbit/s cap) and is what a screen-share or heavy motion
  // looks like to the decoder.
  { name: "video-he", width: 640, height: 360, bitrate: 3_000_000, entropy: true },
];

/** Encode one clip in the page, return access units as base64 + metadata. */
async function encodeVideo(page, { width, height, bitrate, entropy }) {
  return page.evaluate(
    async ({ width, height, bitrate, fps, frames, entropy }) => {
      const b64 = (bytes) => {
        let s = "";
        for (let i = 0; i < bytes.length; i += 8192) {
          s += String.fromCharCode(...bytes.subarray(i, i + 8192));
        }
        return btoa(s);
      };
      // A seeded PRNG, so the noise is the same on every run and two runs of the
      // harness compare like for like.
      let seed = 0x1234567;
      const rand = () => {
        seed |= 0;
        seed = (seed + 0x6d2b79f5) | 0;
        let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
        t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
        return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
      };
      const canvas = new OffscreenCanvas(width, height);
      const ctx = canvas.getContext("2d");
      const chunks = [];
      let error = null;
      const encoder = new VideoEncoder({
        output: (chunk, meta) => {
          const bytes = new Uint8Array(chunk.byteLength);
          chunk.copyTo(bytes);
          chunks.push({ type: chunk.type, data: b64(bytes) });
        },
        error: (e) => {
          error = String(e);
        },
      });
      encoder.configure({
        codec: "avc1.42E01E",
        width,
        height,
        bitrate,
        framerate: fps,
        latencyMode: "quality",
        avc: { format: "annexb" },
      });
      const noise = entropy ? ctx.createImageData(width, height) : null;
      for (let i = 0; i < frames; i++) {
        if (noise) {
          // Full-frame noise: incompressible residual in every macroblock, which
          // is the decoder worst case the low-complexity fixture cannot show.
          const d = noise.data;
          for (let p = 0; p < d.length; p += 4) {
            d[p] = (rand() * 256) | 0;
            d[p + 1] = (rand() * 256) | 0;
            d[p + 2] = (rand() * 256) | 0;
            d[p + 3] = 255;
          }
          ctx.putImageData(noise, 0, 0);
          ctx.fillStyle = "#fff";
          ctx.fillRect((i * 3) % width, height - height / 6, width / 8, height / 6);
        } else {
          // A moving gradient plus a counter bar: enough motion that the
          // encoder emits real inter frames rather than a frozen picture.
          const t = i / fps;
          const g = ctx.createLinearGradient(0, 0, width, height);
          g.addColorStop(0, `hsl(${(i * 7) % 360} 70% 45%)`);
          g.addColorStop(1, `hsl(${(i * 7 + 120) % 360} 70% 25%)`);
          ctx.fillStyle = g;
          ctx.fillRect(0, 0, width, height);
          ctx.fillStyle = "#fff";
          ctx.fillRect((i * 3) % width, height - height / 6, width / 8, height / 6);
          ctx.font = `${Math.round(height / 8)}px sans-serif`;
          ctx.fillText(`${t.toFixed(2)}s`, 8, height / 8 + 4);
        }
        const frame = new VideoFrame(canvas, {
          timestamp: Math.round((i * 1e6) / fps),
          duration: Math.round(1e6 / fps),
        });
        encoder.encode(frame, { keyFrame: i % 30 === 0 });
        frame.close();
      }
      await encoder.flush();
      encoder.close();
      if (error) throw new Error(error);
      return chunks;
    },
    { width, height, bitrate, fps: FPS, frames: FRAMES, entropy: entropy ?? false },
  );
}

/** Encode the audio track: a quiet 440 Hz tone, one Opus packet per chunk. */
async function encodeAudio(page) {
  return page.evaluate(async () => {
    const rate = 48_000;
    const channels = 1;
    const seconds = 2;
    const packets = [];
    let error = null;
    const b64 = (bytes) => {
      let s = "";
      for (let i = 0; i < bytes.length; i += 8192) {
        s += String.fromCharCode(...bytes.subarray(i, i + 8192));
      }
      return btoa(s);
    };
    const encoder = new AudioEncoder({
      output: (chunk) => {
        const bytes = new Uint8Array(chunk.byteLength);
        chunk.copyTo(bytes);
        packets.push({ data: b64(bytes), timestamp: chunk.timestamp });
      },
      error: (e) => {
        error = String(e);
      },
    });
    encoder.configure({ codec: "opus", sampleRate: rate, numberOfChannels: channels, bitrate: 32_000 });
    const samplesPerChunk = rate / 50; // 20 ms
    const total = rate * seconds;
    for (let start = 0; start < total; start += samplesPerChunk) {
      const pcm = new Float32Array(samplesPerChunk);
      for (let i = 0; i < samplesPerChunk; i++) {
        pcm[i] = 0.2 * Math.sin((2 * Math.PI * 440 * (start + i)) / rate);
      }
      const data = new AudioData({
        format: "f32-planar",
        sampleRate: rate,
        numberOfFrames: samplesPerChunk,
        numberOfChannels: channels,
        timestamp: Math.round((start * 1e6) / rate),
        data: pcm,
      });
      encoder.encode(data);
      data.close();
    }
    await encoder.flush();
    encoder.close();
    if (error) throw new Error(error);
    return packets;
  });
}

function writeIndexed(dir, base, ext, parts, frameOf) {
  const pieces = [];
  const frames = [];
  let offset = 0;
  for (const part of parts) {
    const bytes = Buffer.from(part.data, "base64");
    pieces.push(bytes);
    frames.push({ ...frameOf(part), offset, size: bytes.length });
    offset += bytes.length;
  }
  writeFileSync(join(dir, `${base}${ext}`), Buffer.concat(pieces));
  return frames;
}

const browser = await chromium.launch({ channel: "chrome", headless: true });
try {
  const page = await browser.newPage();
  // WebCodecs is gated on a secure context; `about:blank` is not one, but a
  // `file://` document is. A throwaway page is enough for an encoder.
  const scratch = join(tmpdir(), `zr-make-video-${process.pid}.html`);
  writeFileSync(scratch, "<!doctype html><meta charset=utf-8><title>encoder</title>");
  await page.goto(`file:///${scratch.replaceAll("\\", "/")}`);
  mkdirSync(OUT, { recursive: true });

  for (const layer of LAYERS) {
    const chunks = await encodeVideo(page, layer);
    const frames = writeIndexed(OUT, layer.name, ".h264", chunks, (c) => ({ key: c.type === "key" }));
    // Annex-B writes: every chunk carries its own start code and, on a key
    // frame, the SPS/PPS the decoder needs to start there.
    writeFileSync(
      join(OUT, `${layer.name}.json`),
      JSON.stringify(
        {
          stream: `${layer.name}.h264`,
          width: layer.width,
          height: layer.height,
          fps: FPS,
          frames,
        },
        null,
        2,
      ),
    );
    const bytes = frames.reduce((n, f) => n + f.size, 0);
    console.log(
      `${layer.name}: ${layer.width}x${layer.height} ${FPS}fps, ${frames.length} access units, ` +
        `${(bytes / 1024).toFixed(1)} KB, ${frames.filter((f) => f.key).length} key`,
    );
  }

  const packets = await encodeAudio(page);
  const audio = writeIndexed(OUT, "audio", ".opus", packets, () => ({}));
  writeFileSync(
    join(OUT, "audio.json"),
    JSON.stringify({ stream: "audio.opus", rate: 48_000, channels: 1, frames: audio }, null, 2),
  );
  console.log(`audio: opus 48kHz mono, ${audio.length} packets of 20 ms`);
} finally {
  await browser.close();
}