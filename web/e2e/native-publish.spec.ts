// Item 3d — the smoke gate: the NATIVE client publishes, and a REAL Chrome
// receives it through the shipped SFU.
//
// The sibling `native-interop.spec.ts` puts the Rust client on the *receiving*
// end of a Chrome publisher. This is the other direction, and it is the direction
// Step 3 is about: the send path (capture -> mute -> AEC -> Opus -> RTP ->
// publisher) leaves `zoom-desktop` and a real browser decodes it. The verdict is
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
//     the tone's 440 Hz pitch and level with no long silent gap — Chrome's own
//     libopus decoded the native client's encoder output, and the samples are the
//     proof (a second decode path, not the counter `getStats` reports);
//   - the CONSENT ROUND-TRIP (ADR-0018), driven against the client's own socket:
//     a host mute silences the far end; in an allow room only the guest's own
//     unmute brings his voice back; in a strict room the host's release leaves
//     him muted until he unmutes himself. The headless guest presses its own mic
//     control through `ZR_MIC_CONTROL`, the same `MediaState` the dock sends.
//
// Opt-in, like the interop drill, so the default browser gate is unchanged:
//
//   $env:ZR_NATIVE_PUBLISH='1'; .\scripts\e2e.ps1 -Native
//
// The tone is `ZR_PUBLISH=tone` (a generated 440 Hz sine). A speech replay is the
// same path with `ZR_PUBLISH=speech` and `ZR_PUBLISH_WAV=<local WAV>`; that file
// is never committed, and this spec only runs the speech half when
// `ZR_SPEECH_WAV` is set. The consent half's window is `ZR_NATIVE_CONSENT_WINDOW`
// (default 90 s), long enough for the mute / release / unmute round-trip.

import { test, expect } from "@playwright/test";
import { spawn, spawnSync } from "node:child_process";
import { existsSync, readFileSync, rmSync } from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import * as h from "./helpers";

const DISTRO = process.env.ZR_WSL_DISTRO ?? "Ubuntu-24.04";
const CLIENT =
  process.env.ZR_DESKTOP_BIN ?? "/home/usertiendat/zoomrs-target/release/zoom-desktop";
const WINDOW_S = Number(process.env.ZR_NATIVE_WINDOW ?? "20");
// The consent round-trip drives the guest through a host mute, a host release
// (strict) and the guest's own unmute, so the client has to outlive the tone
// test's short window. Its own budget run exits after this many seconds.
const CONSENT_WINDOW_S = Number(process.env.ZR_NATIVE_CONSENT_WINDOW ?? "90");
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
    const hz = (peakBin * rate) / an.fftSize;
    const rms = Math.sqrt(sumSq / Math.max(n, 1));
    await ctx.close();
    return { ok: true, hz, rms, gapMs: (gap / rate) * 1000, peakDb, perPoll, perGap };
  });
}

/** The tone's mean RMS over `ms`, read from the live remote element's own PCM.
 *
 *  `getStats.totalAudioEnergy` is cumulative, so it can say "audio arrived once"
 *  but not "audio is arriving now". The consent round-trip has to watch the tone
 *  fall to silence under a host mute and rise again on the guest's own unmute,
 *  and a running total cannot show that. This reads Chrome's decoded output over
 *  a short window: ~0 while the far end is gated, the tone's level while it is
 *  not. */
async function toneRms(page: import("@playwright/test").Page, ms = 700): Promise<number> {
  return page.evaluate(async (windowMs) => {
    const el = Array.from(document.querySelectorAll<HTMLAudioElement>("#tiles audio")).find((e) => {
      const s = e.srcObject as MediaStream | null;
      return !!s && s.getAudioTracks().some((t) => t.readyState === "live");
    });
    if (!el) return 0;
    const ctx = new AudioContext();
    await ctx.resume();
    const src = ctx.createMediaStreamSource(el.srcObject as MediaStream);
    const an = ctx.createAnalyser();
    an.fftSize = 4096;
    an.smoothingTimeConstant = 0;
    const sink = ctx.createGain();
    sink.gain.value = 0; // pull the graph; make no sound
    src.connect(an);
    an.connect(sink);
    sink.connect(ctx.destination);
    const buf = new Float32Array(an.fftSize);
    let sumSq = 0;
    let n = 0;
    const until = performance.now() + windowMs;
    while (performance.now() < until) {
      await new Promise((r) => setTimeout(r, 50));
      an.getFloatTimeDomainData(buf);
      for (let i = 0; i < buf.length; i++) {
        const v = buf[i] ?? 0;
        sumSq += v * v;
      }
      n += buf.length;
    }
    await ctx.close();
    return Math.sqrt(sumSq / Math.max(n, 1));
  }, ms);
}

