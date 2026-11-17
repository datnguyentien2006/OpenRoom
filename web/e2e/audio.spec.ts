// Gate 4 — audio, in both directions. Added after the manual pass found the
// call silent on real hardware while every existing assertion stayed green.
//
// Why the old gate was blind to it: `room.spec.ts` and `ridswitch.spec.ts`
// asserted only video (encoded rids, decoded frames, tile sizes) plus the SFU's
// server-side counters. "The SFU forwarded N audio writes" is a statement about
// the server, not about anyone hearing anything, and it was true the whole time
// the call was silent. Nothing looked at the receiver's audio stats, and nothing
// could: there was no audio hook on the page.
//
// This spec asserts the whole chain, from both ends:
//
//   1. publisher  — its `outbound-rtp` audio is sending packets;
//   2. SFU        — it received that audio and forwarded it to the subscriber
//                   (`per_pub.audio_frames`, `per_sub.sent_audio`);
//   3. subscriber — `inbound-rtp` audio received packets AND decoded audio:
//                   `totalSamplesReceived` and `totalAudioEnergy` grow (energy
//                   is accumulated from decoded samples, so it cannot move
//                   without real audio arriving). Concealment stays bounded;
//   4. playback   — a live, unmuted, unpaused, non-zero-volume element holds the
//                   remote audio track.
//
// Freshly measured truth about (3): with no element holding the track, Chrome
// does not decode at all — samples and energy stay at exactly 0 while packets
// keep arriving. So (3) plus (4) together are the real "audio works".
//
// The input is the checked-in 440 Hz fixture `web/e2e/fixtures/tone.wav`, played
// by Chrome's fake capture device (`--use-file-for-fake-audio-capture`, set up
// by scripts/e2e.ps1).

import { test, expect } from "@playwright/test";
import * as h from "./helpers";

/** Half a second of 48 kHz audio: small enough to arrive fast, real enough that
 * a stuck counter cannot fake it. */
const WINDOW = 24_000;
const SAMPLES_PER_SEC = 48_000;

type Side = {
  name: string;
  packetsSent: number;
  packetsIn: number;
  energy: number;
  samples: number;
  concealed: number;
  playing: h.AudioStats["elements"];
  receivers: h.AudioStats["receivers"];
};

const snapshot = async (page: import("@playwright/test").Page, name: string): Promise<Side> => {
  const a = await h.audioStats(page);
  return {
    name,
    packetsSent: h.audioOut(a),
    packetsIn: h.audioIn(a),
    energy: h.audioEnergy(a),
    samples: h.audioSamples(a),
    concealed: h.audioConcealed(a),
    playing: a.elements,
    receivers: a.receivers,
  };
};

/** The element actually playing the far end's audio, if any. */
const playingAudio = (s: Side) =>
  s.playing.find(
    (e) => e.kinds.includes("audio") && e.live > 0 && !e.muted && !e.paused && e.volume > 0,
  );

const dump = (a: Side, b: Side, sfu: h.SfuStats) =>
  `\n  alice: ${JSON.stringify(a)}\n  bob: ${JSON.stringify(b)}` +
  `\n  sfu per_sub: ${JSON.stringify(sfu.per_sub)}` +
  `\n  sfu per_pub: ${JSON.stringify(sfu.per_pub)}` +
  `\n  (an element listed without a live audio track is a playback bug, not a transport bug)`;

