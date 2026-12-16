// Gate 4 - reactions (Wave 4): the data channels open on both legs, one
// gesture crosses the SFU, is attributed by its sender's FNV id, draws on the
// sender's tile and expires; a rapid burst stays bounded by the server's
// per-sender limiter. No sleeps: every wait is a poll of observable state.

import { test, expect } from "@playwright/test";
import * as h from "./helpers";

type Ctx = { pair: h.Pair; close: () => Promise<void> };

let fixture: Ctx;

test.describe.serial("reactions", () => {
  test.beforeAll(async ({ browser }) => {
    const pair = await h.twoPersonRoom(browser);
    fixture = { pair, close: pair.close };
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  test("the three data channels open on both legs", async () => {
    const { alice, bob } = fixture.pair;
    // Both ends create all three channels before the exchange; or-rel is the
    // one reactions ride, so its open on alice's publisher leg and bob's
    // subscriber leg is the proof the SCTP association came up end to end.
    await h.poll(
      () => h.chanState(alice),
      (s) => s.pub.find((c) => c.label === "or-rel")?.readyState === "open",
      15_000,
      "alice: publisher or-rel open",
    );
    await h.poll(
      () => h.chanState(bob),
      (s) => s.sub.find((c) => c.label === "or-rel")?.readyState === "open",
      15_000,
      "bob: subscriber or-rel open",
    );
  });

  test("a heart crosses the room, is attributed, and expires", async () => {
    const { alice, bob, aliceId } = fixture.pair;
    await alice.click("#b-reaction");
    await expect(alice.locator("#reaction-picker")).toBeVisible();
    await expect(alice.locator("#b-reaction")).toHaveAttribute("aria-pressed", "true");
    await alice.click('#reaction-picker [data-reaction="3"]');
    // Sending closes the pill.
    await expect(alice.locator("#reaction-picker")).toBeHidden();

    // The badge is drawn on alice's tile in bob's window the moment the
    // broadcast lands; poll the DOM first because the badge lives only ~2.5 s.
    const badge = bob.locator(`#tiles > .tile[data-participant="${aliceId}"] .tile-reaction`);
    await h.poll(() => badge.count(), (n) => n > 0, 10_000, "bob: alice's heart badge drawn");

    // The accepted-broadcast log is the wire proof, and it outlives the badge:
    // the sender id is the FNV-1a-64 of alice's participant id.
    const received = await h.reactions(bob);
    const heart = received.find((r) => r.kind === 3);
    expect(heart, "bob accepted a heart broadcast").toBeDefined();
    expect(heart?.senderId).toBe(h.fnv1a64(aliceId).toString());

    // Expiry clears the badge (the overlay's TTL and the animation agree).
    await expect(badge).toHaveCount(0, { timeout: 5_000 });
  });

  test("a rapid burst is bounded by the server's limiter", async () => {
    const { alice, bob } = fixture.pair;
    const before = (await h.reactions(bob)).length;
    for (let i = 0; i < 5; i += 1) {
      await alice.click("#b-reaction");
      await alice.click('#reaction-picker [data-reaction="2"]');
    }
    // The limiter is the server's (burst 3, one token per 500 ms): the clicks
    // are ~50 ms apart, so most are dropped. At least one must land, and the
    // accepted count can never be the whole burst.
    await h.poll(
      () => h.reactions(bob),
      (list) => list.length > before,
      10_000,
      "bob: at least one clap of the burst arrived",
    );
    const received = (await h.reactions(bob)).length - before;
    expect(received).toBeGreaterThanOrEqual(1);
    expect(received).toBeLessThanOrEqual(4);
  });
});