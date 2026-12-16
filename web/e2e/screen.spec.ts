// Screen share, end to end through the real UI and the real media plane.
//
// What is real here: the dock control, the server's single presenter slot
// (`POST /share`, `/stop-share`, `/share-policy`), the `presenter_changed` /
// `share_policy_changed` fan-out, the publisher offer's two `m=video` sections
// and its `video_kinds: [camera, screen]` tags, the SFU's screen routing, and
// the subscriber's Camera-then-Screen m-line mapping. What is *not* real: the
// browser's desktop picker. `getDisplayMedia` is served a canvas stream so the
// spec does not depend on a headless Chrome having a capturable desktop; the
// track it returns is a real `MediaStreamTrack` and goes through the real
// encoder and RTCPeerConnection, so every hop under test is exercised.
//
// Verdicts are the pages' own: the decoder's tile (`__or.tiles()` width), the
// room's painted share state (`__or.share()`), and the tiles the DOM shows.
// "The click did not throw" is never the assertion.

import { test, expect, Browser, BrowserContext, Page } from "@playwright/test";
import AxeBuilder from "@axe-core/playwright";
import * as h from "./helpers";

// The same WCAG tag set the audit uses.
const AXE_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];

// Labels are asserted as text ("Stop <name>'s screen share"), so pin the
// language instead of depending on the machine's navigator.language.
test.use({ locale: "en-US" });

