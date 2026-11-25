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
//   (iv)  str0m SFU forwarding      — `zoomd`'s `sfu audio residence` line
//   (v)   Chrome jitter/playout     — `jitterBufferDelay /
//                                     jitterBufferEmittedCount` from the
//                                     receiver's own `inbound-rtp`
//
// Hops (ii)+(iii) are ours and the knobs are `ZR_CAPTURE_PERIOD_MS` (pin the
// ALSA capture buffer) and `PULSE_LATENCY_MSEC`. Hops (iv) and (v) are reported,
// not tuned, because they belong to the SFU and to Chrome. The Windows mic ->
// WSLg-RDP leg (i) and Chrome -> Windows speaker are not reachable from inside
// WSL; the receipt names them as the unmeasured floor and the operator's ear
// re-test is the acceptance on top of the sum.
//
// Opt-in (`ZR_SEND_LATENCY=1`, `scripts/e2e.ps1 -SendLatency`), ~90 s per run:
//
//   $env:ZR_SEND_LATENCY_LABEL='before'; $env:ZR_CAPTURE_PERIOD_MS='0'
//   .\scripts\e2e.ps1 -SendLatency
//   Remove-Item Env:\ZR_CAPTURE_PERIOD_MS
//   $env:ZR_SEND_LATENCY_LABEL='after'
//   .\scripts\e2e.ps1 -SendLatency
//
// (`ZR_CAPTURE_PERIOD_MS` unset uses the shipped 10 ms default; 0 restores the
// legacy `BufferSize::Default` the "before" receipt pins.)
//
// It publishes from the real `zoom-desktop` (built `--features audio-device`)
// through the real WSLg default source, i.e. the same leg the ear round heard.
// It does not redirect the source: the point is to measure the shipped path.

