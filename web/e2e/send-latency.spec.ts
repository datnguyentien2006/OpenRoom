// The send path, measured hop by hop: native WSLg microphone -> app -> SFU ->
// Chrome, with each hop timed on the side that owns it.
//
// The ear round heard 600–800 ms mouth-to-Chrome-ear on `a792265`. This is the
// instrument that splits that into hops a report can quote instead of guessing
// which leg it is:
//
//   (i)   WSLg/RDP capture leg      — Windows mic -> RDPSource: not reachable
//                                     from inside WSL, named as the floor
//                                     (`pactl` reports the source's own
//                                     configured latency, 10 ms here)
//   (ii)  cpal capture callback+ring — `period_ms`, `capture_queue_ms_avg/max`
//                                     from the client's own `audio send` line
//   (iii) Opus framing + encode     — `frame_age_ms_avg/max` (oldest sample to
//                                     write) and `encode_us_avg`, same line
//   (iv)  str0m SFU forwarding      — `openroomd`'s `sfu audio residence` line
//   (v)   Chrome jitter/playout     — `jitterBufferDelay /
//                                     jitterBufferEmittedCount` from the
//                                     receiver's own `inbound-rtp`
//
// Hops (ii)+(iii) are ours and the knobs are `OPENROOM_CAPTURE_PERIOD_MS` (pin the
// ALSA capture buffer) and `PULSE_LATENCY_MSEC`. Hops (iv) and (v) are reported,
// not tuned, because they belong to the SFU and to Chrome. The Windows mic ->
// WSLg-RDP leg (i) and Chrome -> Windows speaker are not reachable from inside
// WSL; the receipt names them as the unmeasured floor and the operator's ear
// re-test is the acceptance on top of the sum.
//
// Opt-in (`OPENROOM_SEND_LATENCY=1`, `scripts/e2e.ps1 -SendLatency`), ~90 s per run:
//   $env:OPENROOM_SEND_LATENCY_LABEL='before'; $env:OPENROOM_CAPTURE_PERIOD_MS='0'
//   .\scripts\e2e.ps1 -SendLatency
//   Remove-Item Env:\OPENROOM_CAPTURE_PERIOD_MS
//   $env:OPENROOM_SEND_LATENCY_LABEL='after'
//   .\scripts\e2e.ps1 -SendLatency
//
// (`OPENROOM_CAPTURE_PERIOD_MS` unset uses the shipped 10 ms default; 0 restores the
// legacy `BufferSize::Default` the "before" receipt pins.)
//
// It publishes from the real `openroom-desktop` (built `--features audio-device`)
// through the real WSLg default source, i.e. the same leg the ear round heard.
// It does not redirect the source: the point is to measure the shipped path.
//
// `OPENROOM_CLIENT_OS=native` swaps that client for the Windows build
// (`OPENROOM_DESKTOP_EXE`, default the MSVC release under `target\`), so the identical
// hop table measures WASAPI -> app -> SFU -> Chrome — the leg the Windows-native
// ear round heard. Hop (i) is then the capture probe's receipt rather than
// `pactl`, and the process sample is `n/a` (Windows has no `/proc`).

import { test, expect } from "@playwright/test";
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, openSync, readFileSync, writeFileSync } from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import * as h from "./helpers";

const DISTRO = process.env.OPENROOM_WSL_DISTRO ?? "Ubuntu-24.04";
const CLIENT =
  process.env.OPENROOM_DESKTOP_BIN ?? "/home/usertiendat/openroom-target/release/openroom-desktop";
const WINDOW_S = Number(process.env.OPENROOM_SEND_LATENCY_WINDOW ?? "78");
const LABEL = process.env.OPENROOM_SEND_LATENCY_LABEL ?? "run";
const ROOT_WIN = path.resolve(process.cwd(), "..");
const OUTDIR = process.env.OPENROOM_SEND_LATENCY_OUT ?? path.join(ROOT_WIN, "docs", "perf", "raw");
const CLIENT_LOG = `/tmp/openroom-send-latency-${LABEL}.log`;
const ROOT_WSL = process.env.OPENROOM_REPO_WSL ?? toWsl(ROOT_WIN);

