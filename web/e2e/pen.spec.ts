// The pen: the floating dock starts hidden in the meeting, the dock button
// arms it, and its local ink layer really paints (and really undoes) on the
// Stage canvas. Everything here is local to one client - nothing on the wire -
// so the assertions are DOM and canvas pixels, not server fan-out.
//
// The share section adds the one geometric contract that is not local-only:
// ink drawn over a shared screen is normalised to the video's rendered content
// rectangle, so it stays locked to the picture across a resize.

import { test, expect, type Browser, type Page } from "@playwright/test";
import * as h from "./helpers";
import { shareFace } from "../src/share-face";

let pair: h.Pair;
let close: () => Promise<void>;

test.describe.serial("pen dock", () => {
  test.beforeAll(async ({ browser }) => {
    pair = await h.twoPersonRoom(browser);
    close = pair.close;
  });

  test.afterAll(async () => {
    await close?.();
  });

  /** True when any pixel on the ink canvas has been painted. */
  const inkPainted = (page: Page): Promise<boolean> =>
    page.evaluate(() => {
      const canvas = document.querySelector<HTMLCanvasElement>("#pen-canvas");
      const ctx = canvas?.getContext("2d");
      if (!canvas || !ctx) return false;
      // A reset/never-armed layer releases its backing store (width/height 0).
      if (!canvas.width || !canvas.height) return false;
      const data = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
      for (let i = 3; i < data.length; i += 4) {
        if (data[i] !== 0) return true;
      }
      return false;
    });

  /** The top-bar language select is the app's one language switch. */
  const setLang = (page: Page, lang: "en" | "vi"): Promise<void> =>
    page.evaluate((value) => {
      const select = document.getElementById("sel-lang") as HTMLSelectElement | null;
      if (!select) throw new Error("no language select");
      select.value = value;
      select.dispatchEvent(new Event("change"));
    }, lang);

  test("the pen starts off: the dock is hidden and a stage drag does not draw", async () => {
    const { alice } = pair;
    await expect(alice.locator("#pen-dock")).toBeHidden();
    await expect(alice.locator("#pen-canvas")).toHaveCount(1);
    await expect(alice.locator("#pen-canvas")).not.toHaveClass(/armed/);
    await expect(alice.locator("#b-pen")).toHaveAttribute("aria-pressed", "false");

    const box = await alice.locator("#pen-canvas").boundingBox();
    expect(box).not.toBeNull();
    if (!box) return;
    const mid = { x: box.x + box.width / 2, y: box.y + box.height / 2 };
    await alice.mouse.move(mid.x, mid.y);
    await alice.mouse.down();
    await alice.mouse.move(mid.x + 70, mid.y + 45, { steps: 8 });
    await alice.mouse.up();
    expect(await inkPainted(alice)).toBe(false);
  });

  test("the dock button opens the dock, arms the pen, and it folds both ways", async () => {
    const { alice } = pair;
    await alice.click("#b-pen");
    const dock = alice.locator("#pen-dock");
    await expect(dock).toBeVisible();
    await expect(alice.locator("#b-pen")).toHaveAttribute("aria-pressed", "true");
    // The fullscreen HUD's Pen mirror is the same switch, not a second state.
    await expect(alice.locator("#b-fs-pen")).toHaveAttribute("aria-pressed", "true");
    await expect(alice.locator("#pen-canvas")).toHaveClass(/armed/);
    // It is a toolbar with an accessible name, not a pile of unlabelled dots.
    await expect(dock).toHaveAttribute("role", "toolbar");
    await expect(dock).toHaveAttribute("aria-label", /Bút|Pen/);

    const fold = alice.locator("[data-pen-fold]");
    await fold.click();
    await expect(dock).toHaveClass(/fold/);
    await expect(alice.locator(".pd-body")).toBeHidden();
    await fold.click();
    await expect(dock).not.toHaveClass(/fold/);
    await expect(alice.locator(".pd-body")).toBeVisible();
  });

  test("the swatch names come from the catalogs and follow a language switch", async () => {
    const { alice } = pair;
    const english = {
      ink: "Ink",
      silver: "Silver",
      red: "Red",
      blue: "Blue",
      green: "Green",
      amber: "Amber",
    };
    for (const [key, name] of Object.entries(english)) {
      const swatch = alice.locator(`[data-pen-color="${key}"]`);
      await expect(swatch).toHaveAttribute("aria-label", name);
      await expect(swatch).toHaveAttribute("title", name);
    }
    await setLang(alice, "vi");
    const vietnamese = {
      ink: "Mực",
      silver: "Bạc",
      red: "Đỏ",
      blue: "Xanh dương",
      green: "Xanh lá",
      amber: "Hổ phách",
    };
    for (const [key, name] of Object.entries(vietnamese)) {
      const swatch = alice.locator(`[data-pen-color="${key}"]`);
      await expect(swatch).toHaveAttribute("aria-label", name);
      await expect(swatch).toHaveAttribute("title", name);
    }
    await setLang(alice, "en");
    await expect(alice.locator('[data-pen-color="ink"]')).toHaveAttribute("aria-label", "Ink");
  });

  test("the grip drags the dock and the position survives a reload", async () => {
    const { alice } = pair;
    const dock = alice.locator("#pen-dock");
    const before = await dock.boundingBox();
    const grip = await alice.locator(".pd-grip").boundingBox();
    expect(before).not.toBeNull();
    expect(grip).not.toBeNull();
    if (!before || !grip) return;
    // Grab the left of the grip: the fold button sits on the right.
    const from = { x: grip.x + 8, y: grip.y + grip.height / 2 };
    await alice.mouse.move(from.x, from.y);
    await alice.mouse.down();
    await alice.mouse.move(from.x + 60, from.y + 40, { steps: 6 });
    await alice.mouse.up();
    const after = await dock.boundingBox();
    expect(after).not.toBeNull();
    if (!after) return;
    expect(after.x).toBeGreaterThan(before.x + 30);
    expect(after.y).toBeGreaterThan(before.y + 20);
    const stored = await alice.evaluate(() => localStorage.getItem("or.pen.pos"));
    expect(stored).not.toBeNull();

    // A too-small window clamps the dock *for display* but must not rewrite
    // the stored spot: when the window comes back the dock is where it was.
    const viewport = alice.viewportSize();
    await alice.setViewportSize({ width: 700, height: 500 });
    expect(await alice.evaluate(() => localStorage.getItem("or.pen.pos"))).toEqual(stored);
    if (viewport) await alice.setViewportSize(viewport);
    // The restore is a ResizeObserver callback, so poll rather than reading the
    // box in the same tick as the resize.
    await expect
      .poll(
        async () => {
          const box = await dock.boundingBox();
          return box ? `${Math.round(box.x)},${Math.round(box.y)}` : "none";
        },
        { timeout: 5_000 },
      )
      .toBe(`${Math.round(after.x)},${Math.round(after.y)}`);
  });

  test("a stroke paints the canvas, and undo unpaints it", async () => {
    const { alice } = pair;
    const canvas = alice.locator("#pen-canvas");
    // The dock button armed the layer in the test above.
    await expect(canvas).toHaveClass(/armed/);

    const box = await canvas.boundingBox();
    expect(box).not.toBeNull();
    if (!box) return;
    const mid = { x: box.x + box.width / 2, y: box.y + box.height / 2 };
    await alice.mouse.move(mid.x, mid.y);
    await alice.mouse.down();
    await alice.mouse.move(mid.x + 70, mid.y + 45, { steps: 8 });
    await alice.mouse.up();
    expect(await inkPainted(alice)).toBe(true);

    await alice.locator('[data-pen-action="undo"]').click();
    expect(await inkPainted(alice)).toBe(false);
  });

  test("the text tool opens an inline field and commits on Enter", async () => {
    const { alice } = pair;
    await alice.locator('[data-pen-tool="txt"]').click();
    const canvas = alice.locator("#pen-canvas");
    const box = await canvas.boundingBox();
    if (!box) return;
    await alice.mouse.click(box.x + 200, box.y + 160);
    const field = alice.locator(".pen-text");
    await expect(field).toBeVisible();
    await field.fill("hello");
    await field.press("Enter");
    await expect(field).toHaveCount(0);
    expect(await inkPainted(alice)).toBe(true);
  });

  test("the dock button and P both put the pen away, and the stage stops drawing", async () => {
    const { alice } = pair;
    const dock = alice.locator("#pen-dock");
    await alice.click("#b-pen");
    await expect(dock).toBeHidden();
    await expect(alice.locator("#b-pen")).toHaveAttribute("aria-pressed", "false");
    await expect(alice.locator("#b-fs-pen")).toHaveAttribute("aria-pressed", "false");
    await expect(alice.locator("#pen-canvas")).not.toHaveClass(/armed/);

    // The text committed above is still on the canvas: a disarmed drag must
    // add no pixels, not clear what was already drawn.
    const before = await inkBox(alice);
    const box = await alice.locator("#pen-canvas").boundingBox();
    if (box) {
      const mid = { x: box.x + box.width / 2, y: box.y + box.height / 2 };
      await alice.mouse.move(mid.x, mid.y);
      await alice.mouse.down();
      await alice.mouse.move(mid.x + 60, mid.y + 40, { steps: 8 });
      await alice.mouse.up();
    }
    expect((await inkBox(alice))?.pixels).toBe(before?.pixels);

    // P is the same switch: on shows the dock, off hides it again.
    await alice.keyboard.press("p");
    await expect(dock).toBeVisible();
    await expect(alice.locator("#b-pen")).toHaveAttribute("aria-pressed", "true");
    await alice.keyboard.press("p");
    await expect(dock).toBeHidden();
    await expect(alice.locator("#pen-canvas")).not.toHaveClass(/armed/);
  });
});