/** The same two-person room the other gates use, with the picker stubbed out. */
async function twoPersonRoomWithScreen(browser: Browser): Promise<h.Pair> {
  const ctxA = await browser.newContext();
  const ctxB = await browser.newContext();
  const alice = await ctxA.newPage();
  const bob = await ctxB.newPage();
  await h.installFakeDisplay(alice);
  await h.installFakeDisplay(bob);

  const aliceName = h.accountId("e2esa");
  const bobName = h.accountId("e2esb");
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

/** Decoded width of the first tile whose id starts with `prefix`, 0 if none. */
async function tileWidth(page: import("@playwright/test").Page, prefix: string): Promise<number> {
  const all = await h.tiles(page);
  return all.find((t) => t.id.startsWith(prefix))?.w ?? 0;
}

/**
 * Decoded width of the screen tile the person actually sees. The stage grid
 * puts every `.tile.screen` in one cell (`#tiles[data-layout="stage"] >
 * .tile.screen` in `screens.css`), so the LAST one in DOM order paints on top:
 * reading the first tile would miss an empty placeholder drawn over the share.
 */
async function stageScreenWidth(page: import("@playwright/test").Page): Promise<number> {
  return page.evaluate(() => {
    const videos = [...document.querySelectorAll<HTMLVideoElement>("#tiles > .tile.screen video")];
    return videos[videos.length - 1]?.videoWidth ?? 0;
  });
}

/** Screen tiles on the stage: exactly one, the presenter's, may exist. */
function screenTileCount(page: import("@playwright/test").Page): Promise<number> {
  return page.locator("#tiles > .tile.screen").count();
}

// One room for the whole file, in meeting order: host shares and stops, guest
// shares and is stopped by the host, host narrows the policy. Serial because
// each step builds on the room the previous one left.
test.describe.serial("screen share", () => {
  let pair: h.Pair;

  test.beforeAll(async ({ browser }) => {
    pair = await twoPersonRoomWithScreen(browser);
  });

  test.afterAll(async () => {
    await pair?.close();
  });

  test("the host shares a screen and the guest decodes it", async () => {
    await pair.alice.click("#b-screen");

    // The claim was accepted and the publisher rebuilt: the dock flips to
    // "Stop sharing" and the stage takes the screen.
    await expect(pair.alice.locator("#b-screen")).toHaveAttribute("aria-pressed", "true");
    await expect(pair.alice.locator("#tiles")).toHaveAttribute("data-layout", "stage");
    await expect(pair.alice.locator("#stage-head")).toBeVisible();
    await expect(pair.alice.locator("#stage-head-text")).toContainText("You are sharing screen");
    expect((await h.shareState(pair.alice)).presenterId).toBe(pair.aliceId);

    // The local preview is a live decoded-size video, not an empty tile.
    await expect
      .poll(() => tileWidth(pair.alice, "tile-local-screen"), { timeout: 30_000 })
      .toBeGreaterThan(0);

    // The publisher applied the tier tuning, read back from the real sender:
    // `getDisplayMedia` is stubbed, but the `contentHint` assignment and
    // `tuneScreenSender` still run. The share now defaults to 1080p30: a 6
    // Mbit/s / 30 fps ceiling (half the encoder and decoder load of the old
    // 60 fps; a 2:1 cadence at the capture source), `contentHint = "text"` (a
    // measured A/B at the old 60 fps ceiling showed it holds the frames at the
    // lowest encoder target, ~3.2 vs ~4.8-5.9 Mbit/s for the other hints), and
    // `maintain-resolution` so the encoder keeps resolution and drops frames
    // rather than blurring. It steps down the ladder automatically only when the
    // sender's own transport says the path cannot carry it. The stub is 960x540,
    // at or below 1080p, so `tierScale` at the top rung must leave it at 1 - a
    // blanket 1.5 would shrink it to 640x360 for no bitrate saving.
    const send = await h.screenSend(pair.alice);
    expect(send?.contentHint).toBe("text");
    expect(send?.degradationPreference).toBe("maintain-resolution");
    expect(send?.maxFramerate).toBe(30);
    expect(send?.maxBitrate).toBe(6_000_000);
    expect(send?.scaleResolutionDownBy).toBe(1);

    // The adaptive tier poll is wired to this sender, not merely unit-testable
    // in isolation: it is armed once the share starts, a pause disarms it, and
    // injected samples move the tier the live share holds and back. Deleting
    // `startScreenTierLoop`/`stopScreenTierLoop` in `media.ts`, or the hook
    // exports, fails here.
    expect((await h.screenTier(pair.alice))?.running, "the poll is armed with the share").toBe(true);
    await pair.alice.evaluate(() => window.__or.screenTierPause());
    expect((await h.screenTier(pair.alice))?.running, "pause disarms the poll").toBe(false);

    // The ladder: three weak votes step down one rung (1080p30 -> 720p30) and
    // another three on a weaker path step the frame rate down (720p30 ->
    // 720p15); four healthy votes climb back one rung at a time. The floors are
    // per rung, so the second step-down needs a sample under 720p30's own 1.8
    // Mbit/s floor — 2 Mbit/s is neutral there and would park the share at
    // 720p30. Injected samples use the wall clock, so the 5 s cooldown is
    // respected by polling until each transition lands.
    // The stub is 960x540, so `tierScale` stays 1 at every rung; what this drives
    // is the tier the live share holds, which is exactly the poll's output.
    const weak: h.TierSample = { availableOutgoingBitrate: 2_000_000 };
    await expect
      .poll(() => h.screenTierSample(pair.alice, weak), { timeout: 40_000, intervals: [1_000] })
      .toBe("720p30");
    const faint: h.TierSample = { availableOutgoingBitrate: 1_000_000 };
    await expect
      .poll(() => h.screenTierSample(pair.alice, faint), { timeout: 40_000, intervals: [1_000] })
      .toBe("720p15");
    const healthy: h.TierSample = {
      availableOutgoingBitrate: 10_000_000,
      qualityLimitationReason: "none",
    };
    await expect
      .poll(() => h.screenTierSample(pair.alice, healthy), { timeout: 40_000, intervals: [1_000] })
      .toBe("720p30");
    await expect
      .poll(() => h.screenTierSample(pair.alice, healthy), { timeout: 40_000, intervals: [1_000] })
      .toBe("1080p30");
    expect((await h.screenTier(pair.alice))?.tier, "the share recovered to 1080p30").toBe("1080p30");

    await pair.alice.evaluate(() => window.__or.screenTierResume());
    expect((await h.screenTier(pair.alice))?.running, "resume re-arms the poll").toBe(true);

    // The server named the presenter to the other tab, and its Stage followed.
    await expect
      .poll(async () => (await h.shareState(pair.bob)).presenterId, { timeout: 20_000 })
      .toBe(pair.aliceId);
    await expect(pair.bob.locator("#tiles")).toHaveAttribute("data-layout", "stage");
    await expect(pair.bob.locator("#stage-head-text")).toContainText(
      `${pair.aliceName} is sharing screen`,
    );

    // The end-to-end proof: the guest decodes the *screen* m-line. The tile id
    // comes from the subscriber's explicit Camera-then-Screen mapping, so a
    // wrong m-line would render under the camera key instead.
    await expect
      .poll(() => tileWidth(pair.bob, "tile-remote-screen-"), { timeout: 40_000 })
      .toBeGreaterThan(0);
    const stats = await h.subStats(pair.bob);
    expect(stats.video.reduce((n, v) => n + v.frames, 0)).toBeGreaterThan(0);

    // The audit is advisory; this is not. While the Stage is live it adds no
    // WCAG A/AA violation to either side — the presenter's (its local preview,
    // the "You are sharing" bar, the accent-tinted dock control) or the
    // viewer's (the fitted remote screen). A regression here is a red gate.
    for (const [who, page] of [["presenter", pair.alice], ["viewer", pair.bob]] as const) {
      const axe = await new AxeBuilder({ page }).withTags(AXE_TAGS).analyze();
      const ids = axe.violations.map((v) => v.id);
      expect(ids, `axe violations on the live Stage (${who}): ${ids.join(", ")}`).toEqual([]);
    }

    // A language switch while the Stage is live repaints it: the Stage bar and
    // the presenter's own preview label follow the catalog. The local preview
    // is this seat's own capture, not a remote slot, so its label is the one a
    // naive repaint misses.
    const setLang = (page: import("@playwright/test").Page, lang: string) =>
      page.evaluate((value) => {
        const sel = document.getElementById("sel-lang") as HTMLSelectElement;
        sel.value = value;
        sel.dispatchEvent(new Event("change"));
      }, lang);
    await setLang(pair.alice, "vi");
    await expect(pair.alice.locator("#tile-local-screen .tile-name")).toHaveText("Màn hình");
    await expect(pair.alice.locator("#stage-head-text")).toContainText(
      "Bạn đang chia sẻ màn hình",
    );
    await setLang(pair.alice, "en");
    await expect(pair.alice.locator("#tile-local-screen .tile-name")).toHaveText("Screen");

    // Stop: both sides drop the screen and return to the gallery.
    await pair.alice.click("#b-screen");
    await expect(pair.alice.locator("#b-screen")).toHaveAttribute("aria-pressed", "false");
    await expect(pair.alice.locator("#tile-local-screen")).toHaveCount(0);
    await expect(pair.alice.locator("#tiles")).toHaveAttribute("data-layout", "gallery");
    await expect
      .poll(async () => (await h.shareState(pair.alice)).presenterId, { timeout: 20_000 })
      .toBeNull();
    await expect
      .poll(async () => (await h.shareState(pair.bob)).presenterId, { timeout: 20_000 })
      .toBeNull();
    await expect(pair.bob.locator("#tiles .tile.screen")).toHaveCount(0);
  });

  test("the host stops a guest's share from the people panel", async () => {
    await pair.bob.click("#b-screen");
    await expect(pair.bob.locator("#b-screen")).toHaveAttribute("aria-pressed", "true");
    await expect
      .poll(async () => (await h.shareState(pair.alice)).presenterId, { timeout: 20_000 })
      .toBe(pair.bobId);
    await expect
      .poll(() => tileWidth(pair.alice, "tile-remote-screen-"), { timeout: 40_000 })
      .toBeGreaterThan(0);

    // A moderator's stop lives on the presenter, in the people panel.
    await pair.alice.click("#b-people");
    const stop = pair.alice.locator("#panel-share button", {
      hasText: `Stop ${pair.bobName}'s screen share`,
    });
    await expect(stop).toBeVisible();

    // The people panel is an overlay on a live Stage, so the policy control,
    // the moderator's stop, the dock's share control and the Stage's
    // fit/1:1/fullscreen tools are all on screen at once. The audit walk opens
    // this panel only after the share has ended, so axe has never seen that
    // combination; it runs here, on the densest share-copy state the room has.
    for (const id of ["#b-screen", "#b-fit", "#b-native", "#b-fullscreen"]) {
      await expect(pair.alice.locator(id)).toBeVisible();
    }
    await expect(
      pair.alice.locator("#panel-share button", { hasText: "Everyone can share" }),
    ).toBeVisible();
    const stagePanelAxe = await new AxeBuilder({ page: pair.alice }).withTags(AXE_TAGS).analyze();
    const stagePanelIds = stagePanelAxe.violations.map((v) => v.id);
    expect(
      stagePanelIds,
      `axe violations on the live Stage with the people panel: ${stagePanelIds.join(", ")}`,
    ).toEqual([]);

    await stop.click();

    // The stopped tab releases capture on the fan-out (it does not POST a stop
    // of its own), and the host's stage empties.
    await expect
      .poll(async () => (await h.shareState(pair.bob)).presenterId, { timeout: 20_000 })
      .toBeNull();
    await expect(pair.bob.locator("#tile-local-screen")).toHaveCount(0);
    await expect(pair.bob.locator("#b-screen")).toHaveAttribute("aria-pressed", "false");
    await expect(pair.alice.locator("#tiles .tile.screen")).toHaveCount(0);

    // The room is still usable: the dock control is enabled again.
    await expect(pair.bob.locator("#b-screen")).toBeEnabled();
  });

  test("a host-only policy disables the guest's share control", async () => {
    // The panel is still open from the previous step.
    const policy = pair.alice.locator("#panel-share button", { hasText: "Everyone can share" });
    await expect(policy).toBeVisible();
    await policy.click();

    await expect
      .poll(async () => (await h.shareState(pair.alice)).sharePolicy, { timeout: 20_000 })
      .toBe("host_only");
    await expect
      .poll(async () => (await h.shareState(pair.bob)).sharePolicy, { timeout: 20_000 })
      .toBe("host_only");
    await expect(pair.bob.locator("#b-screen")).toBeDisabled();
    // A disabled control carries the reason as its tooltip, so a hover answers
    // "why can I not press this?" instead of showing a dead "Share screen".
    await expect(pair.bob.locator("#b-screen")).toHaveAttribute(
      "title",
      "Only the host can share their screen in this meeting.",
    );
    await expect(pair.bob.locator("#b-screen")).toHaveAttribute(
      "aria-label",
      "Only the host can share their screen in this meeting.",
    );
    // Guests do not get the policy control at all.
    await expect(pair.bob.locator("#panel-share")).toHaveAttribute("hidden", "");

    // Reopening the room returns the control to the guest.
    await pair.alice.locator("#panel-share button", { hasText: "Host only" }).click();
    await expect
      .poll(async () => (await h.shareState(pair.bob)).sharePolicy, { timeout: 20_000 })
      .toBe("all");
    await expect(pair.bob.locator("#b-screen")).toBeEnabled();
  });

  test("a peer joining keeps a fullscreen viewer on the shared screen", async ({ browser }) => {
    // Bob shares to Alice; Alice takes the screen fullscreen through the real
    // dock control, so the click carries user activation. Carol joining is a
    // subscriber rebuild, and the rebuild used to remove the screen tile — the
    // fullscreen element — because the tile id was keyed on the track, which
    // changes on every rebuild. Removing it exited fullscreen for good.
    const ctxC = await browser.newContext();
    const carol = await ctxC.newPage();
    try {
      await h.installFakeDisplay(carol);
      await h.signIn(carol, h.accountId("e2esc"));

      await pair.bob.click("#b-screen");
      await expect
        .poll(() => tileWidth(pair.alice, "tile-remote-screen-"), { timeout: 40_000 })
        .toBeGreaterThan(0);

      // Count every fullscreen transition from before the control is pressed, so
      // the entry event itself is never mistaken for a drop: the baseline is
      // snapshotted only once fullscreen has engaged. Anything counted beyond
      // the baseline is a real drop and/or re-enter.
      await pair.alice.evaluate(() => {
        const w = window as unknown as { __fsChanges?: number };
        w.__fsChanges = 0;
        document.addEventListener("fullscreenchange", () => {
          w.__fsChanges = (w.__fsChanges ?? 0) + 1;
        });
      });

      await pair.alice.click("#b-fullscreen");
      const id = await pair.alice.evaluate(
        () =>
          document.querySelector<HTMLElement>('#tiles .tile.screen[id^="tile-remote-screen"]')!.id,
      );
      // The whole point is that the browser engaged fullscreen, so a refused
      // request is a broken test, not a tolerated environment.
      const wasFull = await pair.alice.evaluate(() => document.fullscreenElement !== null);
      expect(wasFull, "the Fullscreen control must actually engage").toBe(true);
      // It is the room's tile container that is fullscreened, never a screen
      // tile: the container survives every rebuild, so a peer join cannot
      // detach the fullscreen element (detaching it is what exits fullscreen).
      expect(await pair.alice.evaluate(() => document.fullscreenElement?.id)).toBe("tiles");
      // Wait for the entry's own fullscreenchange to be delivered, then take the
      // running count as the baseline.
      await expect
        .poll(() =>
          pair.alice.evaluate(
            () => (window as unknown as { __fsChanges?: number }).__fsChanges ?? 0,
          ),
        )
        .toBeGreaterThan(0);
      await pair.alice.evaluate(() => {
        const w = window as unknown as { __fsChanges?: number; __fsBaseline?: number };
        w.__fsBaseline = w.__fsChanges ?? 0;
      });

      // Carol joins: the rebuild that used to remove the fullscreen tile.
      await h.joinRoom(carol, pair.room);
      // Both remote cameras (Bob's and Carol's) now decode, so the rebuild that
      // includes Carol has committed before the identity is checked. Tracks are
      // delivered in m-line order, so a bare wait for Carol's own tile could
      // pass on the old subscription and miss the bug.
      await expect
        .poll(
          async () => {
            const all = await h.tiles(pair.alice);
            return all.filter(
              (t) =>
                t.id.startsWith("tile-remote-") &&
                !t.id.startsWith("tile-remote-screen-") &&
                t.w > 0,
            ).length;
          },
          { timeout: 30_000 },
        )
        .toBe(2);

      // The screen tile is still on the page under its stable key after the
      // rebuild (the fullscreen element itself is `#tiles`, checked next)...
      expect(
        await pair.alice.evaluate((elId) => document.getElementById(elId) !== null, id),
      ).toBe(true);
      // ...the viewer is still fullscreen, on the room container...
      expect(await pair.alice.evaluate(() => document.fullscreenElement?.id)).toBe("tiles");
      // ...and the rebuild produced no fullscreen transition beyond the entry.
      expect(
        await pair.alice.evaluate(() => {
          const w = window as unknown as { __fsChanges?: number; __fsBaseline?: number };
          return (w.__fsChanges ?? 0) - (w.__fsBaseline ?? 0);
        }),
      ).toBe(0);

      // Bob stops: the stale remote tile goes, and fullscreen with it.
      await pair.bob.click("#b-screen");
      await expect
        .poll(() => tileWidth(pair.alice, "tile-remote-screen-"), { timeout: 20_000 })
        .toBe(0);
      expect(await pair.alice.evaluate(() => document.fullscreenElement === null)).toBe(true);
    } finally {
      await ctxC.close();
    }
  });
});

// The stop request can fail at the network layer, where `fetch` rejects instead
// of returning a status. The share is already gone locally at that point, so
// the failure must be reported in place (and the room told exactly once); a
// rejection escaping through `void` would be an unhandled page error. Each case
// gets its own room because an aborted stop leaves the server still holding the
// presenter slot, which the next case must not inherit.
const STOP_FAILED_COPY = "Could not tell the room the share stopped";

test.describe.serial("screen share stop failure", () => {
  let pair: h.Pair;
  let pageErrors: string[];

  test.beforeAll(async ({ browser }) => {
    pair = await twoPersonRoomWithScreen(browser);
    pageErrors = [];
    pair.alice.on("pageerror", (error) => pageErrors.push(error.message));
    pair.bob.on("pageerror", (error) => pageErrors.push(error.message));
  });

  test.afterAll(async () => {
    await pair?.close();
  });

  /** Abort every stop-share POST from `page`, counting the attempts. */
  async function failStops(page: import("@playwright/test").Page): Promise<() => number> {
    let posts = 0;
    await page.route("**/api/rooms/*/stop-share", (route) => {
      posts += 1;
      return route.abort();
    });
    return () => posts;
  }

  test("a rejected stop is reported in place, posts once and fires no page error", async () => {
    await pair.alice.click("#b-screen");
    await expect(pair.alice.locator("#b-screen")).toHaveAttribute("aria-pressed", "true");
    const posts = await failStops(pair.alice);

    await pair.alice.click("#b-screen");

    // The message is the room's copy failing, not the share: the Stage has
    // already come down and the control is idle again.
    await expect(pair.alice.locator("#room-error")).toBeVisible();
    await expect(pair.alice.locator("#room-error")).toContainText(STOP_FAILED_COPY);
    await expect(pair.alice.locator("#tile-local-screen")).toHaveCount(0);
    await expect(pair.alice.locator("#tiles")).toHaveAttribute("data-layout", "gallery");
    await expect(pair.alice.locator("#b-screen")).toHaveAttribute("aria-pressed", "false");
    // `stop()` does not fire `ended`, so this is the ONLY stop POST: a second
    // one would mean the echo guard or the catch double-reported.
    expect(posts()).toBe(1);
    expect(pageErrors).toEqual([]);
  });
});

test.describe.serial("moderated screen share stop failure", () => {
  let pair: h.Pair;
  let pageErrors: string[];

  test.beforeAll(async ({ browser }) => {
    pair = await twoPersonRoomWithScreen(browser);
    pageErrors = [];
    pair.alice.on("pageerror", (error) => pageErrors.push(error.message));
    pair.bob.on("pageerror", (error) => pageErrors.push(error.message));
  });

  test.afterAll(async () => {
    await pair?.close();
  });

  test("a host's rejected stop of a guest's share is reported once", async () => {
    await pair.bob.click("#b-screen");
    await expect
      .poll(async () => (await h.shareState(pair.alice)).presenterId, { timeout: 20_000 })
      .toBe(pair.bobId);

    let posts = 0;
    await pair.alice.route("**/api/rooms/*/stop-share", (route) => {
      posts += 1;
      return route.abort();
    });

    await pair.alice.click("#b-people");
    const stop = pair.alice.locator("#panel-share button", {
      hasText: `Stop ${pair.bobName}'s screen share`,
    });
    await expect(stop).toBeVisible();
    await stop.click();

    // The moderator's failure is a flash (it is not this seat's own share), and
    // it must be the network copy rather than the HTTP-status copy.
    await expect(pair.alice.locator("#room-banner")).toContainText(STOP_FAILED_COPY);
    expect(posts).toBe(1);
    expect(pageErrors).toEqual([]);
  });
});

// A share whose capture never resolves must never claim the presenter slot.
//
// The claim is taken only after the display capture resolves, so a picker that
// hangs leaves the room with no presenter, no Stage and an idle dock control.
//
// Negative proof: with the old claim-first order `POST /share` landed
// immediately and fanned `presenter_changed` out, so `presenterId` became the
// presenter's id and the guest's Stage opened (`data-layout="stage"`) while
// nothing was publishing. The two assertions on those page/server facts
// therefore fail under the old order; the dock guard is kept only because an
// idle control is part of the same "nothing claimed" state. Every assertion
// below is page or server state, never "the click did not throw".
test.describe("screen share with a capture that never resolves", () => {
  let pair: h.Pair;

  test.beforeAll(async ({ browser }) => {
    pair = await twoPersonRoomWithScreen(browser);
  });

  test.afterAll(async () => {
    await pair?.close();
  });

  test("a capture that never resolves never claims the slot", async () => {
    // Replace this page's stubbed picker with one that never settles: the
    // `acquireScreen` await inside `toggleSharing` is left pending for the rest
    // of the test, exactly like a picker a person never answers.
    await pair.alice.evaluate(() => {
      navigator.mediaDevices.getDisplayMedia = () => new Promise<MediaStream>(() => {});
    });

    await pair.alice.click("#b-screen");
    // Long enough for the old order's claim POST to land and reach the guest.
    await pair.alice.waitForTimeout(1500);

    expect((await h.shareState(pair.bob)).presenterId).toBeNull();
    await expect(pair.bob.locator("#tiles")).not.toHaveAttribute("data-layout", "stage");
    await expect(pair.alice.locator("#b-screen")).not.toHaveAttribute("aria-pressed", "true");
    await expect(pair.alice.locator("#tile-local-screen")).toHaveCount(0);
  });
});

// A late joiner must not tear a live screen down.
//
// The operator's manual test: `WebHost` shares, `WebViewer` is watching, then
// `StageView` joins. `WebViewer` lost the screen completely — on the initial
// share and on a stop -> 1080p re-share. The viewer's subscriber rebuild was
// not serialised and committed `subKey`/`subpc` before the offer was accepted,
// so an overlapped or refused rebuild closed the working pc, cleared the tiles
// and then suppressed every later rebuild.
//
// Negative proof: the late-join rebuild's offer is failed exactly once. With
// the atomic, serialised swap the previous subscription stays live (the tile
// keeps decoding) and the room's retry rebuilds; with the old code the offer
// failure had already cleared the tiles and committed the key, so the screen
// stayed blank and the width assertion fails.
test.describe("late join and re-share keep the viewer's screen", () => {
  let pair: h.Pair;
  let ctxC: BrowserContext;
  let carol: Page;

  test.beforeAll(async ({ browser }) => {
    pair = await twoPersonRoomWithScreen(browser);
    ctxC = await browser.newContext();
    carol = await ctxC.newPage();
    await h.installFakeDisplay(carol);
    await h.signIn(carol, h.accountId("e2esc"));

    // The host shares; the viewer decodes the real screen m-line.
    await pair.alice.click("#b-screen");
    await expect(pair.alice.locator("#b-screen")).toHaveAttribute("aria-pressed", "true");
    await expect
      .poll(() => tileWidth(pair.bob, "tile-remote-screen-"), { timeout: 40_000 })
      .toBeGreaterThan(0);
  });

  test.afterAll(async () => {
    await ctxC?.close();
    await pair?.close();
  });

  test("a late joiner's refused rebuild does not blank the viewer's screen", async () => {
    // Fail exactly the NEXT subscriber offer the viewer sends (the late-join
    // rebuild). Later offers pass through, so the room's retry can recover.
    let aborts = 0;
    await pair.bob.route("**/api/rooms/*/offer", async (route) => {
      if (aborts === 0) {
        aborts += 1;
        await route.abort();
        return;
      }
      await route.continue();
    });

    await h.joinRoom(carol, pair.room);
    await expect.poll(() => aborts, { timeout: 20_000 }).toBe(1);

    // The working subscription was never torn down: the screen is still live,
    // not a cleared tile waiting forever.
    await expect
      .poll(() => tileWidth(pair.bob, "tile-remote-screen-"), { timeout: 20_000 })
      .toBeGreaterThan(0);
    await expect(pair.bob.locator("#tiles")).toHaveAttribute("data-layout", "stage");

    // Carol is camera-only, but the SFU's screen shape gives every wanted
    // participant a Screen m-line, so her m-line is an empty, muted
    // placeholder. It must not become a stage tile: the stage stacks screen
    // tiles in one grid cell, so an empty one appended after the presenter's
    // paints over the share and only goes away when that peer leaves.
    //
    // Wait for the rebuild that includes Carol before counting: both cameras
    // must decode, and tracks are delivered in m-line order, so by the time
    // Carol's camera is visible her Screen slot has already been handled. A
    // bare poll for "1" would pass on the old subscription before the rebuild
    // commits and miss exactly this bug.
    await expect
      .poll(
        async () => {
          const all = await h.tiles(pair.bob);
          return all.filter(
            (t) => t.id.startsWith("tile-remote-") && !t.id.startsWith("tile-remote-screen-") && t.w > 0,
          ).length;
        },
        { timeout: 30_000 },
      )
      .toBe(2);
    expect(await screenTileCount(pair.bob)).toBe(1);
    await expect.poll(() => stageScreenWidth(pair.bob), { timeout: 20_000 }).toBeGreaterThan(0);

    // A stop -> re-share (the operator's second repro) still lands.
    await pair.alice.click("#b-screen");
    await expect(pair.alice.locator("#b-screen")).toHaveAttribute("aria-pressed", "false");
    await pair.alice.click("#b-screen");
    await expect(pair.alice.locator("#b-screen")).toHaveAttribute("aria-pressed", "true");
    await expect
      .poll(() => tileWidth(pair.bob, "tile-remote-screen-"), { timeout: 40_000 })
      .toBeGreaterThan(0);
    // Carol is still in the room: the re-shared screen must be the one on the
    // stage, not covered by her placeholder. The rebuild settles on 1 (the
    // presenter's) with the fix and on 2 without it, so a poll is decisive.
    await expect.poll(() => screenTileCount(pair.bob), { timeout: 20_000 }).toBe(1);
    await expect.poll(() => stageScreenWidth(pair.bob), { timeout: 40_000 }).toBeGreaterThan(0);
    expect((await h.shareState(pair.bob)).presenterId).toBe(pair.aliceId);
  });
});

// A browser whose camera and mic capture is denied (NotAllowedError) must still
// be able to share its screen: `getUserMedia` and `getDisplayMedia` are
// separate permissions, and the display is not the camera.
//
// Negative proof: the old disable rule was
// `btn.disabled = !sharing && (!mayShare() || media.getLocalStream() === null)`,
// so a denied camera left `#b-screen` disabled — the first assertion below is
// red under it and the click that follows never happens. The room's own error
// line ("No local capture …") proves the denial is real, and the SFU has no
// Rust-side change: its `Role::Pub` path accepts a trackless camera m-line as
// the ordinary "camera off" shape, so the wire proof is the viewer decoding the
// screen tile.
test.describe.serial("a camera-denied browser still shares its screen", () => {
  let ctxA: BrowserContext;
  let ctxB: BrowserContext;
  let alice: Page;
  let bob: Page;
  let aliceName: string;
  let aliceId: string;
  let room: string;

  test.beforeAll(async ({ browser }) => {
    ctxA = await browser.newContext();
    ctxB = await browser.newContext();
    alice = await ctxA.newPage();
    bob = await ctxB.newPage();
    // The denied window: exactly what Chrome reports when the camera/mic
    // permission is blocked. The picker is stubbed so the screen capture is a
    // real track without needing a headless desktop to capture.
    await alice.addInitScript(() => {
      navigator.mediaDevices.getUserMedia = () =>
        Promise.reject(new DOMException("Permission denied", "NotAllowedError"));
    });
    await h.installFakeDisplay(alice);
    await h.installFakeDisplay(bob);

    aliceName = h.accountId("e2esa");
    await h.signIn(alice, aliceName);
    room = await h.createRoom(alice);
    await h.signIn(bob, h.accountId("e2esb"));
    await h.joinRoom(bob, room);
    aliceId = await h.pidOf(alice, aliceName);
  });

  test.afterAll(async () => {
    await ctxA?.close();
    await ctxB?.close();
  });

  test("the share is enabled without a camera, goes out, and stops cleanly", async () => {
    // The denial is real: the room said so, and the camera/mic controls are
    // honestly dead. The share control is the one that must stay live.
    await expect(alice.locator("#room-error")).toContainText("No local capture");
    await expect(alice.locator("#b-cam")).toBeDisabled();
    await expect(alice.locator("#b-mic")).toBeDisabled();
    await expect(alice.locator("#b-screen")).toBeEnabled();
    await expect(alice.locator("#b-screen")).toHaveAttribute("aria-label", "Share screen");
    await expect(alice.locator("#b-screen")).toHaveAttribute("title", "Share screen");
    await expect(alice.locator("#b-screen")).not.toHaveAttribute("aria-pressed", "true");

    // The dock names its own icons: the screen control is the share glyph, the
    // Invite control is a person (never a monitor/share glyph), and the link is
    // the chain — so "share screen" and "invite" can never be swapped.
    await expect(alice.locator("#b-screen [data-icon]")).toHaveAttribute("data-icon", "share");
    await expect(alice.locator("#b-share [data-icon]")).toHaveAttribute("data-icon", "invite");
    await expect(alice.locator("#b-copy [data-icon]")).toHaveAttribute("data-icon", "link");

    // The header copy-link control carries its label as a tooltip too: the
    // `data-i18n-title` beside its `data-i18n-aria-label` is what makes the
    // icon-only glyph self-explanatory on hover. (The layout control's tooltip
    // is the room's own live label - "Gallery view" / "Speaker view", set by
    // `paintLayout` - so only the static one is asserted here.)
    await expect(alice.locator("#b-copy")).toHaveAttribute("aria-label", "Copy meeting link");
    await expect(alice.locator("#b-copy")).toHaveAttribute("title", "Copy meeting link");

    // Count the stop POSTs: the button must be the one that tells the room.
    let stops = 0;
    await alice.route("**/api/rooms/*/stop-share", (route) => {
      stops += 1;
      return route.continue();
    });

    // Clicking shares the display with no camera and no mic behind it.
    await alice.click("#b-screen");
    await expect(alice.locator("#b-screen")).toHaveAttribute("aria-pressed", "true");
    await expect(alice.locator("#b-screen")).toHaveAttribute("aria-label", "Stop sharing");
    await expect(alice.locator("#b-screen")).toHaveClass(/sharing/);
    // The dock keeps the share glyph while sharing: the accent tint, not a
    // slashed screen, carries the state.
    await expect(alice.locator("#b-screen [data-icon]")).toHaveAttribute("data-icon", "share");
    expect((await h.shareState(alice)).presenterId).toBe(aliceId);
    // One presenter at a time: the other seat's control is disabled and names
    // the busy reason, so it never invites a second claim (which 409s).
    await expect(bob.locator("#b-screen")).toBeDisabled();
    await expect(bob.locator("#b-screen")).toHaveAttribute("title", "Someone is already sharing screen");
    await expect
      .poll(() => tileWidth(alice, "tile-local-screen"), { timeout: 30_000 })
      .toBeGreaterThan(0);

    // The viewer decodes the screen through the SFU, which proves the publisher
    // offer (two video m-lines with `video_kinds`, a trackless camera, an audio
    // m-line with no track) was accepted and routed.
    await expect
      .poll(() => tileWidth(bob, "tile-remote-screen-"), { timeout: 40_000 })
      .toBeGreaterThan(0);

    // Stopping from the button tells the room exactly once and leaves no
    // publisher holding a screen that is already gone.
    await alice.click("#b-screen");
    await expect(alice.locator("#b-screen")).toHaveAttribute("aria-pressed", "false");
    await expect(alice.locator("#b-screen")).toBeEnabled();
    await expect(alice.locator("#tile-local-screen")).toHaveCount(0);
    await expect
      .poll(async () => (await h.shareState(bob)).presenterId, { timeout: 20_000 })
      .toBeNull();
    expect(stops, "one stop POST from the button, no echo").toBe(1);
    // No camera track exists here, so only the loosened guard closes the screen
    // publisher: prove the publisher is gone, not merely the room state.
    await expect.poll(() => h.pubStats(alice)).toEqual([]);
  });
});

// A browser with no `getDisplayMedia` at all (an insecure context, or an engine
// that never shipped it) must say so rather than hand the seat a control that
// fails on click.
//
// Negative proof: with the `room.shareUnsupported` branch removed,
// `shareBlockReason` returns `null`, `#b-screen` is enabled and labelled
// "Share screen", so the disabled assertion and both reason assertions below
// fail.
test.describe("a browser with no screen-capture API", () => {
  let ctx: BrowserContext;
  let page: Page;

  test.beforeAll(async ({ browser }) => {
    ctx = await browser.newContext();
    page = await ctx.newPage();
    // `getDisplayMedia` lives on `MediaDevices.prototype`; an own `undefined`
    // value shadows it, which is what an insecure context looks like.
    await page.addInitScript(() => {
      Object.defineProperty(navigator.mediaDevices, "getDisplayMedia", {
        value: undefined,
        configurable: true,
      });
    });
    await h.signIn(page, h.accountId("e2euns"));
    await h.createRoom(page);
  });

  test.afterAll(async () => {
    await ctx?.close();
  });

  test("the share control is disabled and names the reason", async () => {
    const reason = "Screen sharing is not available in this browser.";
    await expect(page.locator("#b-screen")).toBeDisabled();
    await expect(page.locator("#b-screen")).toHaveAttribute("title", reason);
    await expect(page.locator("#b-screen")).toHaveAttribute("aria-label", reason);
    await expect(page.locator("#b-screen")).not.toHaveAttribute("aria-pressed", "true");
  });
});
