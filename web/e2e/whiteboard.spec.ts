// Gate - whiteboard (Wave 4, Turn 2): the board opens over the publisher data
// channels (three Pub channels, none on Sub), committed objects cross the
// room with durable (author, localSeq) ids, the laser fades after 700 ms,
// the eraser and per-author undo remove exactly the targeted object, pages
// stay in sync, and a late joiner reassembles the snapshot. No sleeps:
// every wait polls observable hook state (window.__or.wb).

import { test, expect, type Page } from "@playwright/test";
import * as h from "./helpers";

type Ctx = { pair: h.Pair; close: () => Promise<void> };

let fixture: Ctx;
let penTargetId = "";

const ids = (list: h.WbObject[]): string[] => list.map(h.wbObjectId).sort();

async function openBoth(alice: Page, bob: Page): Promise<void> {
  await h.wbOpen(alice);
  await h.wbOpen(bob);
  await h.poll(() => h.wbSnapshot(alice), (s) => s.state.open, 15_000, "alice: board open");
  await h.poll(() => h.wbSnapshot(bob), (s) => s.state.open, 15_000, "bob: board open");
}

test.describe.serial("whiteboard", () => {
  test.beforeAll(async ({ browser }) => {
    const pair = await h.twoPersonRoom(browser);
    fixture = { pair, close: pair.close };
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  test("both pages open the whiteboard and see three publisher channels and no subscriber channels", async () => {
    const { alice, bob } = fixture.pair;
    await openBoth(alice, bob);
    await expect(alice.locator("#wb-panel")).toBeVisible();
    await expect(bob.locator("#wb-panel")).toBeVisible();
    for (const [who, page] of [
      ["alice", alice],
      ["bob", bob],
    ] as const) {
      await h.poll(
        () => h.chanState(page),
        (s) => s.pub.length === 3 && s.pub.every((c) => c.readyState === "open"),
        15_000,
        who + ": publisher channels open",
      );
      expect(await h.subChannelCount(page), who + ": subscriber channels").toBe(0);
    }
  });

  test("pen, rectangle, arrow and text drawn by Alice arrive on Bob with matching ids", async () => {
    const { alice, bob, aliceId } = fixture.pair;
    const aliceAuthor = h.fnv1a64(aliceId).toString();

    await h.wbSetTool(alice, "pen");
    await h.wbDrawStroke(alice, [
      { x: 0.15, y: 0.2 },
      { x: 0.25, y: 0.3 },
      { x: 0.35, y: 0.4 },
    ]);
    await h.wbDrawRect(
      alice,
      { x: 0.55, y: 0.15 },
      { x: 0.8, y: 0.45 },
    );
    await h.wbDrawArrow(
      alice,
      { x: 0.15, y: 0.7 },
      { x: 0.45, y: 0.85 },
    );
    await h.wbAddText(alice, "Hello WB", { x: 0.6, y: 0.65 });

    // Alice's optimistic commits land under durable ids first...
    const aliceSnap = await h.poll(
      () => h.wbSnapshot(alice),
      (s) => s.objects.length >= 4,
      15_000,
      "alice: four objects committed",
    );
    const aliceIds = ids(aliceSnap.objects);
    const pen = aliceSnap.objects.find((o) => o.kind === "freehand");
    expect(pen, "alice has the pen object").toBeDefined();
    penTargetId = h.wbObjectId(pen as h.WbObject);
    expect(aliceSnap.objects.every((o) => o.author === aliceAuthor)).toBe(true);

    // ...then the same ids, authors and kinds arrive on Bob via commit broadcasts.
    const bobSnap = await h.poll(
      () => h.wbSnapshot(bob),
      (s) => JSON.stringify(ids(s.objects)) === JSON.stringify(aliceIds),
      15_000,
      "bob: alice's four objects received with matching ids",
    );
    const kinds = bobSnap.objects.map((o) => o.kind).sort();
    expect(kinds).toEqual(["arrow", "freehand", "rect", "text"]);
    expect(bobSnap.objects.every((o) => o.author === aliceAuthor)).toBe(true);

    // The export renders the sheet to a real PNG (magic bytes in base64).
    const png = await h.wbExportPng(alice);
    expect(png.length).toBeGreaterThan(1000);
    expect(png.base64.startsWith("iVBOR")).toBe(true);
  });

  test("the laser pointer appears on Bob and fades back to zero", async () => {
    const { alice, bob } = fixture.pair;
    await h.wbMoveLaser(alice, { x: 0.4, y: 0.5 });
    await h.wbMoveLaser(alice, { x: 0.5, y: 0.5 });
    await h.wbMoveLaser(alice, { x: 0.55, y: 0.5 });
    await h.poll(() => h.wbSnapshot(bob), (s) => s.lasers > 0, 10_000, "bob: alice's laser visible");
    // No further moves: the 700 ms fade (poll cadence 400 ms) must take it to 0.
    await h.poll(
      () => h.wbSnapshot(bob),
      (s) => s.lasers === 0,
      10_000,
      "bob: laser faded to zero",
    );
  });

  test("the eraser removes the target object on both pages", async () => {
    const { alice, bob } = fixture.pair;
    expect(penTargetId, "pen target captured").not.toBe("");
    // Bob erases Alice's pen stroke at its midpoint (0.25, 0.3).
    await h.wbEraseAt(bob, { x: 0.25, y: 0.3 });
    for (const [who, page] of [
      ["alice", alice],
      ["bob", bob],
    ] as const) {
      await h.poll(
        () => h.wbSnapshot(page),
        (s) => !s.objects.some((o) => h.wbObjectId(o) === penTargetId),
        15_000,
        who + ": pen object erased",
      );
    }
  });

  test("undo removes only the undoing author's own object", async () => {
    const { alice, bob } = fixture.pair;
    const beforeAlice = ids((await h.wbSnapshot(alice)).objects);
    const beforeBob = ids((await h.wbSnapshot(bob)).objects);

    await h.wbSetTool(alice, "pen");
    await h.wbDrawStroke(alice, [
      { x: 0.1, y: 0.85 },
      { x: 0.2, y: 0.8 },
    ]);
    await h.wbSetTool(bob, "pen");
    await h.wbDrawStroke(bob, [
      { x: 0.7, y: 0.85 },
      { x: 0.8, y: 0.8 },
    ]);

    const aliceAfter = await h.poll(
      () => h.wbSnapshot(alice),
      (s) => s.objects.length === beforeAlice.length + 2,
      15_000,
      "alice: both new strokes present",
    );
    const aliceNew = aliceAfter.objects.find((o) => !beforeAlice.includes(h.wbObjectId(o)));
    const bobNew = aliceAfter.objects.find((o) => !beforeBob.includes(h.wbObjectId(o)) && o.author !== aliceNew?.author);
    expect(aliceNew, "alice's new stroke").toBeDefined();
    expect(bobNew, "bob's new stroke").toBeDefined();
    const aliceStrokeId = h.wbObjectId(aliceNew as h.WbObject);
    const bobStrokeId = h.wbObjectId(bobNew as h.WbObject);
    await h.poll(
      () => h.wbSnapshot(bob),
      (s) => s.objects.some((o) => h.wbObjectId(o) === aliceStrokeId) && s.objects.some((o) => h.wbObjectId(o) === bobStrokeId),
      15_000,
      "bob: both new strokes received",
    );

    // Alice undoes: only her stroke goes, on both pages; Bob's survives.
    await alice.evaluate(() => window.__or.wb.undo());
    for (const [who, page] of [
      ["alice", alice],
      ["bob", bob],
    ] as const) {
      await h.poll(
        () => h.wbSnapshot(page),
        (s) =>
          !s.objects.some((o) => h.wbObjectId(o) === aliceStrokeId) &&
          s.objects.some((o) => h.wbObjectId(o) === bobStrokeId),
        15_000,
        who + ": undo removed only alice's stroke",
      );
    }

    // Redo brings her stroke back under a fresh id (a re-commit never
    // reuses a sequence), everywhere; Bob's stroke is untouched.
    const aliceAuthor = String(aliceNew?.author);
    const afterUndo = await h.wbSnapshot(alice);
    const aliceCountAfterUndo = afterUndo.objects.filter((o) => String(o.author) === aliceAuthor).length;
    await alice.evaluate(() => window.__or.wb.redo());
    for (const [who, page] of [
      ["alice", alice],
      ["bob", bob],
    ] as const) {
      await h.poll(
        () => h.wbSnapshot(page),
        (s) =>
          s.objects.filter((o) => String(o.author) === aliceAuthor).length === aliceCountAfterUndo + 1 &&
          s.objects.some((o) => h.wbObjectId(o) === bobStrokeId),
        15_000,
        who + ": redo restored alice's stroke under a fresh id",
      );
    }
  });

  test("adding and switching pages stays in sync", async () => {
    const { alice, bob } = fixture.pair;
    const base = (await h.wbSnapshot(alice)).pages.pageCount;

    await alice.evaluate(() => window.__or.wb.addPage());
    for (const [who, page] of [
      ["alice", alice],
      ["bob", bob],
    ] as const) {
      await h.poll(
        () => h.wbSnapshot(page),
        (s) => s.pages.pageCount === base + 1,
        15_000,
        who + ": page added",
      );
    }

    const newPage = base; // 0-based index of the page just added
    await alice.evaluate((p) => window.__or.wb.selectPage(p), newPage);
    for (const [who, page] of [
      ["alice", alice],
      ["bob", bob],
    ] as const) {
      await h.poll(
        () => h.wbSnapshot(page),
        (s) => s.pages.activePage === newPage,
        15_000,
        who + ": switched to the new page",
      );
    }

    // A stroke on the new page is visible there, and only there.
    await h.wbSetTool(bob, "pen");
    await h.wbDrawStroke(bob, [
      { x: 0.3, y: 0.3 },
      { x: 0.4, y: 0.4 },
    ]);
    const onNewPage = await h.poll(
      () => h.wbSnapshot(alice),
      (s) => s.objects.some((o) => o.page === newPage),
      15_000,
      "alice: bob's stroke on the new page received",
    );
    const page2Stroke = onNewPage.objects.find((o) => o.page === newPage) as h.WbObject;

    await alice.evaluate(() => window.__or.wb.selectPage(0));
    for (const [who, page] of [
      ["alice", alice],
      ["bob", bob],
    ] as const) {
      await h.poll(
        () => h.wbSnapshot(page),
        (s) => s.pages.activePage === 0 && !s.objects.some((o) => h.wbObjectId(o) === h.wbObjectId(page2Stroke)),
        15_000,
        who + ": back on page 0, page-2 stroke not shown",
      );
    }
  });

  test("a late joiner receives the snapshot with the same pages and object ids", async ({ browser }) => {
    const { alice, room } = fixture.pair;
    const ctx = await browser.newContext();
    const carol = await ctx.newPage();
    try {
      const carolName = h.accountId("e2ewb");
      await h.signIn(carol, carolName);
      await h.joinRoom(carol, room);
      const aliceSnap = await h.wbSnapshot(alice);
      const aliceIds = ids(aliceSnap.objects);
      const expectedPages = aliceSnap.pages.pageCount;

      await h.wbOpen(carol);
      await h.poll(
        () => h.wbSnapshot(carol),
        (s) => s.pages.pageCount === expectedPages && s.state.activePage === aliceSnap.state.activePage,
        15_000,
        "carol: snapshot page count matches",
      );
      await h.poll(
        () => h.wbSnapshot(carol),
        (s) => JSON.stringify(ids(s.objects)) === JSON.stringify(aliceIds),
        15_000,
        "carol: snapshot object ids match alice's page",
      );
      await expect(carol.locator("#wb-panel")).toBeVisible();
    } finally {
      await ctx.close();
    }
  });
});