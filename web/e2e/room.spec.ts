// Gate 1 — two people, real UI, real Chrome, real encoders.
//
// alice registers, creates a room, bob registers and joins by id. The verdict
// is read from each page's own RTP counters and tile geometry: both encoded two
// simulcast rids, both decoded the other's video, both drew two tiles.

import { test, expect, Browser, Page } from "@playwright/test";
import * as h from "./helpers";

async function joinPair(browser: Browser): Promise<{ room: string; a: Page; b: Page; close: () => Promise<void> }> {
  const ctxA = await browser.newContext();
  const ctxB = await browser.newContext();
  const a = await ctxA.newPage();
  const b = await ctxB.newPage();

  await h.register(a, h.accountId("e2ea"), "password123");
  const room = await h.createRoom(a);
  await h.register(b, h.accountId("e2eb"), "password456");
  await h.joinRoom(b, room);

  return {
    room,
    a,
    b,
    close: async () => {
      await ctxA.close();
      await ctxB.close();
    },
  };
}

const sumFrames = (s: h.SubStats | null) => (s?.video ?? []).reduce((n, v) => n + v.frames, 0);
const sumEncoded = (p: h.PubStat[]) => p.reduce((n, v) => n + v.frames, 0);

test("two participants: both encode two rids and decode the other's video", async ({ browser }) => {
  const pair = await joinPair(browser);
  try {
    const report: Record<string, unknown> = { room: pair.room };

    for (const [name, page] of [
      ["alice", pair.a],
      ["bob", pair.b],
    ] as const) {
      // Wait for the media to actually settle, then judge.
      const settled = await h.poll(
        async () => ({
          tiles: await h.tiles(page),
          sub: await h.subStats(page),
          pub: await h.pubStats(page),
        }),
        (s) => s.tiles.length >= 2 && sumFrames(s.sub) >= 50 && sumEncoded(s.pub) >= 100,
        60_000,
        `${name}: 2 tiles + 50 decoded frames + 100 encoded frames`,
      );

      const ros = await h.roster(page);
      const remote = settled.tiles.filter((t) => t.id.startsWith("tile-remote") && t.w > 0);
      report[name] = {
        tiles: settled.tiles,
        roster: ros.map((r) => `${r.user_id}/${r.role}`),
        encoded: settled.pub,
        decoded: settled.sub.video,
      };

      expect(settled.tiles.length, `${name}: tiles`).toBe(2);
      expect(remote.length, `${name}: a remote tile with a decoded picture`).toBeGreaterThan(0);
      expect(ros.length, `${name}: roster size`).toBe(2);
      expect(sumEncoded(settled.pub), `${name}: encoded frames`).toBeGreaterThanOrEqual(100);
      expect(sumFrames(settled.sub), `${name}: decoded frames`).toBeGreaterThanOrEqual(50);
      // Two simulcast encodings, by rid name — the SFU's layer vocabulary.
      const rids = settled.pub.map((p) => p.rid).sort();
      expect(rids, `${name}: simulcast rids`).toEqual(["h", "q"]);
    }

    console.log(JSON.stringify(report, null, 2));
  } finally {
    await pair.close();
  }
});

// The real-hardware shape of the "guest sees fewer tiles" report: two windows
// on one machine, one physical camera. Chrome fails the second getUserMedia
// with NotReadableError. Before this test existed the failure was an unhandled
// rejection inside a floating promise: the room view opened with no local tile
// and no message, which is indistinguishable from "the other side is not
// sending". The invariant asserted here is the one a person can see: the
// degraded window says why, stays in the room, and still receives.
test("a window whose capture fails says so, stays in the room, and still receives", async ({
  browser,
}) => {
  const ctxA = await browser.newContext();
  const ctxB = await browser.newContext();
  const a = await ctxA.newPage();
  const b = await ctxB.newPage();
  await ctxB.addInitScript(() => {
    // Exactly what a busy/exclusive camera produces.
    navigator.mediaDevices.getUserMedia = () =>
      Promise.reject(new DOMException("Could not start video source", "NotReadableError"));
  });
  try {
    await h.register(a, h.accountId("e2ea"), "password123");
    const room = await h.createRoom(a);
    await h.register(b, h.accountId("e2eb"), "password456");
    await h.joinRoom(b, room);

    // The degraded window: an explicit error, a usable room, the peer's video.
    const cap = await h.poll(
      () => h.capture(b),
      (c) => c.error !== null,
      20_000,
      "bob's capture failure to be reported to him",
    );
    expect(cap.error, "the failure names the cause").toContain("NotReadableError");
    expect(cap.video, "no local video track").toBe(false);
    const said = await b.textContent("#room-error");
    expect(said ?? "", "the room view explains the silence").toMatch(/no local capture/i);

    const bSees = await h.poll(
      () => h.tiles(b),
      (t) => t.some((x) => x.id.startsWith("tile-remote") && x.w > 0),
      30_000,
      "bob seeing alice's video without a camera of his own",
    );
    expect(bSees.length, "bob: only alice's tile, no local tile").toBe(1);
    // And he can still hear her (the audio gate is the full proof; this is the
    // degraded-path half of it).
    const bHeard = await h.poll(
      () => h.audioStats(b),
      (s) => h.audioEnergy(s) > 0 && h.audioIn(s) > 0,
      30_000,
      "bob decoding alice's audio while publishing nothing",
    );
    expect(h.audioEnergy(bHeard), "bob's decoded audio energy").toBeGreaterThan(0);

    // Alice: her own tile plus a placeholder for bob's m-line. A recvonly
    // m-line yields a live track at negotiation even when the peer publishes
    // nothing, so the tile exists with no picture — what must NOT appear is a
    // phantom remote picture.
    await a.waitForTimeout(2_000);
    const aAfter = await h.tiles(a);
    const aLocal = aAfter.filter((t) => t.id === "tile-local");
    const aRemote = aAfter.filter((t) => t.id.startsWith("tile-remote"));
    expect(aLocal.length, "alice sees her own camera").toBe(1);
    expect(aLocal[0]?.w ?? 0, "her own picture is live").toBeGreaterThan(0);
    expect(aRemote.length, "alice has a placeholder for bob's m-line").toBe(1);
    expect(aRemote[0]?.w ?? -1, "no picture arrives from a peer that publishes nothing").toBe(0);

    console.log(
      `PASS: degraded window reports "${cap.error}", keeps 1 remote tile, decodes alice's audio; ` +
        `alice sees her own picture and bob's empty placeholder`,
    );
  } finally {
    await ctxA.close();
    await ctxB.close();
  }
});