// The share control is icon-only, so every face is an attribute pair. The pure
// helper is pinned branch by branch here: reverting one changes an exact
// object below. (The live wiring - aria-pressed and the catalog label on a real
// share - is asserted in the share section further down.)
test.describe("share control face", () => {
  test("every face keeps its label, pressed state and enablement", () => {
    expect(shareFace({ sharing: false, starting: false, stopping: false })).toEqual({
      face: "idle",
      labelKey: "room.shareScreenStart",
      pressed: false,
      disabled: false,
    });
    expect(shareFace({ sharing: false, starting: true, stopping: false })).toEqual({
      face: "starting",
      labelKey: "room.shareStarting",
      pressed: false,
      disabled: true,
    });
    expect(shareFace({ sharing: true, starting: false, stopping: false })).toEqual({
      face: "sharing",
      labelKey: "room.shareScreenStop",
      pressed: true,
      disabled: false,
    });
    expect(shareFace({ sharing: true, starting: false, stopping: true })).toEqual({
      face: "stop",
      labelKey: "room.shareStopping",
      pressed: true,
      disabled: true,
    });
  });

  test("a stop outranks a share, which outranks a start", () => {
    expect(shareFace({ sharing: true, starting: true, stopping: false }).face).toBe("sharing");
    expect(shareFace({ sharing: false, starting: true, stopping: true }).face).toBe("stop");
    expect(shareFace({ sharing: true, starting: true, stopping: true }).face).toBe("stop");
  });
});

