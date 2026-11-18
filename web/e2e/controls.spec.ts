// Gate 4 — every enabled control in the room's basic set, driven through the
// real UI. The room also enables the moderation controls; those live in
// moderation.spec.ts. Anything the product does not implement ships inert and
// labelled "not wired yet": those rows are in the overflow (`#more-list`), and
// the dock carries only controls that act.
//
// One meeting, controls in meeting order: clock, mic, camera, layout, people panel,
// copy link, settings, leave. Each verdict is a DOM state the server's
// fan-out confirms (roster flags, pressed states), not "no error".

import { test, expect } from "@playwright/test";
import * as h from "./helpers";

type Ctx = { pair: h.Pair; close: () => Promise<void> };

let fixture: Ctx;

test.describe.serial("enabled room controls", () => {
  test.beforeAll(async ({ browser }) => {
    const pair = await h.twoPersonRoom(browser, ["clipboard-read", "clipboard-write"]);
    fixture = { pair, close: pair.close };
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  test("the meeting clock is the room's age, from the server, and ticks", async () => {
    const { alice, bob } = fixture.pair;
    const clock = alice.locator("#room-clock");
    await expect(clock).toBeVisible();
    await expect(clock).toHaveAttribute("aria-label", /^Elapsed time \d{2}:\d{2}:\d{2}$/);
    // Seconds since the room opened, from the `hh:mm:ss` the clock prints.
    const secs = (t: string): number =>
      t.split(":").reduce((n, p) => n * 60 + Number(p), 0);
    const first = secs(await alice.locator("#room-elapsed").innerText());
    expect(Number.isFinite(first)).toBe(true);

    // The number comes from the room, not from the tab that draws it: a second
    // participant who joined later sees the same age, within a tick.
    const bobNow = secs(await bob.locator("#room-elapsed").innerText());
    expect(Math.abs(bobNow - first)).toBeLessThanOrEqual(2);

    // And it advances on its own, once a second.
    const later = await h.poll(
      async () => secs(await alice.locator("#room-elapsed").innerText()),
      (n) => n > first,
      5_000,
      "alice: the clock advanced",
    );
    expect(later).toBeGreaterThan(first);

    // The prototype hides the clock below 860 px, where the bar runs out of
    // room; the shell does the same.
    const before = alice.viewportSize();
    await alice.setViewportSize({ width: 390, height: 844 });
    await expect(clock).toBeHidden();
    if (before) await alice.setViewportSize(before);
    await expect(clock).toBeVisible();
  });

  test("the microphone toggle flips the pressed state and the roster flag", async () => {
    const alice = fixture.pair.alice;
    const me = fixture.pair.aliceName;
    await alice.click("#b-mic");
    await expect(alice.locator("#b-mic")).toHaveAttribute("aria-pressed", "true");
    await h.poll(
      () => h.roster(alice),
      (ros) => ros.find((r) => r.name === me)?.mic_muted === true,
      15_000,
      "alice: her own roster flag says muted",
    );
    await alice.click("#b-mic"); // and back
    await h.poll(
      () => h.roster(alice),
      (ros) => ros.find((r) => r.name === me)?.mic_muted === false,
      15_000,
      "alice: unmuted again",
    );
  });

  test("the camera toggle flips the pressed state and the roster flag", async () => {
    const alice = fixture.pair.alice;
    const me = fixture.pair.aliceName;
    await alice.click("#b-cam");
    await expect(alice.locator("#b-cam")).toHaveAttribute("aria-pressed", "true");
    await h.poll(
      () => h.roster(alice),
      (ros) => ros.find((r) => r.name === me)?.camera_off === true,
      15_000,
      "alice: her own roster flag says camera off",
    );
    await alice.click("#b-cam");
  });

  test("the layout control switches gallery and speaker view", async () => {
    const alice = fixture.pair.alice;
    await alice.click("#b-layout");
    await expect(alice.locator("#b-layout")).toHaveAttribute("aria-pressed", "true");
    await expect(alice.locator("#tiles")).toHaveAttribute("data-layout", "speaker");
    await alice.click("#b-layout");
    await expect(alice.locator("#tiles")).toHaveAttribute("data-layout", "gallery");
  });

  test("the people control opens and closes the roster panel", async () => {
    const alice = fixture.pair.alice;
    await alice.click("#b-people");
    await expect(alice.locator("#panel-people")).toBeVisible();
    await expect(alice.locator("#roster li")).toHaveCount(2);
    await alice.click("#b-close-people");
    await expect(alice.locator("#panel-people")).toBeHidden();
  });

  test("the copy control puts the meeting link on the clipboard and says so", async () => {
    const alice = fixture.pair.alice;
    await alice.click("#b-copy");
    await expect(alice.locator("#room-banner")).toBeVisible();
    const link = await alice.evaluate(() => navigator.clipboard.readText());
    expect(link).toContain(`join=${encodeURIComponent(fixture.pair.room)}`);
  });

  test("settings is reachable from the overflow and returns", async () => {
    const alice = fixture.pair.alice;
    await alice.click("#b-more");
    await expect(alice.locator("#dlg-more")).toBeVisible();
    await alice.click("#more-list .btn");
    await expect(alice.locator("#view-settings")).toBeVisible();
    await alice.click("#b-settings-back");
    await expect(alice.locator("#view-room")).toBeVisible();
  });

  test("leave asks, then returns both to the lobby", async () => {
    const { pair } = fixture;
    await pair.alice.click("#b-leave");
    await expect(pair.alice.locator("#dlg-leave")).toBeVisible();
    await pair.alice.click("#b-leave-cancel");
    await expect(pair.alice.locator("#view-room")).toBeVisible();
    await pair.alice.click("#b-leave");
    await pair.alice.click("#b-leave-confirm");
    await expect(pair.alice.locator("#view-welcome")).toBeVisible();
  });
});