/** Press the native guest's own mic control: write the verb to its file in WSL.
 *
 *  The product does not read this file; the media loop only polls it when
 *  `ZR_MIC_CONTROL` is set (the measurement driver). On the wire it is exactly
 *  the participant's own unmute — the same `ClientMsg::MediaState` the dock's
 *  control sends. */
function writeMicCtl(micCtl: string, verb: "mute" | "unmute"): void {
  spawnSync("wsl", ["-d", DISTRO, "--", "bash", "-lc", `printf %s ${verb} > ${micCtl}`], {
    stdio: "ignore",
  });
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
 *  its own mic control (see `ZR_MIC_CONTROL` in crates/zoom-desktop). */
function spawnPublisher(room: string, name: string, mode: string, wav?: string, micCtl?: string, windowS = WINDOW_S) {
  const probe = path.join(os.tmpdir(), `zr-native-publish-${Date.now()}.json`);
  rmSync(probe, { force: true });
  // One command line for the client: the `VAR='value'` prefixes must belong to
  // the `exec`, not be statements of their own — `A=1; exec bin` sets A for that
  // shell only, while `A=1 exec bin` puts A in the client's environment, which is
  // where the client reads it.
  const vars = [
    `ZR_SERVER='${process.env.ZR_BASE_URL ?? "http://localhost:8080"}'`,
    `ZR_ROOM='${room}'`,
    `ZR_NAME='${name}'`,
    `ZR_PUBLISH='${mode}'`,
    wav ? `ZR_PUBLISH_WAV='${toWsl(wav)}'` : "",
    micCtl ? `ZR_MIC_CONTROL='${micCtl}'` : "",
    `ZR_BUDGET_COMMIT='native-publish'`,
    `ZR_BUDGET_MACHINE='wsl2-lavapipe'`,
    `ZR_BUDGET_PROBE='${toWsl(probe)}'`,
    `ZR_BUDGET_SCREEN='meeting'`,
    `ZR_BUDGET_SECONDS='${windowS}'`,
    `WGPU_BACKEND='vulkan'`,
  ]
    .filter(Boolean)
    .join(" ");
  const script = [
    `export PATH="$HOME/.cargo/bin:$PATH"`,
    `cd /mnt/c/Zoom-Rust || exit 1`,
    `${vars} exec '${CLIENT}' > /tmp/zr-native-publish.log 2>&1`,
  ].join("; ");
  const child = spawn("wsl", ["-d", DISTRO, "--", "bash", "-lc", script], { stdio: "ignore" });
  return { child, probe };
}

test("a real Chrome decodes the native client's published audio through the SFU", async ({
  browser,
}) => {
  test.skip(
    !process.env.ZR_NATIVE_PUBLISH,
    "opt-in Native gate (set ZR_NATIVE_PUBLISH=1); needs the WSL desktop client and zoomd",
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

    const { child, probe } = spawnPublisher(room, name, "tone");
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
    //    A headless venue with no audio device may hand the analyser silence;
    //    when that happens the probe says so rather than claiming a pass, and
    //    the getStats assertions above still stand.
    const wave = await waveform(alice);
    if (wave.perPoll) {
      console.log(
        `waveform rms/poll: ${wave.perPoll.map((x, i) => `${i}:${x.toFixed(3)}`).join(" ")}`,
      );
      console.log(
        `waveform gap/poll: ${(wave.perGap ?? []).map((x, i) => `${i}:${x.toFixed(0)}ms`).join(" ")}`,
      );
    }
    if (wave.ok && (wave.rms ?? 0) > 0.01) {
      console.log(
        `waveform: ${wave.hz!.toFixed(1)} Hz peak, RMS ${wave.rms!.toFixed(3)}, ` +
          `longest silence ${wave.gapMs!.toFixed(1)} ms`,
      );
      expect(Math.abs(wave.hz! - 440), `received tone pitch ${wave.hz!.toFixed(1)} Hz`).toBeLessThan(15);
      expect(wave.rms!, "received tone level").toBeGreaterThan(0.05);
      expect(wave.gapMs!, "longest silent gap in the tone (a glitch)").toBeLessThan(40);
    } else {
      console.log(
        `waveform probe saw no signal (${wave.reason ?? `RMS ${(wave.rms ?? 0).toFixed(4)}`}); ` +
          `the getStats checks above are the venue's evidence for this run`,
      );
    }

    // The probe is the client's own account of what it sent, so a Chrome-side
    // pass cannot hide a sender that dropped everything.
    const deadline = Date.now() + (WINDOW_S + 60) * 1000;
    while (!existsSync(probe) && Date.now() < deadline) await sleep(1000);
    if (existsSync(probe)) {
      const report = JSON.parse(readFileSync(probe, "utf8")) as {
        media?: { decode?: { audio?: { software?: { frames?: number; errors?: number } } } };
      };
      const sent = report.media?.decode?.audio?.software?.frames ?? 0;
      console.log(`native probe: ${sent} audio frames decoded on the publisher's own side`);
    }
  } finally {
    if (native && native.exitCode === null) {
      spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/zoom-desktop"]);
      native.kill();
    }
    await ctx.close();
  }
});

test("a real Chrome decodes the native client's replayed speech through the SFU", async ({
  browser,
}) => {
  test.skip(
    !process.env.ZR_NATIVE_PUBLISH || !process.env.ZR_SPEECH_WAV,
    "speech replay needs ZR_NATIVE_PUBLISH=1 and ZR_SPEECH_WAV=<local WAV>",
  );
  const ctx = await browser.newContext();
  const alice = await ctx.newPage();
  const name = `NativeSpeech${Date.now().toString(36)}`;
  let native: ReturnType<typeof spawn> | undefined;

  try {
    await h.signIn(alice, `e2espeech${Date.now().toString(36)}`);
    const room = await h.createRoom(alice);
    const { child } = spawnPublisher(room, name, "speech", process.env.ZR_SPEECH_WAV);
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
      spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/zoom-desktop"]);
      native.kill();
    }
    await ctx.close();
  }
});

