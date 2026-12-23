// Gate - screen annotation (Phase 3B): annotation starts with the presenter's
// share (view-only), a viewer's draw is refused while allow is off, the
// presenter's grant unlocks it, a viewer's rectangle crosses the room with
// durable (author, seq) ids, Clear viewers removes only the viewers' objects,
// a late joiner reassembles the snapshot, and stopping the share takes the
// layer down everywhere. Every positive wait polls observable hook state
// (window.__or.ann); the one negative proof uses a bounded quiet window
// because "no broadcast arrived" cannot be polled.
//
// The presenter is a real web presenter: getDisplayMedia is served a canvas
// stream (only the desktop picker is stood in for), so the share claim, the
// SFU's screen gate, the annotation share session, the permission checks and
// the data-channel fan-out are all production paths.

import { test, expect, Browser } from "@playwright/test";
import * as h from "./helpers";

test.use({ locale: "en-US" });

/** The same two-person room the other gates use, with the picker stubbed out. */
async function twoPersonRoomWithScreen(browser: Browser): Promise<h.Pair> {
  const ctxA = await browser.newContext();
  const ctxB = await browser.newContext();
  const alice = await ctxA.newPage();
  const bob = await ctxB.newPage();
  await h.installFakeDisplay(alice);
  await h.installFakeDisplay(bob);

  const aliceName = h.accountId("e2eaa");
  const bobName = h.accountId("e2eab");
  await h.signIn(alice, aliceName);
  const room = await h.createRoom(alice);
  await h.signIn(bob, bobName);
  await h.joinRoom(bob, room);

  return {
    room,
    alice,
    bob,
    aliceName,
    bobName,
    aliceId: await h.pidOf(alice, aliceName),
    bobId: await h.pidOf(alice, bobName),
    close: async () => {
      await ctxA.close();
      await ctxB.close();
    },
  };
}

/** Sub-pixel layout rounding is the only slack allowed in geometry. */
function expectClose(actual: number, expected: number, what: string): void {
  expect(Math.abs(actual - expected), `${what}: ${actual} vs ${expected}`).toBeLessThan(1.5);
}

