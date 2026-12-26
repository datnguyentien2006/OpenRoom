// Item 3d — the smoke gate: the NATIVE client publishes, and a REAL Chrome
// receives it through the shipped SFU.
//
// The sibling `native-interop.spec.ts` puts the Rust client on the *receiving*
// end of a Chrome publisher. This is the other direction, and it is the direction
// Step 3 is about: the send path (capture -> mute -> AEC -> Opus -> RTP ->
// publisher) leaves `openroom-desktop` and a real browser decodes it. The verdict is
// read from Chrome's own `getStats`, never from "the process stayed up":
//
//   - `packetsReceived` grows            — RTP is arriving;
//   - `totalSamplesReceived` grows       — Chrome decoded it, not just received;
//   - `totalAudioEnergy` grows           — the samples carry the tone's energy,
//                                          so the sender is not a silent stream;
//   - concealment stays a small share    — not a concealment storm;
//   - `packetsReceived` grows across the — the stream is still arriving at the
//     window                                second poll, not stalled (order is not
//                                          asserted: `getStats` counts, not seqs);
//   - the received PCM, read back through Web Audio on the remote stream, keeps
//     the tone's 440 Hz pitch and level with no long silent gap — a second decode
//     path. It is best-effort: a headless venue with no audio device hands the
//     analyser digital silence, and the spec then says so and rests on `getStats`
//     — which is why the consent tests below read the gate from packets, not PCM;
//   - the CONSENT ROUND-TRIP (ADR-0018), driven against the client's own socket:
//     a host mute silences the far end; in an allow room only the guest's own
//     unmute brings his voice back; in a strict room the host's release leaves
//     him muted until he unmutes himself. The headless guest presses its own mic
//     control through `OPENROOM_MIC_CONTROL`, the same `MediaState` the dock sends;
//   - the SHARE START path (SH13), driven through `OPENROOM_SCREEN_CONTROL`: the
//     native client claims the room's presenter slot, a `Screen`-tagged stream
//     reaches Chrome and decodes into a `tile-remote-screen-...`, and a stop
//     releases the slot and ends the stream.
//
// Opt-in, like the interop drill, so the default browser gate is unchanged:
//
//   $env:OPENROOM_NATIVE_PUBLISH='1'; .\scripts\e2e.ps1 -Native
//
// The tone is `OPENROOM_PUBLISH=tone` (a generated 440 Hz sine). A speech replay is the
// same path with `OPENROOM_PUBLISH=speech` and `OPENROOM_PUBLISH_WAV=<local WAV>`; that file
// is never committed, and this spec only runs the speech half when
// `OPENROOM_SPEECH_WAV` is set. The consent half's window is `OPENROOM_NATIVE_CONSENT_WINDOW`
// (default 180 s: the sum of its poll ceilings plus join margin), long enough for
// the mute / release / unmute round-trip.

import { test, expect } from "@playwright/test";
import { spawn, spawnSync } from "node:child_process";
import { existsSync, readFileSync, rmSync } from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import * as h from "./helpers";

const ROOT_WSL = (() => {
  const w = path.resolve(process.cwd(), "..").replace(/\\/g, "/");
  const m = w.match(/^([A-Za-z]):\/(.*)$/);
  return m ? "/mnt/" + m[1].toLowerCase() + "/" + m[2] : w;
})();
const DISTRO = process.env.OPENROOM_WSL_DISTRO ?? "Ubuntu-24.04";
const CLIENT =
  process.env.OPENROOM_DESKTOP_BIN ?? "/home/usertiendat/openroom-target/release/openroom-desktop";
// The publisher's own budget window (`OPENROOM_BUDGET_SECONDS`) is independent
// of every measurement window and poll timeout: the client exits when that
// window ends, and a test's poll chain can take 100 s+ on a slow WSL run (the
// layer-switch and consent flows are longer still). A budget that outlives the
// chain prevents the publisher from exiting mid-poll; every test stops its
// publisher in `finally` as soon as its assertions are done.
const NATIVE_BUDGET_S = Number(process.env.OPENROOM_NATIVE_BUDGET ?? "150");
// The consent round-trip drives the guest through a host mute, a host release
// (strict) and the guest's own unmute: worst-case poll chain is baseline 45 +
// roster 15 + silence 15 + unmute roster 45 + tone 20 = 140 s, so 180 s leaves
// join margin. The test ends when its assertions pass; `finally` kills it.
const CONSENT_WINDOW_S = Number(process.env.OPENROOM_NATIVE_CONSENT_WINDOW ?? "180");
const SAMPLES_PER_SEC = 48_000;

