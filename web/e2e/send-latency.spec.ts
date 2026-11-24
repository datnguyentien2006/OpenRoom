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
  for (const key of ["ZR_CAPTURE_PERIOD_MS", "PULSE_LATENCY_MSEC", "ZR_OPUS_FRAME_MS"]) {
    const value = process.env[key];
    if (value) parts.push(`${key}='${value}'`);
  }
  return parts.length ? parts.join(" ") + " " : "";
}

type Jb = { delay: number; emitted: number };
async function inbound(page: import("@playwright/test").Page): Promise<Jb> {
  const a = await h.audioStats(page);
  return {
    delay: a.inbound.reduce((n, x) => n + x.jitterBufferDelay, 0),
    emitted: a.inbound.reduce((n, x) => n + x.jitterBufferEmittedCount, 0),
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

    const malformed = !send.includes("period_ms=");
    const receipt = [
      `send-path latency: label=${LABEL} room=${room} window=${WINDOW_S}s`,
      `client=${CLIENT} knobs=${clientEnv().trim() || "shipped defaults"}`,
      "",
      "--- hop (ii)+(iii): the client's own once-a-minute audio send line ---",
      send || "(missing: the client did not reach its 60 s log line)",
      "",
      "--- hop (iv): the SFU's own residence (udp receive -> send turn) ---",
      residence || "(missing: no once-a-minute residence line in the zoomd log)",
      "",
      "--- hop (v): Chrome playout jitter buffer, from inbound-rtp deltas ---",
      `jitterBufferDelay delta=${(jb1.delay - jb0.delay).toFixed(3)} s  emitted=${emitted}  avg=${jitterMs.toFixed(1)} ms`,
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