test.describe.serial("screen annotation", () => {
  let pair: h.Pair;
  let bobAuthor = "";

  test.beforeAll(async ({ browser }) => {
    pair = await twoPersonRoomWithScreen(browser);
    bobAuthor = h.fnv1a64(pair.bobId).toString();
  });

  test.afterAll(async () => {
    await pair?.close();
  });

  test("the presenter's share starts the annotation layer view-only, sized to the picture", async () => {
    const { alice, bob } = pair;
    await alice.click("#b-screen");
    await expect(alice.locator("#b-screen")).toHaveAttribute("aria-pressed", "true");

    for (const [who, page] of [
      ["alice", alice],
      ["bob", bob],
    ] as const) {
      const snap = await h.poll(
        () => h.annSnapshot(page),
        (s) => s.state.active && s.rect !== null,
        40_000,
        who + ": annotation layer active over the screen",
      );
      expect(snap.state.shareSession, who + ": a real share session").toBeGreaterThanOrEqual(1);
      expect(snap.state.allow, who + ": viewer annotation starts off").toBe(false);

      // The picture rect is the video's own contain rect, not the tile's box:
      // an overlay that ignored the letterbox would draw in the black margins.
      const expected = await h.videoContainRect(page);
      const rect = snap.rect;
      expect(rect, who + ": annotation rect").not.toBeNull();
      expect(expected, who + ": screen picture").not.toBeNull();
      if (rect === null || expected === null) throw new Error(who + ": geometry missing");
      expectClose(rect.x, expected.x, who + ": rect.x");
      expectClose(rect.y, expected.y, who + ": rect.y");
      expectClose(rect.w, expected.w, who + ": rect.w");
      expectClose(rect.h, expected.h, who + ": rect.h");
    }

    // The controls follow the role: the presenter never gets viewer-draw
    // verbs on Web, the viewer a quiet view-only pill instead of a dead toolbar.
    await expect(pair.alice.locator(".ann-presenter")).toHaveCount(0);
    // Scoped to the annotation bar: the whiteboard's own lock button keeps the
    // "Allow participants to draw" label elsewhere in the room.
    await expect(
      pair.alice.locator(".ann-bar").getByText("Allow participants to draw"),
    ).toHaveCount(0);
    await expect(pair.alice.locator(".ann-bar").getByText("Clear viewers")).toHaveCount(0);
    await expect(pair.alice.locator(".ann-viewonly")).toBeHidden();
    await expect(pair.bob.locator(".ann-viewonly")).toBeVisible();
    await expect(pair.bob.locator(".ann-viewer")).toBeHidden();
  });

  test("a viewer cannot draw while the presenter has not allowed it", async () => {
    const { alice, bob } = pair;
    const before = (await h.annSnapshot(alice)).state.objectCount;
    expect(before, "nothing committed yet").toBe(0);
    await bob.evaluate(() => window.__or.ann.drawRectStroke());
    // The refusal is local, so no frame will ever arrive to poll for: a
    // bounded quiet window is the only honest proof of a negative.
    await bob.waitForTimeout(1000);
    expect((await h.annSnapshot(bob)).state.objectCount, "bob: nothing committed").toBe(0);
    expect((await h.annSnapshot(alice)).state.objectCount, "alice: nothing received").toBe(before);
  });

  test("the presenter allows viewer annotation and the viewer unlocks", async () => {
    const { alice, bob } = pair;
    await alice.evaluate(() => window.__or.ann.setAllow(true));
    await h.poll(() => h.annState(bob), (s) => s.allow, 15_000, "bob: annotation allowed");
    expect((await h.annState(alice)).allow, "alice: own toggle applied").toBe(true);
    await expect(bob.locator(".ann-viewer")).toBeVisible();
    await expect(bob.locator(".ann-viewonly")).toBeHidden();
  });

  test("a viewer's rectangle crosses the room to the presenter", async () => {
    const { alice, bob } = pair;
    await bob.evaluate(() => window.__or.ann.drawRectStroke());
    const onAlice = await h.poll(
      () => h.annSnapshot(alice),
      (s) => s.objects.length === 1,
      15_000,
      "alice: the viewer's annotation received",
    );
    const got = onAlice.objects[0] as h.AnnObject;
    expect(got.author, "the SFU stamps the viewer's author id").toBe(bobAuthor);
    expect(got.tool).toBe("rect");
    const onBob = await h.annSnapshot(bob);
    expect(onBob.objects.length, "bob: his own object is shown optimistically").toBe(1);
    expect(h.annObjectId(onBob.objects[0] as h.AnnObject)).toBe(h.annObjectId(got));
  });

  test("Clear viewers removes the viewer's objects and keeps the presenter's", async () => {
    const { alice, bob } = pair;
    await alice.evaluate(() => window.__or.ann.drawRectStroke());
    const aliceAuthor = h.fnv1a64(pair.aliceId).toString();
    for (const [who, page] of [
      ["alice", alice],
      ["bob", bob],
    ] as const) {
      await h.poll(
        () => h.annSnapshot(page),
        (s) => s.objects.length === 2,
        15_000,
        who + ": both authors' objects are present",
      );
    }

    await alice.evaluate(() => window.__or.ann.clearViewers());
    for (const [who, page] of [
      ["alice", alice],
      ["bob", bob],
    ] as const) {
      const snap = await h.poll(
        () => h.annSnapshot(page),
        (s) => s.objects.length === 1 && s.objects.every((o) => o.author === aliceAuthor),
        15_000,
        who + ": only the presenter's object survives Clear viewers",
      );
      expect(snap.state.objectCount).toBe(1);
    }
  });

  test("a late joiner receives the annotation state and snapshot", async ({ browser }) => {
    const { alice, room } = pair;
    const expected = await h.annState(alice);
    const ctx = await browser.newContext();
    const carol = await ctx.newPage();
    try {
      await h.signIn(carol, h.accountId("e2eaa2"));
      await h.joinRoom(carol, room);
      const got = await h.poll(
        () => h.annState(carol),
        (s) => s.active && s.shareSession === expected.shareSession && s.objectCount === expected.objectCount,
        20_000,
        "carol: snapshot state and object count match",
      );
      expect(got.allow, "carol: the allow flag rides the snapshot state").toBe(true);
      const carolIds = (await h.annObjects(carol)).map(h.annObjectId).sort();
      const aliceIds = (await h.annObjects(alice)).map(h.annObjectId).sort();
      expect(carolIds).toEqual(aliceIds);
    } finally {
      await ctx.close();
    }
  });

  test("stopping the share takes the annotation layer down everywhere", async () => {
    const { alice, bob } = pair;
    await alice.click("#b-screen");
    await expect(alice.locator("#b-screen")).toHaveAttribute("aria-pressed", "false");
    for (const [who, page] of [
      ["alice", alice],
      ["bob", bob],
    ] as const) {
      await h.poll(() => h.annState(page), (s) => !s.active, 20_000, who + ": annotation layer inactive");
      await expect.poll(() => h.annRect(page), { timeout: 20_000 }).toBeNull();
    }
  });
});