function toWsl(p: string): string {
  const q = p.replace(/\\/g, "/");
  const m = /^([A-Za-z]):\/(.*)$/.exec(q);
  if (!m) return q;
  const drive = m[1];
  const rest = m[2];
  return drive && rest !== undefined ? `/mnt/${drive.toLowerCase()}/${rest}` : q;
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

type Snapshot = {
  packets: number;
  samples: number;
  energy: number;
  concealed: number;
};

async function snapshot(page: import("@playwright/test").Page): Promise<Snapshot> {
  const a = await h.audioStats(page);
  return {
    packets: h.audioIn(a),
    samples: h.audioSamples(a),
    energy: h.audioEnergy(a),
    concealed: h.audioConcealed(a),
  };
}

/** The received tone's own samples, analysed in Chrome.
 *
 *  The getStats assertions above count what Chrome decoded. This is the second,
 *  independent decode: Web Audio on the remote element's live MediaStream hands
 *  back Chrome's libopus output as PCM, so the pitch (a 440 Hz sine the native
 *  client generated) and the level can be checked from the samples themselves,
 *  and a glitch shows as a long run of silence. */
async function waveform(page: import("@playwright/test").Page): Promise<{
  ok: boolean;
  hz?: number;
  rms?: number;
  gapMs?: number;
  peakDb?: number;
  perPoll?: number[];
  perGap?: number[];
  /** True when Chrome is rendering into a harness fake audio sink (the
   *  `--use-fake-device-for-media-stream` Playwright args): the analyser's
   *  PCM window is then not a real-device level measurement. */
  fakeOutput?: boolean;
  reason?: string;
}> {
  return page.evaluate(async () => {
    const el = Array.from(document.querySelectorAll<HTMLAudioElement>("#tiles audio")).find(
      (e) => {
        const s = e.srcObject as MediaStream | null;
        return !!s && s.getAudioTracks().some((t) => t.readyState === "live");
      },
    );
    if (!el) return { ok: false, reason: "no live remote audio element" };
    const stream = el.srcObject as MediaStream;
    const ctx = new AudioContext();
    await ctx.resume();
    const src = ctx.createMediaStreamSource(stream);
    const an = ctx.createAnalyser();
    an.fftSize = 8192;
    an.smoothingTimeConstant = 0;
    const sink = ctx.createGain();
    sink.gain.value = 0; // pull the graph; make no sound
    src.connect(an);
    an.connect(sink);
    sink.connect(ctx.destination);
    const freq = new Float32Array(an.frequencyBinCount);
    const time = new Float32Array(an.fftSize);
    const rate = ctx.sampleRate;
    let peakBin = 0;
    let peakDb = -Infinity;
    let sumSq = 0;
    let n = 0;
    let gap = 0;
    const perPoll: number[] = [];
    const perGap: number[] = [];
    const until = performance.now() + 600;
    while (performance.now() < until) {
      await new Promise((r) => setTimeout(r, 50));
      an.getFloatFrequencyData(freq);
      an.getFloatTimeDomainData(time);
      let frameSq = 0;
      for (let i = 1; i < freq.length; i++) {
        const db = freq[i] ?? -Infinity;
        if (db > peakDb) {
          peakDb = db;
          peakBin = i;
        }
      }
      // The longest silence *inside this buffer*, with the tone on both sides
      // of it. The analyser window is the last 8192 samples and each poll slides
      // it, so a gap shorter than the window is fully contained in some buffer:
      // measuring per buffer takes each silence once, where a running count
      // across polls would re-count the overlap. Leading silence (before the
      // tone has started) has no signal before it — the graph warming up, and
      // the sender's ICE settling — so it is not a gap; the getStats checks
      // above are what cover the stream from its first packet.
      let frameGap = 0;
      let seen = false;
      let run = 0;
      for (let i = 0; i < time.length; i++) {
        const v = time[i] ?? 0;
        sumSq += v * v;
        frameSq += v * v;
        n++;
        if (Math.abs(v) >= 1e-4) {
          if (seen && run > frameGap) frameGap = run;
          seen = true;
          run = 0;
        } else if (seen) {
          run++;
        }
      }
      perPoll.push(Math.sqrt(frameSq / time.length));
      perGap.push((frameGap / rate) * 1000);
      if (frameGap > gap) gap = frameGap;
    }
    // The Playwright harness runs with `--use-fake-device-for-media-stream`, so
    // Chrome's audio outputs are its "Fake ... Audio Output" sinks; on a real
    // audio device the labels are real. This is the venue pre-flight: only a
    // real output makes the Web Audio PCM level a device measurement.
    const outputs = (await navigator.mediaDevices.enumerateDevices()).filter(
      (d) => d.kind === "audiooutput",
    );
    const fakeOutput = outputs.length === 0 || outputs.every((d) => /^Fake\b/.test(d.label));
    const hz = (peakBin * rate) / an.fftSize;
    const rms = Math.sqrt(sumSq / Math.max(n, 1));
    await ctx.close();
    return { ok: true, hz, rms, gapMs: (gap / rate) * 1000, peakDb, perPoll, perGap, fakeOutput };
  });
}

/** How many audio packets the far end received over `ms`: a positive count is the
 *  tone arriving NOW, ~0 is the SFU gate holding it.
 *
 *  `getStats.packetsReceived` is cumulative, so it can say "audio arrived once",
 *  not "audio is arriving now"; the consent round-trip has to watch the tone fall
 *  silent under a host mute and rise again on the guest's own unmute, and a
 *  running total cannot show that. The obvious per-window probe — Web Audio on the
 *  live remote element — is not usable in this headless gate venue: that analyser
 *  reads digital silence (RMS 0.000) even while `getStats` counts the same tone
 *  arriving, exactly as the tone test's `waveform` probe reports and defers to
 *  `getStats` for. So the gate is read from `getStats` instead: sample
 *  `packetsReceived` twice over `ms` and return the growth. A gated publisher's
 *  access units are dropped at the SFU, so the count stalls; opening the gate
 *  restarts it. */
async function packetsArriving(page: import("@playwright/test").Page, ms = 1200): Promise<number> {
  const before = await snapshot(page);
  await sleep(ms);
  const after = await snapshot(page);
  return Math.max(0, after.packets - before.packets);
}

/** Press the native guest's own mic control: write the verb to its file in WSL.
 *
 *  The product does not read this file; the media loop only polls it when
 *  `OPENROOM_MIC_CONTROL` is set (the measurement driver). On the wire it is exactly
 *  the participant's own unmute — the same `ClientMsg::MediaState` the dock's
 *  control sends. */
/** Press one of the native guest's own controls through its file driver.
 *
 *  `mic` is `OPENROOM_MIC_CONTROL`, `cam` is `OPENROOM_CAMERA_CONTROL` and the share is
 *  `OPENROOM_SCREEN_CONTROL` (`start`/`stop`). All three are measurement-only: the
 *  product polls nothing with the variable unset, and on the wire each is the
 *  same client command the dock's own control sends. */
function writeCtl(
  file: string,
  verb: "mute" | "unmute" | "off" | "on" | "start" | "stop",
): void {
  spawnSync("wsl", ["-d", DISTRO, "--", "bash", "-lc", `printf %s ${verb} > ${file}`], {
    stdio: "ignore",
  });
}

function writeMicCtl(micCtl: string, verb: "mute" | "unmute"): void {
  writeCtl(micCtl, verb);
}

/** The host's own People panel, open. */
async function openPeople(page: import("@playwright/test").Page): Promise<void> {
  await page.click("#b-people");
  await expect(page.locator("#panel-people")).toBeVisible();
}

/** Spawn the Rust client as a publisher of `mode`, and return its process.
 *
 *  `micCtl` (a path inside WSL) arms the measurement-only driver the consent
 *  round-trip uses: the media loop reads that file and applies its verb as the
 *  participant's own mic choice, which is how a headless native guest presses
 *  its own mic control (see `OPENROOM_MIC_CONTROL` in crates/openroom-desktop). */
/**
 * Pre-flight venue check, run once per process before the first spawn: the WSL
 * desktop binary must exist, be executable and report the audio feature the
 * native tests publish through. A missing or stale binary fails here with an
 * explicit message instead of surfacing as a 45 s poll timeout. Only the audio
 * feature is required (the gate binary may not carry others); the git SHA is
 * `scripts/binary-sha.sh`'s job.
 */
let venueChecked = false;
function assertVenue(): void {
  if (venueChecked) return;
  const res = spawnSync(
    "wsl",
    ["-d", DISTRO, "--", "bash", "-lc", `test -x '${CLIENT}' && '${CLIENT}' --version`],
    { encoding: "utf8" },
  );
  const out = `${res.stdout ?? ""}${res.stderr ?? ""}`.trim();
  if (res.error) {
    throw new Error(`native venue check failed: could not run wsl (${res.error.message})`);
  }
  if (res.status !== 0 || !out.includes("[audio: audio-device,")) {
    throw new Error(
      `native venue check failed: '${CLIENT}' in WSL distro ${DISTRO} must be an executable ` +
        `binary whose --version lists "[audio: audio-device," (exit ${res.status}). ` +
        `Output: ${out || "(none)"}`,
    );
  }
  venueChecked = true;
}

function spawnPublisher(
  room: string,
  name: string,
  mode: string,
  wav?: string,
  micCtl?: string,
  windowS = NATIVE_BUDGET_S,
  extra?: Record<string, string>,
) {
  assertVenue();
  const probe = path.join(os.tmpdir(), `zr-native-publish-${Date.now()}.json`);
  rmSync(probe, { force: true });
  // One command line for the client: the `VAR='value'` prefixes must belong to
  // the `exec`, not be statements of their own — `A=1; exec bin` sets A for that
  // shell only, while `A=1 exec bin` puts A in the client's environment, which is
  // where the client reads it.
  const vars = [
    `OPENROOM_SERVER='${process.env.OPENROOM_BASE_URL ?? "http://localhost:8080"}'`,
    `OPENROOM_ROOM='${room}'`,
    `OPENROOM_NAME='${name}'`,
    `OPENROOM_PUBLISH='${mode}'`,
    wav ? `OPENROOM_PUBLISH_WAV='${toWsl(wav)}'` : "",
    micCtl ? `OPENROOM_MIC_CONTROL='${micCtl}'` : "",
    ...Object.entries(extra ?? {}).map(([k, v]) => `${k}='${v}'`),
    // The video negative controls are switched at the spec's own environment, so
    // one PowerShell variable disables the path on the client too.
    process.env.OPENROOM_VIDEO ? `OPENROOM_VIDEO='${process.env.OPENROOM_VIDEO}'` : "",
    process.env.OPENROOM_PLI ? `OPENROOM_PLI='${process.env.OPENROOM_PLI}'` : "",
    `OPENROOM_BUDGET_COMMIT='native-publish'`,
    `OPENROOM_BUDGET_MACHINE='wsl2-lavapipe'`,
    `OPENROOM_BUDGET_PROBE='${toWsl(probe)}'`,
    `OPENROOM_BUDGET_SCREEN='meeting'`,
    `OPENROOM_BUDGET_SECONDS='${windowS}'`,
    `WGPU_BACKEND='vulkan'`,
  ]
    .filter(Boolean)
    .join(" ");
  const script = [
    `export PATH="$HOME/.cargo/bin:$PATH"`,
    `cd ${ROOT_WSL} || exit 1`,
    `${vars} exec '${CLIENT}' > /tmp/openroom-native-publish.log 2>&1`,
  ].join("; ");
  const child = spawn("wsl", ["-d", DISTRO, "--", "bash", "-lc", script], { stdio: "ignore" });
  return { child, probe };
}

test("a real Chrome decodes the native client's published audio through the SFU", async ({
  browser,
}) => {
  test.skip(
    !process.env.OPENROOM_NATIVE_PUBLISH,
    "opt-in Native gate (set OPENROOM_NATIVE_PUBLISH=1); needs the WSL desktop client and openroomd",
  );
  const ctx = await browser.newContext();
  const alice = await ctx.newPage();
  const name = `NativePub${Date.now().toString(36)}`;
  let native: ReturnType<typeof spawn> | undefined;
  let room = "";

  try {
    await h.signIn(alice, `e2enative${Date.now().toString(36)}`);
    room = await h.createRoom(alice);
    console.log(`room ${room}; starting the native publisher`);

    // The 440 Hz probe tone is non-speech, so RNNoise (the shipped default)
    // correctly attenuates it to its wet floor: measured Chrome-side RMS 0.022
    // with NS on vs 0.130 with it off. This test measures the publish -> SFU ->
    // decode path, so the tone run takes DSP out of the way rather than
    // lowering the level bar.
    const { child, probe } = spawnPublisher(room, name, "tone", undefined, undefined, NATIVE_BUDGET_S, {
      OPENROOM_NS: "off",
    });
    native = child;
    native.on("error", (e) => console.log(`native spawn error: ${e.message}`));

    // The publisher's seat: the roster is how we know it joined at all.
    await h.poll(
      async () => (await h.roster(alice)).find((r) => r.name === name)?.participant_id,
      (id) => !!id,
      30_000,
      "the native publisher's seat to appear in the roster",
    );

    // Wait for Chrome to decode something. `samples > 0` alone is a race (the
    // first packet), so the baseline is taken only once audio is flowing and then
    // its *growth* is asserted.
    const base = await h.poll(
      async () => snapshot(alice),
      (s) => s.packets > 0 && s.samples > 0,
      40_000,
      "Chrome to receive the native publisher's audio",
    );
    console.log(
      `baseline: ${base.packets} packets, ${base.samples} samples, energy ${base.energy.toExponential(2)}`,
    );

    // A millionth of a sample is not growth; require a tenth of a second of
    // decoded audio, which a stopped stream cannot fake.
    const need = SAMPLES_PER_SEC / 10;
    const after = await h.poll(
      async () => snapshot(alice),
      (s) => s.samples > base.samples + need && s.energy > base.energy,
      30_000,
      "a tenth of a second of decoded native audio, with energy",
    );

    console.log(
      `after: ${after.packets} packets (+${after.packets - base.packets}), ` +
        `${after.samples} samples (+${after.samples - base.samples}), ` +
        `energy ${after.energy.toExponential(2)}, concealed ${after.concealed}`,
    );

    // 1. RTP kept arriving across the window: packets grew between the two polls.
    //    (Order is not asserted — `getStats` reports counts, not sequence.)
    expect(after.packets, "Chrome received native audio packets").toBeGreaterThan(base.packets);
    // 2. Chrome decoded it: samples, not just packets.
    expect(after.samples, "Chrome decoded native audio samples").toBeGreaterThan(base.samples + need);
    // 3. The tone's energy survived the encoder and the relay.
    expect(after.energy, "the native stream carries energy, not silence").toBeGreaterThan(0);
    expect(after.energy, "energy grew over the window").toBeGreaterThan(base.energy);
    // 4. No concealment storm.
    expect(
      after.concealed / Math.max(after.samples, 1),
      "concealed-sample share",
    ).toBeLessThan(0.25);

    // 5. The independent decode: Web Audio on the received stream returns
    //    Chrome's own libopus output as PCM. A pure 440 Hz sine must come back
    //    at ~440 Hz, at a real level, with no long silent gap (a glitch). This
    //    is what getStats cannot say — it counts samples, not their content.
    //    The first packets can land in a short burst while the receiver's
    //    jitter buffer and the remote element's playout ramp up; analysing PCM
    //    during that ramp measures a partial window (a clean ~0.13 tone read
    //    0.035 over one ramp window). Two consecutive one-second windows of
    //    steady packet growth prove the tone is flowing continuously before the
    //    probe samples it.
    for (let i = 0; i < 2; i++) {
      await h.poll(
        () => packetsArriving(alice, 1000),
        (p) => p > FLOW_PACKETS,
        20_000,
        `the received tone to be flowing steadily (window ${i + 1}/2) before the PCM probe`,
      );
    }
    const wave = await waveform(alice);
    if (wave.perPoll) {
      console.log(
        `waveform rms/poll: ${wave.perPoll.map((x, i) => `${i}:${x.toFixed(3)}`).join(" ")}`,
      );
      console.log(
        `waveform gap/poll: ${(wave.perGap ?? []).map((x, i) => `${i}:${x.toFixed(0)}ms`).join(" ")}`,
      );
    }
    if (wave.ok && !wave.fakeOutput) {
      // A real audio output device: the PCM level is a device measurement, so
      // the pitch, the `>= 0.05` RMS bar and the gap bound are asserted on
      // every such run (no silent-skip when the signal is weak).
      console.log(
        `waveform (real audio output): ${wave.hz!.toFixed(1)} Hz peak, RMS ${wave.rms!.toFixed(3)}, ` +
          `longest silence ${wave.gapMs!.toFixed(1)} ms`,
      );
      expect(Math.abs(wave.hz! - 440), `received tone pitch ${wave.hz!.toFixed(1)} Hz`).toBeLessThan(15);
      expect(wave.rms!, "received tone level").toBeGreaterThan(0.05);
      expect(wave.gapMs!, "longest silent gap in the tone (a glitch)").toBeLessThan(40);
    } else {
      // The Playwright venue runs on Chrome's fake audio sinks, where the
      // analyser window is bursty (observed RMS 0.000..0.064 for the same
      // 0.14-RMS tone); the PCM level is not a device measurement there. The
      // pitch/level/gap assertions above stay active on any real audio output,
      // and the getStats assertions before this block carry this run.
      console.log(
        `waveform probe not asserted (${wave.ok ? "Chrome fake audio output sink" : wave.reason}); ` +
          `diagnostic only: ${wave.ok ? `${wave.hz!.toFixed(1)} Hz peak, RMS ${wave.rms!.toFixed(3)}, gap ${wave.gapMs!.toFixed(1)} ms` : `RMS ${(wave.rms ?? 0).toFixed(4)}`}; ` +
          `the getStats checks above are the venue's evidence for this run`,
      );
    }

    // The probe is written when the publisher's own budget window ends, which is
    // far longer than this test: wait at most 2 s for it, read it if it is
    // already there, and let `finally` stop the publisher instead of blocking.
    const deadline = Date.now() + 2_000;
    while (!existsSync(probe) && Date.now() < deadline) await sleep(250);
    if (existsSync(probe)) {
      const report = JSON.parse(readFileSync(probe, "utf8")) as {
        media?: { decode?: { audio?: { software?: { frames?: number; errors?: number } } } };
      };
      const sent = report.media?.decode?.audio?.software?.frames ?? 0;
      console.log(`native probe: ${sent} audio frames decoded on the publisher's own side`);
    }
  } finally {
    if (native && native.exitCode === null) {
      spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/openroom-desktop"]);
      native.kill();
    }
    await ctx.close();
  }
});

test("a real Chrome decodes the native client's replayed speech through the SFU", async ({
  browser,
}) => {
  test.skip(
    !process.env.OPENROOM_NATIVE_PUBLISH || !process.env.OPENROOM_SPEECH_WAV,
    "speech replay needs OPENROOM_NATIVE_PUBLISH=1 and OPENROOM_SPEECH_WAV=<local WAV>",
  );
  const ctx = await browser.newContext();
  const alice = await ctx.newPage();
  const name = `NativeSpeech${Date.now().toString(36)}`;
  let native: ReturnType<typeof spawn> | undefined;

  try {
    await h.signIn(alice, `e2espeech${Date.now().toString(36)}`);
    const room = await h.createRoom(alice);
    const { child } = spawnPublisher(room, name, "speech", process.env.OPENROOM_SPEECH_WAV);
    native = child;
    native.on("error", (e) => console.log(`native spawn error: ${e.message}`));

    await h.poll(
      async () => (await h.roster(alice)).find((r) => r.name === name)?.participant_id,
      (id) => !!id,
      30_000,
      "the native speech publisher's seat to appear",
    );
    const after = await h.poll(
      async () => snapshot(alice),
      (s) => s.samples > SAMPLES_PER_SEC / 5 && s.energy > 0,
      45_000,
      "a fifth of a second of replayed speech, with energy",
    );
    console.log(
      `speech: ${after.packets} packets, ${after.samples} samples, energy ${after.energy.toExponential(2)}`,
    );
    expect(after.energy, "the replayed speech carries energy").toBeGreaterThan(0);
    expect(
      after.concealed / Math.max(after.samples, 1),
      "concealed-sample share",
    ).toBeLessThan(0.25);
  } finally {
    if (native && native.exitCode === null) {
      spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/openroom-desktop"]);
      native.kill();
    }
    await ctx.close();
  }
});

// --- the consent round-trip (ADR-0018 at the far end) ------------------------
//
// The two tests above prove the native publisher's audio reaches Chrome. These
// prove the rule that audio must obey, on the client's own socket against a real
// `openroomd`: a host may silence someone, never speak for them. The guest here is
// the native client, headless, so it presses its own mic control by writing a
// file the measurement driver polls (`OPENROOM_MIC_CONTROL`) — the same
// `ClientMsg::MediaState` the dock's control sends, not a test-only wire.
//
// Each case is built so a specific regression turns it red:
//
//   allow   the guest's own unmute must reach the server (`MediaState`); with
//           that message disabled the client resumes sending but the server's
//           SFU gate stays closed, so the tone never returns — the final
//           "the tone returns" assertion fails.
//   strict  the host's release must NOT open the microphone: `mic_muted` has to
//           stay down on the roster, and the tone must stay silent, until the
//           guest unmutes himself. A release that cleared `mic_muted` (opened
//           the gate) fails the roster assertion.

// The gate is read as packet arrival over a 1.2 s window: a sounding tone sends
// ~60 packets (20 ms frames), a gated one sends none. The margins sit well clear
// of both.
const FLOW_PACKETS = 10; // growth over the window that means "arriving"
const GATED_PACKETS = 3; // growth at or below this means "the gate holds"

/** A native guest's name and control file for a consent room. */
function consentGuest(mode: "allow" | "strict") {
  const name = `Native${mode === "allow" ? "Allow" : "Strict"}${Date.now().toString(36)}`;
  const micCtl = `/tmp/openroom-mic-ctl-${Date.now().toString(36)}`;
  return { name, micCtl };
}

test("an allow-mode room: only the native guest's own unmute brings his voice back", async ({
  browser,
}) => {
  test.skip(
    !process.env.OPENROOM_NATIVE_PUBLISH,
    "opt-in Native gate (set OPENROOM_NATIVE_PUBLISH=1); needs the WSL desktop client and openroomd",
  );
  const { name, micCtl } = consentGuest("allow");
  const ctx = await browser.newContext();
  const alice = await ctx.newPage();
  let native: ReturnType<typeof spawn> | undefined;

  try {
    await h.signIn(alice, `e2eallow${Date.now().toString(36)}`);
    const room = await h.createRoomViaApi(alice, "allow");
    await h.joinRoom(alice, room);

    const { child } = spawnPublisher(room, name, "tone", undefined, micCtl, CONSENT_WINDOW_S);
    native = child;
    native.on("error", (e) => console.log(`native spawn error: ${e.message}`));
    const nativeId = await h.pidOf(alice, name);
    console.log(`allow: native guest ${nativeId} in ${room}`);

    // The tone is arriving before anything is muted: the round-trip's baseline.
    await h.poll(
      () => packetsArriving(alice),
      (p) => p > FLOW_PACKETS,
      45_000,
      "the native tone to be arriving (packets growing)",
    );

    // The host mutes the guest. The room's mic flag goes down and the SFU stops
    // forwarding the guest's audio: Chrome falls silent, whatever the guest does.
    await openPeople(alice);
    await alice.click(`[data-action="mute"][data-target="${nativeId}"]`);
    await h.poll(
      () => h.roster(alice),
      (ros) => ros.find((r) => r.participant_id === nativeId)?.mic_muted === true,
      15_000,
      "the guest's mic flag down",
    );
    await h.poll(
      () => packetsArriving(alice),
      (p) => p <= GATED_PACKETS,
      15_000,
      "Chrome to fall silent under the host mute (packets stop arriving)",
    );
    console.log("allow: host muted the guest; Chrome reads silence");

    // The guest's OWN unmute. Under allow this clears the host's flag and — only
    // because `MediaState` reaches the server — opens the SFU gate. Both the
    // roster and the arriving packets are asserted: the flag proves the message
    // landed, the packets prove the far end is being sent his audio again.
    writeMicCtl(micCtl, "unmute");
    await h.poll(
      () => h.roster(alice),
      (ros) => {
        const him = ros.find((r) => r.participant_id === nativeId);
        return him?.mic_muted === false && him?.host_muted === false;
      },
      // The same condition as before, with a load-tolerant ceiling: the guest
      // reads the control file on its media cadence, and a full suite can
      // deschedule it past 20 s.
      45_000,
      "the server to accept the guest's own unmute and clear the host flag",
    );
    await h.poll(
      () => packetsArriving(alice),
      (p) => p > FLOW_PACKETS,
      20_000,
      "the tone to return after the guest unmuted himself",
    );
    console.log("allow: the guest unmuted himself; the tone is back");
  } finally {
    if (native && native.exitCode === null) {
      spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/openroom-desktop"]);
      native.kill();
    }
    spawnSync("wsl", ["-d", DISTRO, "--", "bash", "-lc", `rm -f ${micCtl}`]);
    await ctx.close();
  }
});

test("a strict-mode room: the host's release leaves the guest muted until he unmutes himself", async ({
  browser,
}) => {
  test.skip(
    !process.env.OPENROOM_NATIVE_PUBLISH,
    "opt-in Native gate (set OPENROOM_NATIVE_PUBLISH=1); needs the WSL desktop client and openroomd",
  );
  const { name, micCtl } = consentGuest("strict");
  const ctx = await browser.newContext();
  const alice = await ctx.newPage();
  let native: ReturnType<typeof spawn> | undefined;

  try {
    await h.signIn(alice, `e2estrict${Date.now().toString(36)}`);
    const room = await h.createRoomViaApi(alice, "strict");
    await h.joinRoom(alice, room);

    const { child } = spawnPublisher(room, name, "tone", undefined, micCtl, CONSENT_WINDOW_S);
    native = child;
    native.on("error", (e) => console.log(`native spawn error: ${e.message}`));
    const nativeId = await h.pidOf(alice, name);
    console.log(`strict: native guest ${nativeId} in ${room}`);

    await h.poll(
      () => packetsArriving(alice),
      (p) => p > FLOW_PACKETS,
      45_000,
      "the native tone to be arriving (packets growing)",
    );

    // Host mute in strict mode: the flag is the host's, and the room is silent.
    await openPeople(alice);
    await alice.click(`[data-action="mute"][data-target="${nativeId}"]`);
    await h.poll(
      () => h.roster(alice),
      (ros) => {
        const him = ros.find((r) => r.participant_id === nativeId);
        return him?.mic_muted === true && him?.host_muted === true;
      },
      15_000,
      "the guest to be host-muted in strict mode",
    );
    await h.poll(
      () => packetsArriving(alice),
      (p) => p <= GATED_PACKETS,
      15_000,
      "Chrome to fall silent under the host mute (packets stop arriving)",
    );

    // The host RELEASES the mute. This hands the guest back the control; it must
    // NOT open his microphone. The roster is the proof the consent rule held: the
    // host flag clears, `mic_muted` stays down. If a release opened the gate it
    // would clear `mic_muted`, and this poll times out red.
    const release = alice.locator(`[data-action="release"][data-target="${nativeId}"]`);
    await expect(release).toHaveAttribute("aria-label", `Allow ${name} to speak`);
    await release.click();
    await h.poll(
      () => h.roster(alice),
      (ros) => {
        const him = ros.find((r) => r.participant_id === nativeId);
        return him?.mic_muted === true && him?.host_muted === false;
      },
      15_000,
      "the release to clear the host flag and leave the guest's mic down",
    );
    // And the far end stays silent: the release is not an audible event. Polled
    // like the allow-mode silence check, because packets already in flight
    // right after the release click can race a single sample; the rule is the
    // same: the far end must settle at or below GATED_PACKETS within 15 s.
    await h.poll(
      () => packetsArriving(alice),
      (p) => p <= GATED_PACKETS,
      15_000,
      "Chrome to stay silent after the host release (packets stop arriving)",
    );
    console.log("strict: host released the guest; he is still muted, and Chrome still reads silence");

    // Only the guest's OWN unmute opens his microphone — the same message as the
    // allow case, now the one thing that can speak.
    writeMicCtl(micCtl, "unmute");
    await h.poll(
      () => h.roster(alice),
      (ros) => ros.find((r) => r.participant_id === nativeId)?.mic_muted === false,
      20_000,
      "the guest's own unmute to open his microphone",
    );
    await h.poll(
      () => packetsArriving(alice),
      (p) => p > FLOW_PACKETS,
      20_000,
      "the tone to return after the released guest unmuted himself",
    );
    console.log("strict: the guest unmuted himself; the tone is back");
  } finally {
    if (native && native.exitCode === null) {
      spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/openroom-desktop"]);
      native.kill();
    }
    spawnSync("wsl", ["-d", DISTRO, "--", "bash", "-lc", `rm -f ${micCtl}`]);
    await ctx.close();
  }
});

// --- the video half (Step 4) -------------------------------------------------
//
// The tests above prove the native client's AUDIO reaches Chrome. These prove
// its VIDEO does, and that the Step 4 mechanisms are real end to end:
//
//   - two H.264 simulcast layers, `q` 320x180 and `h` 640x360, offered with the
//     rids `openroomd`'s layer policy parses: Chrome's own inbound-rtp video stats
//     report `framesDecoded` growing, the decoded width/height is one of those
//     two geometries, and the `<video>` element's pixels are a picture (not a
//     black or flat surface) — counters alone cannot say that;
//   - the host's layer switch (the product's `POST /api/rooms/{room}/switch`)
//     moves Chrome between `q` and `h`, and the move happens on a keyframe the
//     publisher produced because a PLI reached it (the SFU asks; the encoder
//     forces an IDR within its 300 ms debounce);
//   - camera off stops the video packets while the audio keeps arriving
//     (`totalSamplesReceived` keeps growing over the same window), and camera on
//     resumes the video.
//
// Camera source: `OPENROOM_CAMERA=synthetic` (a frame counter with no device), because
// this WSL venue has no webcam. The supervisor, the encoder, the queue, the
// session and the SFU are the product's; only the pixels are generated. The
// camera toggle is `OPENROOM_CAMERA_CONTROL`, the measurement driver that sends the
// same command the dock's camera button does.
//
// Negative controls, neither of which needs a code change:
//
//   OPENROOM_VIDEO=off   the publisher offers no video m-line at all. The positive
//                  assertions below then fail (no track, no frames, no picture),
//                  which is what makes them a measurement of video rather than of
//                  a browser that stays green. `OPENROOM_NATIVE_VIDEO_NEGATIVE=1`
//                  inverts this spec into that expectation so the control itself
//                  has a passing form.
//   OPENROOM_PLI=off     the keyframe mask fills but no IDR is forced from it, so no
//                  IDR is attributable to a request; the switch spec's PLI
//                  assertion (`pli_keyframes` grew) then fails, even though the
//                  switch itself still completes on the periodic 2 s GOP.

/** Chrome's own inbound video counters, summed over its video tracks. */
async function videoSnapshot(page: import("@playwright/test").Page): Promise<{
  tracks: number;
  frames: number;
  keyFrames: number;
  packets: number;
  w: number | null;
  h: number | null;
}> {
  const s = await h.subStats(page);
  const v = s.video ?? [];
  return {
    tracks: v.length,
    frames: v.reduce((n, t) => n + t.frames, 0),
    keyFrames: v.reduce((n, t) => n + t.keyFrames, 0),
    packets: v.reduce((n, t) => n + t.packets, 0),
    w: v[0]?.w ?? null,
    h: v[0]?.h ?? null,
  };
}

/** The viewer's decoded remote screen tile: its width and how many frames the
 *  `<video>` has presented.
 *
 *  A `Screen`-tagged stream is routed only to the room's presenter's
 *  subscribers, and the DOM names its tile `tile-remote-screen-...`, so this
 *  reads the screen and nothing else — the camera is a different tile. Width 0
 *  means no decoded screen; the frame count is Chrome's own playback count for
 *  that element, so a frozen first frame cannot pass as "arriving". */
async function screenTile(
  page: import("@playwright/test").Page,
): Promise<{ w: number; frames: number }> {
  return page.evaluate(() => {
    const v = Array.from(document.querySelectorAll<HTMLVideoElement>("#tiles video")).find(
      (el) => (el.closest("div")?.id ?? "").startsWith("tile-remote-screen-"),
    );
    if (!v) return { w: 0, frames: 0 };
    const q = v.getVideoPlaybackQuality();
    return { w: v.videoWidth, frames: q?.totalVideoFrames ?? 0 };
  });
}

/** The rendered picture: mean luma and how many distinct colours it holds.
 *
 *  `getStats` counts frames; it cannot say the frames are a picture. This draws
 *  the *remote* tile's `<video>` into a canvas and reads the pixels back, so a
 *  decoder emitting all-black (a broken SPS, a frame that never filled) fails,
 *  and the canvas geometry is the decoder's own `videoWidth`/`videoHeight`. The
 *  local tile is excluded deliberately: Chrome's own capture preview is not the
 *  native client's stream. */
async function videoPicture(page: import("@playwright/test").Page): Promise<{
  ok: boolean;
  mean?: number;
  distinct?: number;
  w?: number;
  h?: number;
  reason?: string;
}> {
  return page.evaluate(() => {
    const el = Array.from(document.querySelectorAll<HTMLVideoElement>("#tiles video")).find((v) => {
      const id = v.closest("div")?.id ?? "";
      return id.startsWith("tile-remote") && v.videoWidth > 0 && v.readyState >= 2;
    });
    if (!el) return { ok: false, reason: "no remote video element with a decoded frame" };
    const canvas = document.createElement("canvas");
    canvas.width = el.videoWidth;
    canvas.height = el.videoHeight;
    const ctx = canvas.getContext("2d");
    if (!ctx) return { ok: false, reason: "no 2d context" };
    ctx.drawImage(el, 0, 0);
    const d = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
    let sum = 0;
    let n = 0;
    const seen = new Set<number>();
    // Every seventh pixel is plenty for a mean and a colour count.
    for (let i = 0; i < d.length; i += 4 * 7) {
      const r = d[i] ?? 0;
      const g = d[i + 1] ?? 0;
      const b = d[i + 2] ?? 0;
      sum += 0.299 * r + 0.587 * g + 0.114 * b;
      n++;
      seen.add(((r >> 3) << 10) | ((g >> 3) << 5) | (b >> 3));
    }
    return {
      ok: true,
      mean: sum / Math.max(n, 1),
      distinct: seen.size,
      w: canvas.width,
      h: canvas.height,
    };
  });
}

/** The SFU's video accounting for one publisher label. */
function sfuVideo(s: h.SfuStats, label: string): { frames: number; audio: number } {
  const rows = (s.per_pub ?? []).filter((x) => x.label === label);
  return {
    frames: rows.reduce((n, x) => n + x.video_frames, 0),
    audio: rows.reduce((n, x) => n + x.audio_frames, 0),
  };
}

/** The publisher's own last `video send` line, parsed.
 *
 *  The encoder thread writes one line per ten seconds with its PLI accounting:
 *  how many keyframe requests it took, how many IDRs it produced from them, and
 *  the worst request-to-IDR latency it measured. That is the only place the
 *  *forced* keyframe is attributable — the SFU and Chrome can each see a
 *  keyframe arrive but not whether it was asked for. */
async function readVideoLog(): Promise<{
  lines: number;
  requests: number;
  keyframes: number;
  maxMs: number;
} | null> {
  const out =
    spawnSync("wsl", ["-d", DISTRO, "--", "bash", "-lc", "tail -n 600 /tmp/openroom-native-publish.log"], {
      encoding: "utf8",
    }).stdout ?? "";
  // Only the periodic stats lines carry the PLI counters (the start/stop lines
  // do not), so a shutdown line is never mistaken for a stats line.
  const lines = out.split("\n").filter((l) => l.includes("video send") && l.includes("pli_requests="));
  const last = lines[lines.length - 1];
  if (!last) return null;
  const num = (key: string) => {
    const m = new RegExp(`${key}=([0-9.]+)`).exec(last);
    return m ? Number(m[1]) : Number.NaN;
  };
  return {
    lines: lines.length,
    requests: num("pli_requests"),
    keyframes: num("pli_keyframes"),
    maxMs: num("pli_to_keyframe_ms_max"),
  };
}

const Q_GEOMETRY = { w: 320, h: 180 };
const H_GEOMETRY = { w: 640, h: 360 };

test("a real Chrome decodes the native client's published video through the SFU", async ({
  browser,
}) => {
  test.skip(
    !process.env.OPENROOM_NATIVE_PUBLISH,
    "opt-in Native gate (set OPENROOM_NATIVE_PUBLISH=1); needs the WSL desktop client and openroomd",
  );
  const negative = !!process.env.OPENROOM_NATIVE_VIDEO_NEGATIVE;
  const ctx = await browser.newContext();
  const alice = await ctx.newPage();
  const name = `NativeVideo${Date.now().toString(36)}`;
  let native: ReturnType<typeof spawn> | undefined;

  try {
    await h.signIn(alice, `e2evideo${Date.now().toString(36)}`);
    const room = await h.createRoom(alice);
    const { child } = spawnPublisher(room, name, "tone", undefined, undefined, NATIVE_BUDGET_S, {
      OPENROOM_CAMERA: "synthetic",
    });
    native = child;
    native.on("error", (e) => console.log(`native spawn error: ${e.message}`));

    const nativeId = await h.poll(
      async () => (await h.roster(alice)).find((r) => r.name === name)?.participant_id,
      (id) => !!id,
      30_000,
      "the native publisher's seat to appear in the roster",
    );

    if (negative) {
      // The control's own passing form: with the video path disabled the same
      // detector must see nothing, in a window the positive test needs to see
      // frames in.
      await sleep(12_000);
      const v = await videoSnapshot(alice);
      const pic = await videoPicture(alice);
      console.log(
        `negative control: ${v.tracks} video tracks, ${v.frames} frames, ` +
          `picture ${pic.ok ? "present" : "absent"}`,
      );
      // The decisive facts are decoded frames and a picture: a negotiated video
      // m-line with nothing behind it is still "no video". (Chrome also reports
      // an inbound video stream for its own send transceiver, so the track count
      // is logged, not asserted.)
      expect(v.frames, "no decoded frames with OPENROOM_VIDEO=off").toBe(0);
      expect(pic.ok, "no picture with OPENROOM_VIDEO=off").toBe(false);
      return;
    }

    // Chrome decoded something. `frames > 0` alone is the first packet, so the
    // baseline is taken once video is flowing and its *growth* is asserted.
    const base = await h.poll(
      () => videoSnapshot(alice),
      (v) => v.frames > 0,
      40_000,
      "Chrome to decode the native publisher's video",
    );
    console.log(
      `video baseline: ${base.tracks} track(s), ${base.frames} frames, ` +
        `${base.packets} packets, ${base.w}x${base.h}`,
    );

    const after = await h.poll(
      () => videoSnapshot(alice),
      (v) => v.frames > base.frames + 5,
      25_000,
      "five more decoded video frames",
    );
    console.log(
      `video after: ${after.frames} frames (+${after.frames - base.frames}), ` +
        `${after.packets} packets, ${after.w}x${after.h}, ${after.keyFrames} keyframes`,
    );

    expect(after.frames, "Chrome decoded native video frames").toBeGreaterThan(base.frames + 5);
    expect(after.keyFrames, "a keyframe started the stream").toBeGreaterThan(0);
    // The geometry is a simulcast layer, not whatever the decoder felt like: the
    // SFU promotes a sole subscriber to `h`, and `q` is the layer it falls back
    // to. Anything else means the rid/SSRC mapping is wrong.
    expect(
      [`${Q_GEOMETRY.w}x${Q_GEOMETRY.h}`, `${H_GEOMETRY.w}x${H_GEOMETRY.h}`],
      `decoded geometry ${after.w}x${after.h} must be one of the two layers`,
    ).toContain(`${after.w}x${after.h}`);

    // The pixels are a picture. The synthetic source draws a counter box on a
    // filled field, so a live encode is neither black nor flat.
    const pic = await videoPicture(alice);
    if (!pic.ok) throw new Error(`no decoded picture to check: ${pic.reason}`);
    console.log(
      `picture: ${pic.w}x${pic.h}, mean luma ${pic.mean!.toFixed(1)}, ` +
        `${pic.distinct} distinct colours`,
    );
    expect(pic.mean!, "the picture must not be black").toBeGreaterThan(8);
    expect(pic.mean!, "the picture must not be blown out").toBeLessThan(247);
    expect(pic.distinct!, "the picture must carry detail, not a flat surface").toBeGreaterThan(4);

    // The SFU's own accounting agrees it forwarded this publisher's video, and
    // that a keyframe was asked for (the subscriber joined, so the SFU issued a
    // PLI and the publisher answered it).
    const sfu = await h.sfuStats(alice);
    const forwarded = sfuVideo(sfu, nativeId);
    console.log(
      `sfu: ${forwarded.frames} video frames from ${nativeId}, ` +
        `${sfu.keyframe_requests} keyframe request(s), ${sfu.keyframe_relayed ?? 0} relayed`,
    );
    expect(forwarded.frames, "the SFU forwarded the publisher's video").toBeGreaterThan(0);
    expect(sfu.keyframe_requests, "the SFU issued a keyframe request").toBeGreaterThan(0);
  } finally {
    if (native && native.exitCode === null) {
      spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/openroom-desktop"]);
      native.kill();
    }
    await ctx.close();
  }
});

test("the host's layer switch moves Chrome between q and h, on a keyframe", async ({ browser }) => {
  test.skip(
    !process.env.OPENROOM_NATIVE_PUBLISH,
    "opt-in Native gate (set OPENROOM_NATIVE_PUBLISH=1); needs the WSL desktop client and openroomd",
  );
  test.skip(
    !!process.env.OPENROOM_NATIVE_VIDEO_NEGATIVE,
    "opt-in: set OPENROOM_NATIVE_VIDEO_NEGATIVE only for the negative-control run, which owns the decode probe",
  );
  const ctx = await browser.newContext();
  const alice = await ctx.newPage();
  const aliceName = `e2eswitch${Date.now().toString(36)}`;
  const name = `NativeSwitch${Date.now().toString(36)}`;
  let native: ReturnType<typeof spawn> | undefined;

  try {
    await h.signIn(alice, aliceName);
    const room = await h.createRoom(alice);
    const { child } = spawnPublisher(room, name, "tone", undefined, undefined, NATIVE_BUDGET_S, {
      OPENROOM_CAMERA: "synthetic",
    });
    native = child;
    native.on("error", (e) => console.log(`native spawn error: ${e.message}`));

    const me = await h.poll(
      () => h.roster(alice),
      (ros) => !!ros.find((r) => r.name === aliceName)?.participant_id,
      15_000,
      "the host's own roster id",
    );
    const myId = me.find((r) => r.name === aliceName)!.participant_id;
    // The switch is addressed to the *subscriber's* label: it changes what
    // Chrome receives, which is the direction under test. A 409 "already pinned"
    // is the state the caller asked for, not a failure — the route is where the
    // test wanted it — so it reads as "no route changed".
    const force = async (to: "q" | "h") => {
      const r = await h.apiJson(alice, `/api/rooms/${room}/switch`, {
        participant_id: myId,
        to,
      });
      console.log(`switch ${to}: ${r.status} ${JSON.stringify(r.json)}`);
      if (r.status === 200) return (r.json as { changed?: number }).changed ?? 0;
      const err = (r.json as { error?: string }).error ?? "";
      if (r.status === 409 && /already pinned/.test(err)) return 0;
      throw new Error(`switch to ${to} failed: ${r.status} ${err}`);
    };

    // Start on `q`: the low layer is always-on, so it is the layer a receiver
    // can be held to deterministically. The SFU's default for a sole subscriber
    // in this venue is already `q`, in which case the switch reports "already
    // pinned" and the poll below confirms the state rather than changing it.

    // Negative control: the same call without the tab's bearer credential is
    // refused. The Step 4 manual check's console snippet omitted it (and sent
    // the old `user_id` field), so every switch it made was a 401 with nothing
    // printed and the picture never moved. Without this assertion the gate
    // cannot see that failure mode.
    const unauth = await alice.evaluate(async (r) => {
      const res = await fetch(`/api/rooms/${r}/switch`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ participant_id: "anyone", to: "q" }),
      });
      return { status: res.status, body: await res.text() };
    }, room);
    expect(
      unauth.status,
      `an unauthenticated switch must be refused: ${unauth.status} ${unauth.body}`,
    ).toBe(401);

    await force("q");
    await h.poll(
      () => videoSnapshot(alice),
      (v) => v.frames > 0 && v.w === Q_GEOMETRY.w && v.h === Q_GEOMETRY.h,
      30_000,
      `Chrome on the q layer (${Q_GEOMETRY.w}x${Q_GEOMETRY.h})`,
    );
    const qFrames = (await videoSnapshot(alice)).frames;
    console.log(`q: ${Q_GEOMETRY.w}x${Q_GEOMETRY.h}, ${qFrames} frames decoded`);

    // Baselines for the PLI attribution. Chrome joining already made the SFU
    // ask for one keyframe, so the *switch's* request must show up as growth,
    // not merely a non-zero count. The publisher's line is cumulative and
    // printed every 10 s, so its baseline is read once a line exists.
    const sfuBefore = await h.sfuStats(alice);
    const pliBefore = await h.poll(
      readVideoLog,
      (s) => s !== null,
      20_000,
      "the publisher's first video stats line (PLI baseline)",
    );
    console.log(
      `pli baseline: sfu requests ${sfuBefore.keyframe_requests}, ` +
        `publisher requests ${pliBefore!.requests}, keyframes ${pliBefore!.keyframes}`,
    );

    // Up to `h`. The SFU gates the switch on a keyframe, so this also exercises
    // PLI -> forced IDR: the publisher has to answer before Chrome can render the
    // wider picture.
    const asked = Date.now();
    const changed = await force("h");
    expect(changed, "the switch from q to h changed a route").toBeGreaterThan(0);
    await h.poll(
      () => videoSnapshot(alice),
      (v) => v.w === H_GEOMETRY.w && v.h === H_GEOMETRY.h && v.frames > qFrames,
      20_000,
      `Chrome promoted to h (${H_GEOMETRY.w}x${H_GEOMETRY.h})`,
    );
    const promoteMs = Date.now() - asked;
    console.log(`h: reached in ${promoteMs} ms`);
    expect(promoteMs, "the promotion must not wait on a long keyframe gap").toBeLessThan(15_000);

    // And back down. `q` is the mandatory layer, so a demotion must succeed on
    // the keyframe the `q` stream already produces.
    await force("q");
    await h.poll(
      () => videoSnapshot(alice),
      (v) => v.w === Q_GEOMETRY.w && v.h === Q_GEOMETRY.h,
      20_000,
      `Chrome demoted back to q (${Q_GEOMETRY.w}x${Q_GEOMETRY.h})`,
    );

    const sfu = await h.sfuStats(alice);
    expect(sfu.switches_total, "the SFU counted the switches").toBeGreaterThan(0);
    // The switch marked the route waiting and issued a PLI; the SFU's own count
    // must have grown past the join's request, so the request is the switch's.
    expect(
      sfu.keyframe_requests,
      "the q->h switch asked the publisher for a keyframe",
    ).toBeGreaterThan(sfuBefore.keyframe_requests);

    // And the publisher answered it. `pli_keyframes` counts only keyframes that
    // consumed a pending PLI, so growth here is an end-to-end PLI -> forced IDR
    // round trip; the periodic 2 s GOP never touches this counter. The latency is
    // the publisher's own measured request-to-IDR figure.
    const pliAfter = await h.poll(
      readVideoLog,
      (s) => s !== null && s.keyframes > pliBefore!.keyframes,
      25_000,
      "the publisher to honour the switch's keyframe request",
    );
    console.log(
      `pli after: publisher requests ${pliAfter!.requests}, keyframes ${pliAfter!.keyframes} ` +
        `(was ${pliBefore!.keyframes}), worst request->IDR ${pliAfter!.maxMs} ms`,
    );
    expect(pliAfter!.keyframes, "the publisher forced an IDR for the switch").toBeGreaterThan(
      pliBefore!.keyframes,
    );
    // Bounded latency: the 300 ms debounce plus one encode is the design bound;
    // 2 s is a generous ceiling that still fails a stall.
    expect(pliAfter!.maxMs, "PLI -> IDR latency must be bounded").toBeLessThan(2000);
    console.log(
      `sfu: ${sfu.switches_total} switches, ${sfu.keyframe_requests} keyframe request(s), ` +
        `${sfu.high_streams} high stream(s)`,
    );
  } finally {
    if (native && native.exitCode === null) {
      spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/openroom-desktop"]);
      native.kill();
    }
    await ctx.close();
  }
});