// `OPENROOM_CLIENT_OS=native` publishes from the Windows build instead of the WSLg
// one. That is the leg the native bring-up's ear round heard (WASAPI capture on
// this host, Chrome playing it back), and it is the only way to measure the
// Windows client end to end: the WSL branch's client never touches WASAPI.
// The log is a Windows file then, and `/proc` does not exist, so the process
// sample is reported as n/a rather than invented.
const NATIVE_CLIENT = process.env.OPENROOM_CLIENT_OS === "native";
const NATIVE_BIN =
  process.env.OPENROOM_DESKTOP_EXE ??
  path.join(ROOT_WIN, "target", "x86_64-pc-windows-msvc", "release", "openroom-desktop.exe");
const NATIVE_LOG = path.join(os.tmpdir(), `openroom-send-latency-${LABEL}-client.log`);

function toWsl(p: string): string {
  const q = p.replace(/\\/g, "/");
  const m = /^([A-Za-z]):\/(.*)$/.exec(q);
  return m ? `/mnt/${m[1].toLowerCase()}/${m[2]}` : q;
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

function wsl(cmd: string, timeout = 120_000): { code: number | null; out: string } {
  const r = spawnSync("wsl", ["-d", DISTRO, "--", "bash", "-lc", cmd], {
    encoding: "utf8",
    timeout,
  });
  return { code: r.status, out: `${r.stdout ?? ""}${r.stderr ?? ""}` };
}

/**
 * The native client's log lines that match one of the patterns: all of them, or
 * the last `last` when it is positive (the `tail -1` the WSL branch uses).
 */
function nativeLines(patterns: RegExp[], last = 0): string {
  let text = "";
  try {
    text = readFileSync(NATIVE_LOG, "utf8");
  } catch {
    return "";
  }
  const hits = text.split(/\r?\n/).filter((line) => patterns.some((re) => re.test(line)));
  return (last > 0 ? hits.slice(-last) : hits).join("\n").trim();
}

/** The measurement knobs, as `KEY='value'` prefixes for the client's command. */
function clientEnv(): string {
  const parts: string[] = [];
  // `OPENROOM_CAMERA`/`OPENROOM_VIDEO` join the knobs so a run can put video simulcast under
  // the same audio measurement: with `OPENROOM_CAMERA=synthetic` the client publishes
  // both planes, and the receipt then proves audio does not regress under video.
  for (const key of [
    "OPENROOM_CAPTURE_PERIOD_MS",
    "PULSE_LATENCY_MSEC",
    "OPENROOM_OPUS_FRAME_MS",
    "OPENROOM_CAMERA",
    "OPENROOM_VIDEO",
  ]) {
    const value = process.env[key];
    if (value) parts.push(`${key}='${value}'`);
  }
  return parts.length ? parts.join(" ") + " " : "";
}

/** `clientEnv()` as `KEY: value` pairs, for a natively spawned client's environment. */
function clientEnvPairs(): Record<string, string> {
  const out: Record<string, string> = {};
  for (const key of [
    "OPENROOM_CAPTURE_PERIOD_MS",
    "PULSE_LATENCY_MSEC",
    "OPENROOM_OPUS_FRAME_MS",
    "OPENROOM_CAMERA",
    "OPENROOM_VIDEO",
  ]) {
    const value = process.env[key];
    if (value) out[key] = value;
  }
  return out;
}

/** The client process's CPU ticks (utime+stime) and RSS, read from /proc. */
function procStats(): { ticks: number; rssKb: number } {
  const pid = wsl(`pgrep -f 'release/openroom-desktop' | head -1`).out.trim();
  if (!pid) return { ticks: Number.NaN, rssKb: Number.NaN };
  const stat = wsl(`cat /proc/${pid}/stat 2>/dev/null`).out.trim();
  const status = wsl(`grep VmRSS /proc/${pid}/status 2>/dev/null`).out.trim();
  // Fields after the `(comm)` token: state is index 0, so utime/stime are 11/12.
  const rest = stat.slice(stat.lastIndexOf(")") + 1).trim().split(/\s+/);
  const ticks = Number(rest[11]) + Number(rest[12]);
  const rssKb = Number(/VmRSS:\s+(\d+)/.exec(status)?.[1] ?? Number.NaN);
  return { ticks, rssKb };
}

type Playout = {
  delay: number;
  emitted: number;
  concealed: number;
  silentConcealed: number;
  concealmentEvents: number;
  packetsLost: number;
  inserted: number;
  removed: number;
};
async function inbound(page: import("@playwright/test").Page): Promise<Playout> {
  const a = await h.audioStats(page);
  const sum = (f: (x: (typeof a.inbound)[number]) => number) =>
    a.inbound.reduce((n, x) => n + f(x), 0);
  return {
    delay: sum((x) => x.jitterBufferDelay),
    emitted: sum((x) => x.jitterBufferEmittedCount),
    // The crackle evidence, on the side that hears it: samples the jitter
    // buffer fabricated to cover a gap, how many of those were silence, the
    // number of gaps, packets never received, and the playout-rate corrections
    // (speed-ups / slow-downs) that are audible without any loss at all.
    concealed: sum((x) => x.concealedSamples),
    silentConcealed: sum((x) => x.silentConcealedSamples),
    concealmentEvents: sum((x) => x.concealmentEvents),
    packetsLost: sum((x) => x.packetsLost),
    inserted: sum((x) => x.insertedSamplesForDeceleration),
    removed: sum((x) => x.removedSamplesForAcceleration),
  };
}

test("the send path's hops: capture queue, frame age, SFU residence and Chrome playout", async ({
  browser,
}) => {
  test.skip(
    !process.env.OPENROOM_SEND_LATENCY,
    "opt-in send-path measurement (set OPENROOM_SEND_LATENCY=1); ~90 s with the desktop client (OPENROOM_CLIENT_OS=native for the Windows build)",
  );
  test.setTimeout((WINDOW_S + 180) * 1000);

  const ctx = await browser.newContext();
  const alice = await ctx.newPage();
  const name = `SendLat${Date.now().toString(36)}`;
  let native: ReturnType<typeof spawn> | undefined;

  try {
    await h.signIn(alice, `e2esendlat${Date.now().toString(36)}`);
    const room = await h.createRoom(alice);
    console.log(
      `room ${room}; publishing from ${NATIVE_CLIENT ? NATIVE_BIN : DISTRO} with ${
        clientEnv() || "shipped defaults"
      }`,
    );

    // The `OPENROOM_BUDGET_*` block is what makes the client take the measurement
    // path at all: `Probe::from_env` is the only caller of `enter_live_meeting`,
    // so without `OPENROOM_BUDGET_PROBE` the window sits on the welcome screen and
    // never joins. `OPENROOM_BUDGET_SCREEN=meeting` selects the live-room screen and
    // `OPENROOM_BUDGET_SECONDS` keeps it alive past its 60 s `audio send` line.
    const probe = path.join(os.tmpdir(), `openroom-send-latency-${Date.now()}.json`);
    if (NATIVE_CLIENT) {
      if (!existsSync(NATIVE_BIN)) throw new Error(`no native client at ${NATIVE_BIN}`);
      // The same knobs the WSL branch exports, handed over as the process
      // environment; its stdout+stderr go to a Windows file this run reads.
      const logFd = openSync(NATIVE_LOG, "w");
      native = spawn(NATIVE_BIN, [], {
        env: {
          ...process.env,
          OPENROOM_SERVER: process.env.OPENROOM_BASE_URL ?? "http://localhost:8080",
          OPENROOM_ROOM: room,
          OPENROOM_NAME: name,
          OPENROOM_PUBLISH: "mic",
          OPENROOM_BUDGET_COMMIT: "send-latency",
          OPENROOM_BUDGET_MACHINE: "windows-native",
          OPENROOM_BUDGET_PROBE: probe,
          OPENROOM_BUDGET_SCREEN: "meeting",
          OPENROOM_BUDGET_SECONDS: String(WINDOW_S + 20),
          WGPU_BACKEND: "vulkan",
          ...clientEnvPairs(),
        },
        stdio: ["ignore", logFd, logFd],
      });
      native.on("error", (e) => console.log(`native spawn error: ${e.message}`));
    } else {
      wsl(`rm -f ${CLIENT_LOG}`);
      const vars = [
        `OPENROOM_SERVER='${process.env.OPENROOM_BASE_URL ?? "http://localhost:8080"}'`,
        `OPENROOM_ROOM='${room}'`,
        `OPENROOM_NAME='${name}'`,
        `OPENROOM_PUBLISH='mic'`,
        `OPENROOM_BUDGET_COMMIT='send-latency'`,
        `OPENROOM_BUDGET_MACHINE='wsl2-lavapipe'`,
        `OPENROOM_BUDGET_PROBE='${toWsl(probe)}'`,
        `OPENROOM_BUDGET_SCREEN='meeting'`,
        `OPENROOM_BUDGET_SECONDS='${WINDOW_S + 20}'`,
        `WGPU_BACKEND='vulkan'`,
      ].join(" ");
      const script = [
        `export PATH="$HOME/.cargo/bin:$PATH"`,
        `cd ${ROOT_WSL} || exit 1`,
        `${clientEnv()}${vars} exec '${CLIENT}' > ${CLIENT_LOG} 2>&1`,
      ].join("; ");
      native = spawn("wsl", ["-d", DISTRO, "--", "bash", "-lc", script], { stdio: "ignore" });
      native.on("error", (e) => console.log(`native spawn error: ${e.message}`));
    }

    await h.poll(
      async () => (await h.roster(alice)).find((r) => r.name === name)?.participant_id,
      (id) => !!id,
      60_000,
      "the native mic publisher's seat to appear",
    );

    // Audio flowing, then sample Chrome's playout buffer over ~20 s.
    await h.poll(
      async () => h.audioStats(alice),
      (a) => a.inbound.some((x) => x.totalSamplesReceived > 4800),
      60_000,
      "Chrome to decode the native microphone stream",
    );
    const jb0 = await inbound(alice);
    await sleep(20_000);
    const jb1 = await inbound(alice);
    const emitted = jb1.emitted - jb0.emitted;
    const jitterMs = emitted > 0 ? ((jb1.delay - jb0.delay) / emitted) * 1000 : NaN;

    // Let the client reach its once-a-minute `audio send` line, then read it.
    await sleep(Math.max(0, (WINDOW_S - 5) * 1000 - 20_000));
    const send = NATIVE_CLIENT
      ? nativeLines([/audio send/], 1)
      : wsl(`grep 'audio send' ${CLIENT_LOG} | tail -1`).out.trim();
    const open = NATIVE_CLIENT
      ? nativeLines([/microphone opened/, /audio send/, /audio path/])
      : wsl(`grep -E 'microphone opened|audio send|audio path' ${CLIENT_LOG}`).out.trim();
    const residence = wsl(
      `grep 'sfu audio residence' '${toWsl(path.join(os.tmpdir(), "openroom-e2e", "openroomd.e2e.log"))}' | tail -1`,
    ).out.trim();
    // Hop (i) is the WSLg PulseAudio source; a native client captures through
    // WASAPI on this host, so that section does not apply and the probe receipt
    // is the capture evidence instead.
    const source = NATIVE_CLIENT
      ? ""
      : wsl(`pactl list sources 2>/dev/null | grep -A 12 'Name: RDPSource' | grep -E 'Name:|Sample Spec|Latency'`).out.trim();

    // Step 4: the video encoder's own once-a-10-s line (absent unless a camera
    // source is set) and the client process's CPU/RSS. With
    // `OPENROOM_CAMERA=synthetic` the two planes are live together, so the audio line
    // above and these numbers are the audio-under-video-load evidence.
    const video = NATIVE_CLIENT
      ? nativeLines([/video send/])
          .split(/\r?\n/)
          .filter((l) => l.includes("q_encode_ms_avg"))
          .slice(-1)
          .join("\n")
      : wsl(`grep 'video send' ${CLIENT_LOG} | grep 'q_encode_ms_avg' | tail -1`).out.trim();
    const cpu0 = NATIVE_CLIENT ? { ticks: Number.NaN, rssKb: Number.NaN } : procStats();
    await sleep(10_000);
    const cpu1 = NATIVE_CLIENT ? cpu0 : procStats();
    const deltaTicks = cpu1.ticks - cpu0.ticks;
    const cores = Number.isFinite(deltaTicks) ? deltaTicks / 100 / 10 : Number.NaN;

    const malformed = !send.includes("period_ms=");
    const receipt = [
      `send-path latency: label=${LABEL} room=${room} window=${WINDOW_S}s`,
      `client=${NATIVE_CLIENT ? NATIVE_BIN : CLIENT} knobs=${clientEnv().trim() || "shipped defaults"}`,
      "",
      "--- hop (ii)+(iii): the client's own once-a-minute audio send line ---",
      send || "(missing: the client did not reach its 60 s log line)",
      "",
      "--- step 4: the video encoder's line (present only with a camera source) ---",
      video || "(no video: set OPENROOM_CAMERA=synthetic to measure audio under video load)",
      "",
      "--- step 4: the client process while audio+video are live ---",
      NATIVE_CLIENT
        ? "cores=n/a VmRSS=n/a (native client: no /proc on Windows; Task Manager or Get-Process reads the same process)"
        : `cores=${Number.isFinite(cores) ? cores.toFixed(3) : "n/a"} (10 s /proc sample)  ` +
          `VmRSS=${Number.isFinite(cpu1.rssKb) ? (cpu1.rssKb / 1024).toFixed(1) : "n/a"} MiB`,
      "",
      "--- hop (iv): the SFU's own residence (udp receive -> send turn) ---",
      residence || "(missing: no once-a-minute residence line in the openroomd log)",
      "",
      "--- hop (v): Chrome playout jitter buffer + concealment, from inbound-rtp deltas ---",
      `jitterBufferDelay delta=${(jb1.delay - jb0.delay).toFixed(3)} s  emitted=${emitted}  avg=${jitterMs.toFixed(1)} ms`,
      `concealedSamples delta=${jb1.concealed - jb0.concealed}  ` +
        `silentConcealedSamples delta=${jb1.silentConcealed - jb0.silentConcealed}  ` +
        `concealmentEvents delta=${jb1.concealmentEvents - jb0.concealmentEvents}  ` +
        `packetsLost delta=${jb1.packetsLost - jb0.packetsLost}`,
      `insertedSamplesForDeceleration delta=${jb1.inserted - jb0.inserted}  ` +
        `removedSamplesForAcceleration delta=${jb1.removed - jb0.removed}`,
      "",
      NATIVE_CLIENT
        ? "--- hop (i): WASAPI capture on this host (native client, not PulseAudio) ---"
        : "--- hop (i): the WSLg capture source as PulseAudio reports it ---",
      NATIVE_CLIENT
        ? "measured by the capture probe: docs/perf/raw/windows-native-audio-2026-11-26.txt"
        : source || "(pactl reported no RDPSource detail)",
      "",
      "--- the client's open + send lines ---",
      open || "(none)",
      "",
      NATIVE_CLIENT
        ? "--- the unmeasured floor (not reachable from this process) ---"
        : "--- the unmeasured floor (not reachable from inside WSL) ---",
      ...(NATIVE_CLIENT
        ? [
            "Chrome -> Windows speaker output; the operator's ear re-test is the acceptance on top of the sum above.",
          ]
        : [
            "Windows microphone -> WSLg RDP transport, and Chrome -> Windows speaker output;",
            "the operator's ear re-test is the acceptance on top of the sum above.",
          ]),
    ].join("\n");

    mkdirSync(OUTDIR, { recursive: true });
    const summary = path.join(
      OUTDIR,
      `send-latency-${LABEL}-${new Date().toISOString().replace(/[:.]/g, "-")}.txt`,
    );
    writeFileSync(summary, receipt + "\n");
    console.log("\n" + receipt + `\n\nwritten to ${summary}`);

    expect(!malformed, "the client logged an audio send line with the new timing fields").toBe(true);
    expect(Number.isFinite(jitterMs), "Chrome reported a playout jitter buffer").toBe(true);
  } finally {
    if (native && native.exitCode === null) {
      if (NATIVE_CLIENT) {
        native.kill();
      } else {
        spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/openroom-desktop"]);
        native.kill();
      }
    }
    await ctx.close();
  }
});