/** The same room as the annotation gate: the picker is the only fake. */
async function twoPersonRoomWithScreen(browser: Browser): Promise<h.Pair> {
  const ctxA = await browser.newContext();
  const ctxB = await browser.newContext();
  const alice = await ctxA.newPage();
  const bob = await ctxB.newPage();
  await h.installFakeDisplay(alice);
  await h.installFakeDisplay(bob);

  const aliceName = h.accountId("e2epa");
  const bobName = h.accountId("e2epb");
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

type Rect = { x: number; y: number; w: number; h: number };

/**
 * The video picture's rect in #pen-canvas CSS px, computed independently of
 * the app: the video element's own box and intrinsic aspect, `contain`-fit,
 * relative to the canvas. Native (1:1) mode has no fit: the video's box is the
 * picture.
 */
const contentRect = (page: Page): Promise<Rect | null> =>
  page.evaluate(() => {
    const canvas = document.querySelector<HTMLCanvasElement>("#pen-canvas");
    const tiles = [...document.querySelectorAll<HTMLElement>("#tiles .tile.screen")];
    const tile = tiles[tiles.length - 1];
    const video = tile?.querySelector("video");
    if (!canvas || !tile || !video) return null;
    const cr = canvas.getBoundingClientRect();
    const vr = video.getBoundingClientRect();
    const x = vr.left - cr.left;
    const y = vr.top - cr.top;
    if (tile.classList.contains("native")) return { x, y, w: vr.width, h: vr.height };
    const aspect =
      video.videoWidth > 0 && video.videoHeight > 0 ? video.videoWidth / video.videoHeight : 16 / 9;
    let w: number;
    let h: number;
    if (vr.width / vr.height >= aspect) {
      h = vr.height;
      w = h * aspect;
    } else {
      w = vr.width;
      h = w / aspect;
    }
    return { x: x + (vr.width - w) / 2, y: y + (vr.height - h) / 2, w, h };
  });

/** Wait until the picture rect exists and satisfies `pred`, then return it. */
async function waitRect(page: Page, pred: (rect: Rect) => boolean, what: string): Promise<Rect> {
  const rect = await h.poll(
    () => contentRect(page),
    (r) => r !== null && pred(r),
    20_000,
    what,
  );
  if (!rect) throw new Error(`${what}: no picture rect`);
  return rect;
}

/** The painted ink's bounding box in canvas CSS px, or null when empty. */
const inkBox = (
  page: Page,
): Promise<{ x: number; y: number; w: number; h: number; pixels: number } | null> =>
  page.evaluate(() => {
    const canvas = document.querySelector<HTMLCanvasElement>("#pen-canvas");
    const ctx = canvas?.getContext("2d");
    if (!canvas || !ctx) return null;
    if (!canvas.width || !canvas.height) return null;
    const { data, width, height } = ctx.getImageData(0, 0, canvas.width, canvas.height);
    let minX = Infinity;
    let minY = Infinity;
    let maxX = -Infinity;
    let maxY = -Infinity;
    let pixels = 0;
    for (let y = 0; y < height; y++) {
      for (let x = 0; x < width; x++) {
        if (data[(y * width + x) * 4 + 3] === 0) continue;
        pixels++;
        if (x < minX) minX = x;
        if (x > maxX) maxX = x;
        if (y < minY) minY = y;
        if (y > maxY) maxY = y;
      }
    }
    if (pixels === 0) return null;
    const scale = canvas.width / canvas.getBoundingClientRect().width;
    return {
      x: minX / scale,
      y: minY / scale,
      w: (maxX - minX) / scale,
      h: (maxY - minY) / scale,
      pixels,
    };
  });

/** Draw one straight stroke between two canvas-space points. */
async function drawLine(page: Page, a: { x: number; y: number }, b: { x: number; y: number }): Promise<void> {
  const box = await page.locator("#pen-canvas").boundingBox();
  if (!box) throw new Error("no pen canvas");
  await page.mouse.move(box.x + a.x, box.y + a.y);
  await page.mouse.down();
  await page.mouse.move(box.x + b.x, box.y + b.y, { steps: 10 });
  await page.mouse.up();
}

/** A point inside the canvas but in the letterbox around the picture. */
const letterboxPoint = (page: Page, rect: Rect): Promise<{ x: number; y: number } | null> =>
  page.evaluate((r) => {
    const canvas = document.querySelector<HTMLCanvasElement>("#pen-canvas");
    if (!canvas) return null;
    const cr = canvas.getBoundingClientRect();
    // Prefer the horizontal margin (a wide tile pillarboxes), then vertical.
    if (r.x > 24) return { x: r.x / 2, y: r.y + r.h / 2 };
    const right = cr.width - (r.x + r.w);
    if (right > 24) return { x: r.x + r.w + right / 2, y: r.y + r.h / 2 };
    if (r.y > 24) return { x: r.x + r.w / 2, y: r.y / 2 };
    return null;
  }, rect);

/** The ink is inside the picture and follows the normalised endpoints. */
function expectLocked(
  ink: { x: number; y: number; w: number; h: number } | null,
  rect: Rect,
  a: number,
  b: number,
  what: string,
): void {
  expect(ink, `${what}: ink painted`).not.toBeNull();
  if (!ink) return;
  const x0 = rect.x + rect.w * a;
  const x1 = rect.x + rect.w * b;
  const y = rect.y + rect.h * 0.5;
  // Never in the letterbox ...
  expect(ink.x, `${what}: ink starts inside the picture`).toBeGreaterThanOrEqual(rect.x - 3);
  expect(ink.y, `${what}: ink top inside the picture`).toBeGreaterThanOrEqual(rect.y - 3);
  expect(ink.x + ink.w, `${what}: ink ends inside the picture`).toBeLessThanOrEqual(rect.x + rect.w + 3);
  expect(ink.y + ink.h, `${what}: ink bottom inside the picture`).toBeLessThanOrEqual(rect.y + rect.h + 3);
  // ... and it sits on the normalised stroke, not on the canvas.
  expect(Math.abs(ink.x - x0), `${what}: start x`).toBeLessThanOrEqual(6);
  expect(Math.abs(ink.x + ink.w - x1), `${what}: end x`).toBeLessThanOrEqual(6);
  expect(Math.abs(ink.y + ink.h / 2 - y), `${what}: centre y`).toBeLessThanOrEqual(4);
}

test.describe.serial("pen over a share", () => {
  let sharePair: h.Pair;

  test.beforeAll(async ({ browser }) => {
    sharePair = await twoPersonRoomWithScreen(browser);
  });

  test.afterAll(async () => {
    await sharePair?.close();
  });

  test("ink stays locked to the video content across a resize", async () => {
    const page = sharePair.alice;
    await expect(page.locator("#b-screen")).toHaveAttribute("aria-label", "Share screen");
    await page.click("#b-screen");
    await expect(page.locator("#b-screen")).toHaveAttribute("aria-pressed", "true");
    // The annotation layer derives the picture rect; wait until it is live,
    // then wait for the video's own box to exist.
    await h.poll(() => h.annRect(page), (r) => r !== null, 40_000, "alice: annotation geometry over the share");
    const first = await waitRect(page, (r) => r.w > 0 && r.h > 0, "alice: video content rect");

    // The share control's live face: pressed, and named by the catalog.
    await expect(page.locator("#b-screen")).toHaveAttribute("aria-label", "Stop sharing");

    // The pen is off by default: the dock button arms it before drawing.
    await page.click("#b-pen");
    await expect(page.locator("#pen-canvas")).toHaveClass(/armed/);

    await drawLine(
      page,
      { x: first.x + first.w * 0.3, y: first.y + first.h * 0.5 },
      { x: first.x + first.w * 0.7, y: first.y + first.h * 0.5 },
    );
    const ink1 = await inkBox(page);
    expectLocked(ink1, first, 0.3, 0.7, "first draw");

    // A point in the letterbox is rejected: no new ink, no moved ink.
    const outside = await letterboxPoint(page, first);
    expect(outside, "the share leaves a letterbox at this viewport").not.toBeNull();
    if (outside && ink1) {
      const box = await page.locator("#pen-canvas").boundingBox();
      if (box) await page.mouse.click(box.x + outside.x, box.y + outside.y);
      const ink2 = await inkBox(page);
      expect(ink2?.pixels, "a letterbox click adds no ink").toBe(ink1.pixels);
    }

    // Resize: the picture re-flows; the same stroke must follow it.
    await page.setViewportSize({ width: 1000, height: 640 });
    const second = await waitRect(page, (r) => Math.abs(r.w - first.w) > 1, "alice: content rect after the resize");
    await expect
      .poll(
        async () => {
          const ink = await inkBox(page);
          return ink ? Math.abs(ink.x - (second.x + second.w * 0.3)) : null;
        },
        { message: "the stroke follows the resized picture" },
      )
      .toBeLessThan(7);
    expectLocked(await inkBox(page), second, 0.3, 0.7, "after resize");

    // The sharing face is re-labelled by the catalogs on a language switch.
    await page.evaluate(() => {
      const select = document.getElementById("sel-lang") as HTMLSelectElement | null;
      if (!select) throw new Error("no language select");
      select.value = "vi";
      select.dispatchEvent(new Event("change"));
    });
    await expect(page.locator("#b-screen")).toHaveAttribute("aria-label", "Dừng chia sẻ");
  });
});