test("camera off stops the video while the audio keeps flowing, and on resumes it", async ({
  browser,
}) => {
  test.skip(
    !process.env.OPENROOM_NATIVE_PUBLISH,
    "opt-in Native gate (set OPENROOM_NATIVE_PUBLISH=1); needs the WSL desktop client and openroomd",
  );
  test.skip(
    !!process.env.OPENROOM_NATIVE_VIDEO_NEGATIVE,
    "opt-in: set OPENROOM_NATIVE_VIDEO_NEGATIVE only for the negative-control run, which owns the decode probe",
  );
  const ctx = await browser.newContext();
  const alice = await ctx.newPage();
  const name = `NativeCam${Date.now().toString(36)}`;
  const camCtl = `/tmp/openroom-cam-ctl-${Date.now().toString(36)}`;
  let native: ReturnType<typeof spawn> | undefined;

  try {
    await h.signIn(alice, `e2ecam${Date.now().toString(36)}`);
    const room = await h.createRoom(alice);
    const { child } = spawnPublisher(room, name, "tone", undefined, undefined, NATIVE_BUDGET_S, {
      OPENROOM_CAMERA: "synthetic",
      OPENROOM_CAMERA_CONTROL: camCtl,
    });
    native = child;
    native.on("error", (e) => console.log(`native spawn error: ${e.message}`));

    // Wait for both planes to be live, so "audio stays live" has a baseline.
    const base = await h.poll(
      async () => ({ v: await videoSnapshot(alice), a: await snapshot(alice) }),
      (x) => x.v.frames > 0 && x.a.samples > 0,
      45_000,
      "both the native video and audio to reach Chrome",
    );
    console.log(`before off: ${base.v.frames} video frames, ${base.a.samples} audio samples`);

    // Camera off: the client releases the device, the encoder stops producing,
    // and the session writes no more video. Audio is on its own thread and its
    // own m-line, so it must keep arriving.
    writeCtl(camCtl, "off");
    // Let the in-flight datagrams and the SFU's queues drain, on a window long
    // enough that nothing legitimately remains.
    await sleep(3000);
    const offA = await snapshot(alice);
    const offV = await videoSnapshot(alice);
    await sleep(2500);
    const offB = await snapshot(alice);
    const offV2 = await videoSnapshot(alice);
    console.log(
      `off: video ${offV.frames} -> ${offV2.frames} frames, ` +
        `audio ${offA.samples} -> ${offB.samples} samples`,
    );
    // The decoded-frame counter must have stopped. `subStats.frames` is the
    // decoder's own count, so a stream that is still flowing cannot hide.
    expect(
      offV2.frames - offV.frames,
      "video frames kept arriving after camera-off",
    ).toBeLessThanOrEqual(2);
    // And audio kept flowing over the same window: the isolation the whole send
    // path is built for, measured at the far end.
    expect(offB.samples - offA.samples, "audio stopped when the camera went off").toBeGreaterThan(
      SAMPLES_PER_SEC / 5,
    );

    // The publisher's own log must agree the camera went Off, not Lost.
    const logA = spawnSync(
      "wsl",
      ["-d", DISTRO, "--", "bash", "-lc", "tail -n 400 /tmp/openroom-native-publish.log"],
      { encoding: "utf8" },
    ).stdout;
    expect(logA, "the camera reported a clean Off state").toMatch(
      /camera state changed.*state=Off/,
    );

    // Camera on: a fresh device and a fresh picture.
    writeCtl(camCtl, "on");
    await h.poll(
      () => videoSnapshot(alice),
      (v) => v.frames > offV2.frames + 5,
      25_000,
      "video to resume after camera-on",
    );
    console.log("on: video resumed");

    // Stop the client cleanly and read its *final* audio counters — the only
    // line that carries `rtp_dropped`/`capture_overrun` for a short call (the
    // periodic line is once a minute). SIGINT is the app's own exit path (F8);
    // the send thread is joined on the way out, so the line is on disk before
    // the process ends. The counters are cumulative, so a zero here covers the
    // whole camera off -> on cycle.
    spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-INT", "-f", "release/openroom-desktop"]);
    const finalAudio = await h.poll(
      async () => {
        const out =
          spawnSync(
            "wsl",
            ["-d", DISTRO, "--", "bash", "-lc", "tail -n 200 /tmp/openroom-native-publish.log"],
            { encoding: "utf8" },
          ).stdout ?? "";
        const lines = out.split("\n").filter((l) => l.includes("audio send"));
        return lines[lines.length - 1] ?? "";
      },
      (l) => l !== "",
      20_000,
      "the publisher's final audio stats line after a clean stop",
    );
    const field = (key: string) => {
      const m = new RegExp(`${key}=([0-9.]+)`).exec(finalAudio);
      return m ? Number(m[1]) : Number.NaN;
    };
    console.log(
      `publisher audio over the whole call: rtp_dropped=${field("rtp_dropped")}, ` +
        `capture_overrun=${field("capture_overrun")}, encode_errors=${field("encode_errors")}`,
    );
    expect(field("rtp_dropped"), "audio RTP dropped no packets during the call").toBe(0);
    expect(field("capture_overrun"), "the microphone never overran during the call").toBe(0);
    expect(field("encode_errors"), "the Opus encoder reported no error").toBe(0);
  } finally {
    if (native && native.exitCode === null) {
      spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/openroom-desktop"]);
      native.kill();
    }
    spawnSync("wsl", ["-d", DISTRO, "--", "bash", "-lc", `rm -f ${camCtl}`]);
    await ctx.close();
  }
});