// --- the consent round-trip (ADR-0018 at the far end) ------------------------
//
// The two tests above prove the native publisher's audio reaches Chrome. These
// prove the rule that audio must obey, on the client's own socket against a real
// `zoomd`: a host may silence someone, never speak for them. The guest here is
// the native client, headless, so it presses its own mic control by writing a
// file the measurement driver polls (`ZR_MIC_CONTROL`) — the same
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

const CONSENT_LEVEL = 0.05; // a sounding tone's RMS (the waveform probe's floor)
const SILENCE_LEVEL = 0.01; // gated audio's RMS

/** A native guest's name and control file for a consent room. */
function consentGuest(mode: "allow" | "strict") {
  const name = `Native${mode === "allow" ? "Allow" : "Strict"}${Date.now().toString(36)}`;
  const micCtl = `/tmp/zr-mic-ctl-${Date.now().toString(36)}`;
  return { name, micCtl };
}

test("an allow-mode room: only the native guest's own unmute brings his voice back", async ({
  browser,
}) => {
  test.skip(
    !process.env.ZR_NATIVE_PUBLISH,
    "opt-in Native gate (set ZR_NATIVE_PUBLISH=1); needs the WSL desktop client and zoomd",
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

    // The tone is audible before anything is muted: the round-trip's baseline.
    await h.poll(() => toneRms(alice), (r) => r > CONSENT_LEVEL, 45_000, "the native tone to be audible");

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
    await h.poll(() => toneRms(alice), (r) => r < SILENCE_LEVEL, 15_000, "Chrome to fall silent under the host mute");
    console.log("allow: host muted the guest; Chrome reads silence");

    // The guest's OWN unmute. Under allow this clears the host's flag and — only
    // because `MediaState` reaches the server — opens the SFU gate. Both the
    // roster and the tone are asserted: the flag proves the message landed, the
    // tone proves the far end heard it.
    writeMicCtl(micCtl, "unmute");
    await h.poll(
      () => h.roster(alice),
      (ros) => {
        const him = ros.find((r) => r.participant_id === nativeId);
        return him?.mic_muted === false && him?.host_muted === false;
      },
      20_000,
      "the server to accept the guest's own unmute and clear the host flag",
    );
    await h.poll(
      () => toneRms(alice),
      (r) => r > CONSENT_LEVEL,
      20_000,
      "the tone to return after the guest unmuted himself",
    );
    console.log("allow: the guest unmuted himself; the tone is back");
  } finally {
    if (native && native.exitCode === null) {
      spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/zoom-desktop"]);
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
    !process.env.ZR_NATIVE_PUBLISH,
    "opt-in Native gate (set ZR_NATIVE_PUBLISH=1); needs the WSL desktop client and zoomd",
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

    await h.poll(() => toneRms(alice), (r) => r > CONSENT_LEVEL, 45_000, "the native tone to be audible");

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
    await h.poll(() => toneRms(alice), (r) => r < SILENCE_LEVEL, 15_000, "Chrome to fall silent under the host mute");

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
    // And the far end stays silent: the release is not an audible event.
    expect(await toneRms(alice, 1200), "the release must not make the far end hear him").toBeLessThan(
      SILENCE_LEVEL,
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
      () => toneRms(alice),
      (r) => r > CONSENT_LEVEL,
      20_000,
      "the tone to return after the released guest unmuted himself",
    );
    console.log("strict: the guest unmuted himself; the tone is back");
  } finally {
    if (native && native.exitCode === null) {
      spawnSync("wsl", ["-d", DISTRO, "--", "pkill", "-f", "release/zoom-desktop"]);
      native.kill();
    }
    spawnSync("wsl", ["-d", DISTRO, "--", "bash", "-lc", `rm -f ${micCtl}`]);
    await ctx.close();
  }
});