import { test, expect } from "@playwright/test";
import { spawn, spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import * as h from "./helpers";

const DISTRO = process.env.ZR_WSL_DISTRO ?? "Ubuntu-24.04";
const CLIENT =
  process.env.ZR_DESKTOP_BIN ?? "/home/usertiendat/zoomrs-target/release/zoom-desktop";
const WINDOW_S = Number(process.env.ZR_SEND_LATENCY_WINDOW ?? "78");
const LABEL = process.env.ZR_SEND_LATENCY_LABEL ?? "run";
const OUTDIR = process.env.ZR_SEND_LATENCY_OUT ?? "C:/Zoom-Rust/docs/perf/raw";
const CLIENT_LOG = `/tmp/zr-send-latency-${LABEL}.log`;
const ROOT_WSL = "/mnt/c/Zoom-Rust";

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

/** The measurement knobs, as `KEY='value'` prefixes for the client's command. */
function clientEnv(): string {
  const parts: string[] = [];
  // `ZR_CAMERA`/`ZR_VIDEO` join the knobs so a run can put video simulcast under
  // the same audio measurement: with `ZR_CAMERA=synthetic` the client publishes
  // both planes, and the receipt then proves audio does not regress under video.
  for (const key of [
    "ZR_CAPTURE_PERIOD_MS",
    "PULSE_LATENCY_MSEC",
    "ZR_OPUS_FRAME_MS",
    "ZR_CAMERA",
    "ZR_VIDEO",
  ]) {
    const value = process.env[key];
    if (value) parts.push(`${key}='${value}'`);
  }
  return parts.length ? parts.join(" ") + " " : "";
}

/** The client process's CPU ticks (utime+stime) and RSS, read from /proc. */
function procStats(): { ticks: number; rssKb: number } {
  const pid = wsl(`pgrep -f 'release/zoom-desktop' | head -1`).out.trim();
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
    !process.env.ZR_SEND_LATENCY,
    "opt-in send-path measurement (set ZR_SEND_LATENCY=1); ~90 s with the WSL desktop client",
  );
  test.setTimeout((WINDOW_S + 180) * 1000);

  const ctx = await browser.newContext();
  const alice = await ctx.newPage();
  const name = `SendLat${Date.now().toString(36)}`;
  let native: ReturnType<typeof spawn> | undefined;

  try {
    wsl(`rm -f ${CLIENT_LOG}`);

    await h.signIn(alice, `e2esendlat${Date.now().toString(36)}`);
    const room = await h.createRoom(alice);
    console.log(`room ${room}; publishing from ${DISTRO} with ${clientEnv() || "shipped defaults"}`);

    // The `ZR_BUDGET_*` block is what makes the client take the measurement
    // path at all: `Probe::from_env` is the only caller of `enter_live_meeting`,
    // so without `ZR_BUDGET_PROBE` the window sits on the welcome screen and
    // never joins. `ZR_BUDGET_SCREEN=meeting` selects the live-room screen and
    // `ZR_BUDGET_SECONDS` keeps it alive past its 60 s `audio send` line.
    const probe = path.join(os.tmpdir(), `zr-send-latency-${Date.now()}.json`);
    const vars = [
      `ZR_SERVER='${process.env.ZR_BASE_URL ?? "http://localhost:8080"}'`,
      `ZR_ROOM='${room}'`,
      `ZR_NAME='${name}'`,
      `ZR_PUBLISH='mic'`,
      `ZR_BUDGET_COMMIT='send-latency'`,
      `ZR_BUDGET_MACHINE='wsl2-lavapipe'`,
      `ZR_BUDGET_PROBE='${toWsl(probe)}'`,
      `ZR_BUDGET_SCREEN='meeting'`,
      `ZR_BUDGET_SECONDS='${WINDOW_S + 20}'`,
      `WGPU_BACKEND='vulkan'`,
    ].join(" ");
    const script = [
      `export PATH="$HOME/.cargo/bin:$PATH"`,
      `cd ${ROOT_WSL} || exit 1`,
      `${clientEnv()}${vars} exec '${CLIENT}' > ${CLIENT_LOG} 2>&1`,
    ].join("; ");
    native = spawn("wsl", ["-d", DISTRO, "--", "bash", "-lc", script], { stdio: "ignore" });
    native.on("error", (e) => console.log(`native spawn error: ${e.message}`));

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
    const send = wsl(`grep 'audio send' ${CLIENT_LOG} | tail -1`).out.trim();
    const open = wsl(`grep -E 'microphone opened|audio send|audio path' ${CLIENT_LOG}`).out.trim();
    const residence = wsl(
      `grep 'sfu audio residence' '${toWsl(path.join(os.tmpdir(), "zoom-rust-e2e", "zoomd.e2e.log"))}' | tail -1`,
    ).out.trim();
    const source = wsl(`pactl list sources 2>/dev/null | grep -A 12 'Name: RDPSource' | grep -E 'Name:|Sample Spec|Latency'`).out.trim();

    // Step 4: the video encoder's own once-a-10-s line (absent unless a camera
    // source is set) and the client process's CPU/RSS. With
    // `ZR_CAMERA=synthetic` the two planes are live together, so the audio line
    // above and these numbers are the audio-under-video-load evidence.
    const video = wsl(`grep 'video send' ${CLIENT_LOG} | grep 'q_encode_ms_avg' | tail -1`).out.trim();
    const cpu0 = procStats();
    await sleep(10_000);
    const cpu1 = procStats();
    const deltaTicks = cpu1.ticks - cpu0.ticks;
    const cores = Number.isFinite(deltaTicks) ? deltaTicks / 100 / 10 : Number.NaN;

    const malformed = !send.includes("period_ms=");
    const receipt = [
      `send-path latency: label=${LABEL} room=${room} window=${WINDOW_S}s`,
      `client=${CLIENT} knobs=${clientEnv().trim() || "shipped defaults"}`,
      "",
      "--- hop (ii)+(iii): the client's own once-a-minute audio send line ---",
      send || "(missing: the client did not reach its 60 s log line)",
      "",
      "--- step 4: the video encoder's line (present only with a camera source) ---",
      video || "(no video: set ZR_CAMERA=synthetic to measure audio under video load)",
      "",
      "--- step 4: the client process while audio+video are live ---",
      `cores=${Number.isFinite(cores) ? cores.toFixed(3) : "n/a"} (10 s /proc sample)  ` +
        `VmRSS=${Number.isFinite(cpu1.rssKb) ? (cpu1.rssKb / 1024).toFixed(1) : "n/a"} MiB`,
      "",
      "--- hop (iv): the SFU's own residence (udp receive -> send turn) ---",
      residence || "(missing: no once-a-minute residence line in the zoomd log)",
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
      "--- hop (i): the WSLg capture source as PulseAudio reports it ---",
      source || "(pactl reported no RDPSource detail)",
      "",
      "--- the client's open + send lines ---",
      open || "(none)",
      "",
      "--- the unmeasured floor (not reachable from inside WSL) ---",
      "Windows microphone -> WSLg RDP transport, and Chrome -> Windows speaker output;",
      "the operator's ear re-test is the acceptance on top of the sum above.",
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
      spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/zoom-desktop"]);
      native.kill();
    }
    await ctx.close();
  }
});