test("a real Chrome decodes the native client's shared screen through the SFU", async ({
  browser,
}) => {
  test.skip(
    !process.env.OPENROOM_NATIVE_PUBLISH,
    "opt-in Native gate (set OPENROOM_NATIVE_PUBLISH=1); needs the WSL desktop client and openroomd",
  );
  const ctx = await browser.newContext();
  const alice = await ctx.newPage();
  const name = `NativeScreen${Date.now().toString(36)}`;
  const screenCtl = `/tmp/openroom-screen-ctl-${Date.now().toString(36)}`;
  let native: ReturnType<typeof spawn> | undefined;

  try {
    await h.signIn(alice, `e2escreen${Date.now().toString(36)}`);
    const room = await h.createRoom(alice);
    const { child } = spawnPublisher(room, name, "tone", undefined, undefined, NATIVE_BUDGET_S, {
      OPENROOM_SCREEN: "synthetic",
      OPENROOM_SCREEN_CONTROL: screenCtl,
    });
    native = child;
    native.on("error", (e) => console.log(`native spawn error: ${e.message}`));

    // The publisher's seat: the room's presenter slot is named by this id, so it
    // is how "the native client is the presenter" is checked below.
    const seat = await h.poll(
      async () => (await h.roster(alice)).find((r) => r.name === name)?.participant_id,
      (id) => !!id,
      30_000,
      "the native publisher's seat to appear in the roster",
    );
    console.log(`room ${room}; native seat ${seat}`);

    // No share yet: the viewer holds no decoded screen. A share the viewer cannot
    // see (no presenter claim) cannot manufacture this tile, so the negative is
    // real, and width 0 keeps a bound-but-empty route from counting.
    await sleep(2000);
    const before = await screenTile(alice);
    console.log(`before start: screen tile ${before.w}px, ${before.frames} frames`);
    expect(before.w, "a screen was decoded before the share started").toBe(0);

    // Start the share through the measurement driver — the same command the
    // dock's share control sends: the floor claim, the Screen-tagged offer and
    // the capture thread all run exactly as the product's.
    writeCtl(screenCtl, "start");

    // 1. The room records the native client as the presenter: the claim landed
    //    at the server, not just in the client.
    await h.poll(
      () => h.shareState(alice),
      (s) => s.presenterId === seat,
      30_000,
      "the room to record the native client as the presenter",
    );
    console.log("the native client holds the presenter slot");

    // 2. Chrome decoded a real screen: a Screen-tagged tile with a width, which
    //    only exists when a decoded picture arrived.
    const shown = await h.poll(
      () => screenTile(alice),
      (t) => t.w > 0,
      45_000,
      "Chrome to decode the native screen tile",
    );
    console.log(`screen tile decoded at ${shown.w}px wide`);

    // 3. The picture keeps arriving: the presented-frame count grew, so this is a
    //    stream and not one frozen frame.
    await h.poll(
      () => screenTile(alice),
      (t) => t.frames > shown.frames + 5,
      30_000,
      "screen frames to keep arriving",
    );

    // 4. Stop releases the floor and the stream stops. The count is Chrome's
    //    own inbound RTP (`videoSnapshot`), not the DOM: the screen tile is
    //    purged the moment the floor clears, so a DOM read would report "no
    //    frames" whether the stream stopped or the element was merely removed.
    //    The publisher sends no camera, so the viewer's inbound video is
    //    exactly this screen. A live count is required first, or a tile that
    //    was already gone would make the cease-check pass by reading 0.
    const beforeStop = await videoSnapshot(alice);
    console.log(`before stop: inbound video frames ${beforeStop.frames}`);
    expect(beforeStop.frames, "no screen frames before stop").toBeGreaterThan(5);
    writeCtl(screenCtl, "stop");
    await sleep(3000);
    const afterStop = await videoSnapshot(alice);
    console.log(`stop: inbound video frames ${beforeStop.frames} -> ${afterStop.frames}`);
    expect(
      afterStop.frames - beforeStop.frames,
      "screen frames kept arriving after stop",
    ).toBeLessThanOrEqual(2);
    await h.poll(
      () => h.shareState(alice),
      (s) => s.presenterId == null,
      20_000,
      "the presenter slot to be released",
    );
    console.log("the share stopped and the floor was released");
  } finally {
    if (native && native.exitCode === null) {
      spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/openroom-desktop"]);
      native.kill();
    }
    spawnSync("wsl", ["-d", DISTRO, "--", "bash", "-lc", `rm -f ${screenCtl}`]);
    await ctx.close();
  }
});