test("audio is decoded and played in BOTH directions (tone in, energy out)", async ({ browser }) => {
  const pair = await h.twoPersonRoom(browser);
  const { alice, bob, aliceUser, bobUser } = pair;

  try {
    // Settle first. At t≈0 the publishers are still registering with the SFU and
    // `per_pub`/`per_sub` are a race, not a measurement (this bit the gate on its
    // first run: it read a stale session and reported 0 writes while audio was
    // demonstrably decoding).
    const settled = await h
      .poll(
        async () => ({
          sfu: await h.sfuStats(alice),
          a: await snapshot(alice, "alice"),
          b: await snapshot(bob, "bob"),
        }),
        (s) =>
          h.pubAudioFrames(s.sfu, aliceUser) > 0 &&
          h.pubAudioFrames(s.sfu, bobUser) > 0 &&
          h.subAudioWrites(s.sfu, aliceUser) > 0 &&
          h.subAudioWrites(s.sfu, bobUser) > 0 &&
          s.a.packetsIn > 0 &&
          s.b.packetsIn > 0,
        30_000,
        "the SFU forwarding audio in both directions",
      )
      .catch(async (e: Error) => {
        throw new Error(
          `${e.message}${dump(await snapshot(alice, "alice"), await snapshot(bob, "bob"), await h.sfuStats(alice))}`,
        );
      });

    const sentA0 = h.subAudioWrites(settled.sfu, aliceUser);
    const sentB0 = h.subAudioWrites(settled.sfu, bobUser);
    const a0 = settled.a;
    const b0 = settled.b;
    console.log(
      `baseline: alice sent ${a0.packetsSent} pkts, received ${a0.packetsIn}, decoded ${a0.samples} samples ` +
        `(${a0.energy.toExponential(2)} energy); bob sent ${b0.packetsSent} pkts, received ${b0.packetsIn}, ` +
        `decoded ${b0.samples} samples (${b0.energy.toExponential(2)}); ` +
        `sfu audio from alice=${h.pubAudioFrames(settled.sfu, aliceUser)} bob=${h.pubAudioFrames(settled.sfu, bobUser)}, ` +
        `writes to alice=${sentA0} bob=${sentB0}`,
    );

    // Measure growth over the settle point. Both directions together: a one-way
    // failure surfaces as a timeout with the full state, never as a pass.
    const both = await h
      .poll(
        async () => ({
          a: await snapshot(alice, "alice"),
          b: await snapshot(bob, "bob"),
          sfu: await h.sfuStats(alice),
        }),
        (s) =>
          s.a.samples > a0.samples + WINDOW &&
          s.b.samples > b0.samples + WINDOW &&
          s.a.energy > a0.energy &&
          s.b.energy > b0.energy,
        30_000,
        "half a second of decoded audio in both directions",
      )
      .catch(async (e: Error) => {
        throw new Error(
          `${e.message}${dump(await snapshot(alice, "alice"), await snapshot(bob, "bob"), await h.sfuStats(alice))}`,
        );
      });

    const { a, b, sfu } = both;
    const sentA1 = h.subAudioWrites(sfu, aliceUser);
    const sentB1 = h.subAudioWrites(sfu, bobUser);
    const pubA = h.pubAudioFrames(sfu, aliceUser);
    const pubB = h.pubAudioFrames(sfu, bobUser);

    console.log(
      `after ${((a.samples - a0.samples) / SAMPLES_PER_SEC).toFixed(1)}s: ` +
        `alice: ${a.packetsSent} pkts sent / ${a.packetsIn} in, +${a.samples - a0.samples} samples decoded, ` +
        `energy ${a.energy.toExponential(2)}, concealed ${a.concealed}, playing=[${playingAudio(a)?.id ?? "NONE"}]; ` +
        `bob: ${b.packetsSent} pkts sent / ${b.packetsIn} in, +${b.samples - b0.samples} samples decoded, ` +
        `energy ${b.energy.toExponential(2)}, concealed ${b.concealed}, playing=[${playingAudio(b)?.id ?? "NONE"}]; ` +
        `sfu: audio from alice=${pubA} bob=${pubB}, writes to alice=${sentA1} (+${sentA1 - sentA0}) ` +
        `bob=${sentB1} (+${sentB1 - sentB0})`,
    );

    // 1. Publisher: real packets left the encoder in both windows.
    expect(a.packetsSent, "alice's microphone is sending audio").toBeGreaterThan(0);
    expect(b.packetsSent, "bob's microphone is sending audio").toBeGreaterThan(0);

    // 2. SFU: audio arrived from both publishers and was written to both
    //    subscribers (a mid-mapping bug shows as one of these standing still).
    expect(pubA, "SFU audio frames received from alice").toBeGreaterThan(0);
    expect(pubB, "SFU audio frames received from bob").toBeGreaterThan(0);
    expect(sentA1, "SFU audio writes to alice").toBeGreaterThan(sentA0);
    expect(sentB1, "SFU audio writes to bob").toBeGreaterThan(sentB0);

    // 3. Subscriber: audio was received AND decoded, on both sides.
    expect(a.packetsIn, "alice received audio packets").toBeGreaterThan(0);
    expect(b.packetsIn, "bob received audio packets").toBeGreaterThan(0);
    expect(a.samples, "alice decoded audio samples").toBeGreaterThan(a0.samples + WINDOW);
    expect(b.samples, "bob decoded audio samples").toBeGreaterThan(b0.samples + WINDOW);
    expect(a.energy, "alice's decoded audio has energy").toBeGreaterThan(a0.energy);
    expect(b.energy, "bob's decoded audio has energy").toBeGreaterThan(b0.energy);
    expect(a.energy, "alice inbound audio is not silence").toBeGreaterThan(0);
    expect(b.energy, "bob inbound audio is not silence").toBeGreaterThan(0);
    // Concealment is allowed (jitter buffer) but not a storm.
    expect(a.concealed / Math.max(a.samples, 1), "alice concealed-sample share").toBeLessThan(0.25);
    expect(b.concealed / Math.max(b.samples, 1), "bob concealed-sample share").toBeLessThan(0.25);

    // 4. Playback: the track is attached to something that can actually play it.
    expect(playingAudio(a)?.id, "alice has a playing audio element").toBeTruthy();
    expect(playingAudio(b)?.id, "bob has a playing audio element").toBeTruthy();
    const recvA = a.receivers.filter((r) => r.kind === "audio");
    const recvB = b.receivers.filter((r) => r.kind === "audio");
    expect(recvA.length, "alice has a remote audio receiver").toBeGreaterThan(0);
    expect(recvB.length, "bob has a remote audio receiver").toBeGreaterThan(0);
    expect(
      recvA.every((r) => r.readyState === "live" && !r.muted),
      "alice's receiver tracks are live",
    ).toBe(true);
    expect(
      recvB.every((r) => r.readyState === "live" && !r.muted),
      "bob's receiver tracks are live",
    ).toBe(true);

    console.log(
      `PASS: both directions — alice decoded ${a.samples - a0.samples} samples ` +
        `(${((a.samples - a0.samples) / SAMPLES_PER_SEC).toFixed(1)}s) with energy ${a.energy.toExponential(2)}, ` +
        `bob decoded ${b.samples - b0.samples} samples with energy ${b.energy.toExponential(2)}; ` +
        `SFU wrote +${sentA1 - sentA0} / +${sentB1 - sentB0} audio frames; ` +
        `both play via a live unmuted element`,
    );
  } finally {
    await pair.close();
  }
});
