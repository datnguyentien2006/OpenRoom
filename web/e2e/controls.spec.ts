// Gate 4 — every enabled control in the room's basic set, driven through the
// real UI. The room also enables the moderation controls; those live in
// moderation.spec.ts. The dock carries only controls that act, and the overflow
// (`#more-list`) holds only the enabled Settings row — no inert shells.
//
// One meeting, controls in meeting order: clock, mic, camera, layout, people panel,
// copy link, settings, the dock's own naming and focus, the overflow's single wired
// row, leave. Screen share is an enabled control too, but it needs a captured
// display and a subscriber to prove it, so it lives in screen.spec.ts. Each
// verdict is a DOM state the server's fan-out confirms (roster flags, pressed
// states), not "no error".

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

  test("a camera-off peer hides its last frame until the flag clears", async () => {
    const { alice, bob, bobName } = fixture.pair;
    // Located by its name plate, not by a track id: a subscriber rebuild
    // re-keys a remote tile as `tile-remote-<trackId>`, so an id read once goes
    // stale, while the name the roster paints does not.
    const tile = alice.locator("#tiles > .tile", { hasText: bobName });
    await expect(tile).toHaveCount(1);
    await expect(tile).not.toHaveClass(/cam-off/);
    const video = tile.locator("video");

    // Bob's own camera control speaks for him; the roster frame is the room's
    // answer, and it is what Alice's tile must obey.
    await bob.click("#b-cam");
    await h.poll(
      () => h.roster(alice),
      (ros) => ros.find((r) => r.name === bobName)?.camera_off === true,
      15_000,
      "alice: bob's roster entry says camera off",
    );
    await expect(tile).toHaveClass(/cam-off/);
    // The class is only worth anything if it stops the frame: a frozen last
    // picture is exactly what a camera-off tile must not show. Read back the
    // computed style, so a missing CSS rule fails here rather than in review.
    expect(await video.evaluate((el) => getComputedStyle(el).visibility)).toBe("hidden");
    // The tile keeps its place and its name: the placeholder is the tile.
    await expect(tile.locator(".tile-name")).toBeVisible();

    await bob.click("#b-cam");
    await h.poll(
      () => h.roster(alice),
      (ros) => ros.find((r) => r.name === bobName)?.camera_off === false,
      15_000,
      "alice: bob's camera is live again",
    );
    await expect(tile).not.toHaveClass(/cam-off/);
    expect(await video.evaluate((el) => getComputedStyle(el).visibility)).toBe("visible");
  });

  test("the layout control is gone: the grid is the resting layout", async () => {
    // The operator asked for the button to be removed (the Stage still takes
    // over automatically while someone presents). Pinned as an absence so a
    // reintroduction is a deliberate test change.
    const alice = fixture.pair.alice;
    await expect(alice.locator("#b-layout")).toHaveCount(0);
    await expect(alice.locator("#tiles")).toHaveAttribute("data-layout", "gallery");
  });

  test("the people control opens and closes the roster panel", async () => {
    const alice = fixture.pair.alice;
    // The two dock toggles each carry their own face: opening Chat then
    // pressing Participants must switch the drawer's face, not merely toggle
    // visibility, and each toggle's pressed state must follow its own face.
    await alice.click("#b-chat");
    await expect(alice.locator("#panel-chat-body")).toBeVisible();
    await expect(alice.locator("#b-chat")).toHaveAttribute("aria-pressed", "true");
    await expect(alice.locator("#b-people")).toHaveAttribute("aria-pressed", "false");

    await alice.click("#b-people");
    await expect(alice.locator("#panel-people")).toBeVisible();
    await expect(alice.locator("#panel-people-body")).toBeVisible();
    await expect(alice.locator("#panel-chat-body")).toBeHidden();
    await expect(alice.locator("#roster li")).toHaveCount(2);
    await expect(alice.locator("#b-people")).toHaveAttribute("aria-pressed", "true");
    await expect(alice.locator("#b-chat")).toHaveAttribute("aria-pressed", "false");

    await alice.click("#b-close-people");
    await expect(alice.locator("#panel-people")).toBeHidden();
    await expect(alice.locator("#b-people")).toHaveAttribute("aria-pressed", "false");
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

  test("every dock circle names itself, tooltips itself, and draws a focus ring", async () => {
    const alice = fixture.pair.alice;
    // The dock is icon-only, so the name exists nowhere but in the attributes:
    // a circle without an accessible name is unlabelled in a screen reader, one
    // without a title has no hover affordance, and one without a focus ring
    // cannot be found by a keyboard. All three are asserted here, because the
    // design removed the visible labels that used to carry the name.
    for (const id of [
      "b-mic",
      "b-cam",
      "b-screen",
      "b-share",
      "b-hand",
      "b-reaction",
      "b-chat",
      "b-people",
      "b-more",
      "b-leave",
    ]) {
      const el = alice.locator(`#${id}`);
      await expect(el).toBeVisible();
      const label = ((await el.getAttribute("aria-label")) ?? "").trim();
      const title = ((await el.getAttribute("title")) ?? "").trim();
      expect(label, `${id}: an accessible name`).not.toBe("");
      expect(title, `${id}: a hover tooltip`).toBe(label);
      // Nothing visible inside: a label that came back as text would defeat the
      // design, and this is what tells the two apart.
      expect(((await el.innerText()) ?? "").trim(), `${id}: no visible label`).toBe("");
    }

    // Keyboard focus, not programmatic focus: `:focus-visible` only matches the
    // former, and it is the path a keyboard user takes.
    await alice.focus("#b-share");
    await alice.keyboard.press("Shift+Tab");
    await alice.keyboard.press("Tab");
    const ring = await alice.evaluate(() => {
      const el = document.activeElement as HTMLElement | null;
      const cs = el ? getComputedStyle(el) : null;
      const probe = document.createElement("div");
      probe.style.color = "var(--focus)";
      document.body.append(probe);
      const focus = getComputedStyle(probe).color;
      probe.remove();
      return {
        id: el?.id ?? "",
        style: cs?.outlineStyle ?? "",
        width: cs?.outlineWidth ?? "",
        color: cs?.outlineColor ?? "",
        focus,
      };
    });
    expect(ring.id).toBe("b-share");
    expect(ring.style).not.toBe("none");
    expect(Number.parseFloat(ring.width)).toBeGreaterThanOrEqual(2);
    // The dock face is light chrome in the redesigned light theme: the ring
    // must use the theme's focus ink, never a white outline on near-white.
    expect(ring.color, "focus ring uses --focus, not white on light chrome").toBe(ring.focus);
  });

  test("the overflow holds only the enabled Settings row, no dead shells", async () => {
    const alice = fixture.pair.alice;
    await alice.click("#b-more");
    await expect(alice.locator("#dlg-more")).toBeVisible();

    const rows = alice.locator("#more-list .more-item");
    expect(await rows.count(), "only the real Settings row remains").toBe(1);
    await expect(alice.locator("#more-list .more-item:disabled")).toHaveCount(0);
    await expect(alice.locator("#more-list .badge.notwired")).toHaveCount(0);
    await expect(rows.first()).toBeEnabled();
    await expect(rows.first()).toContainText("Settings");

    // Chat, Raise hand and Reactions graduated out of this list: each has a
    // real dock control, so none is a "not wired" shell any more.
    for (const label of ["Chat", "Raise hand", "Reactions"]) {
      await expect(
        alice.locator("#more-list .more-item", { hasText: label }),
        `${label} is no longer in the overflow`,
      ).toHaveCount(0);
    }

    // The one row that does act is enabled, in the same list.
    await expect(alice.locator("#more-list .btn")).toBeEnabled();
    await alice.click("#b-more-close");

    // The dock now carries the three wired controls, enabled and named.
    for (const id of ["b-hand", "b-chat", "b-reaction"]) {
      const el = alice.locator(`#${id}`);
      await expect(el).toBeVisible();
      await expect(el).toBeEnabled();
      expect(((await el.getAttribute("aria-label")) ?? "").trim()).not.toBe("");
    }
    await expect(alice.locator("#b-hand")).toHaveAttribute("aria-label", "Raise hand");
    await expect(alice.locator("#b-chat")).toHaveAttribute("aria-label", "Chat");
    await expect(alice.locator("#b-reaction")).toHaveAttribute("aria-label", "Reactions");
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

