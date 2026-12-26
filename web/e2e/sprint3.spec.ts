// Sprint 3 regression suite (Web-only, default Playwright config).
//
// Covers the Web exit criteria: above-the-fold Welcome/Share at 1280x800,
// the 320 px quick-device popover, error-toast vs reaction-picker overlap,
// breakout toast vs member HUD gap, the single whiteboard toolbar, fullscreen
// HUD/annotation idle + zoom preservation + in-fullscreen pen, overflow dead
// rows, active-indigo/red-CTA semantics in both themes, VI drawer tabs and the
// share-link/solo-tile/number-input micro layouts.

import { test, expect, type Browser, type BrowserContext, type Page } from "@playwright/test";
import * as h from "./helpers";

test.use({ locale: "en-US" });

type Box = { x: number; y: number; width: number; height: number };

function overlapArea(a: Box, b: Box): number {
  const w = Math.max(0, Math.min(a.x + a.width, b.x + b.width) - Math.max(a.x, b.x));
  const h = Math.max(0, Math.min(a.y + a.height, b.y + b.height) - Math.max(a.y, b.y));
  return w * h;
}

async function setLang(page: Page, lang: "en" | "vi"): Promise<void> {
  await page.evaluate((value) => {
    const sel = document.getElementById("sel-lang") as HTMLSelectElement | null;
    if (!sel) throw new Error("language select missing");
    sel.value = value;
    sel.dispatchEvent(new Event("change"));
  }, lang);
  await expect(page.locator("html")).toHaveAttribute("lang", lang);
}

async function setTheme(page: Page, theme: "light" | "dark"): Promise<void> {
  await page.evaluate((value) => {
    const sel = document.getElementById("set-theme") as HTMLSelectElement | null;
    if (!sel) throw new Error("theme select missing");
    sel.value = value;
    sel.dispatchEvent(new Event("change"));
  }, theme);
  await expect(page.locator("html")).toHaveAttribute("data-theme", theme);
}

/** WCAG contrast of an element's ink against its own solid background. */
async function contrastOf(page: Page, selector: string): Promise<{ color: string; bg: string; ratio: number }> {
  const result = await page.evaluate((sel) => {
    type RGBA = { r: number; g: number; b: number; a: number };
    const parse = (css: string): RGBA => {
      const m = css.match(/rgba?\(([^)]+)\)/i);
      if (!m) throw new Error(`unparsed color: ${css}`);
      const p = (m[1] ?? "")
        .split(/[,\s/]+/)
        .filter(Boolean)
        .map((v) => Number.parseFloat(v));
      return { r: p[0] ?? 0, g: p[1] ?? 0, b: p[2] ?? 0, a: p[3] ?? 1 };
    };
    const lum = (c: RGBA): number => {
      const lin = (v: number): number => {
        const s = v / 255;
        return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
      };
      return 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b);
    };
    const el = document.querySelector<HTMLElement>(sel);
    if (!el) return null;
    const cs = getComputedStyle(el);
    const fg = parse(cs.color);
    const bg = parse(cs.backgroundColor);
    const l1 = lum(fg);
    const l2 = lum(bg);
    const hi = Math.max(l1, l2);
    const lo = Math.min(l1, l2);
    return { color: cs.color, bg: cs.backgroundColor, ratio: (hi + 0.05) / (lo + 0.05) };
  }, selector);
  if (!result) throw new Error(`missing ${selector}`);
  return result;
}

async function singleRoom(
  browser: Browser,
  viewport = { width: 1280, height: 800 },
): Promise<{ ctx: BrowserContext; page: Page; close: () => Promise<void> }> {
  const ctx = await browser.newContext({ viewport, locale: "en-US" });
  const page = await ctx.newPage();
  await h.signIn(page, h.accountId("s3"));
  await h.createRoom(page);
  await expect(page.locator("#view-room")).toBeVisible();
  return { ctx, page, close: async () => ctx.close() };
}

test.describe("welcome and share fit 1280x800", () => {
  test("Welcome and Share fit above the fold with primary CTAs visible", async ({ browser }) => {
    const ctx = await browser.newContext({ viewport: { width: 1280, height: 800 }, locale: "en-US" });
    const page = await ctx.newPage();
    try {
      await h.signIn(page, h.accountId("s3fold"));
      await expect(page.locator("#view-welcome")).toBeVisible();
      const welcome = await page.evaluate(() => ({
        scrollHeight: document.documentElement.scrollHeight,
        ctaBottom: document.getElementById("b-create")?.getBoundingClientRect().bottom ?? 9999,
        joinBottom: document.querySelector("#join-form button")?.getBoundingClientRect().bottom ?? 9999,
      }));
      expect(welcome.scrollHeight, "welcome scrollHeight <= 800").toBeLessThanOrEqual(800);
      expect(welcome.ctaBottom, "Create CTA bottom <= 790").toBeLessThanOrEqual(790);
      expect(welcome.joinBottom, "Join CTA bottom <= 790").toBeLessThanOrEqual(790);

      // A long room id forces the invite URL to wrap in the Share card.
      const longRoom = `s3wrap-${"a".repeat(44)}-${Date.now().toString(36)}`;
      await page.fill("#f-new-room", longRoom);
      await page.click("#b-create");
      await expect(page.locator("#view-share")).toBeVisible();
      await page.evaluate(() => document.fonts.ready);
      const share = await page.evaluate(() => {
        const bottom = (id: string): number => {
          const el = document.getElementById(id);
          return el ? el.getBoundingClientRect().bottom : 9999;
        };
        const link = document.getElementById("share-link") as HTMLElement | null;
        const cs = link ? getComputedStyle(link) : null;
        const roomCode = document.getElementById("share-room") as HTMLElement | null;
        const roomCs = roomCode ? getComputedStyle(roomCode) : null;
        return {
          scrollHeight: document.documentElement.scrollHeight,
          enter: bottom("b-enter"),
          copy: bottom("b-copy-link"),
          copyRoom: bottom("b-copy-room"),
          back: bottom("b-share-back"),
          linkText: link?.textContent ?? "",
          linkWhiteSpace: cs?.whiteSpace ?? "",
          linkOverflowWrap: cs?.overflowWrap ?? "",
          linkTextOverflow: cs?.textOverflow ?? "",
          linkOverflow: cs?.overflow ?? "",
          linkBox: link
            ? { scrollWidth: link.scrollWidth, clientWidth: link.clientWidth, height: link.getBoundingClientRect().height }
            : null,
          roomBox: roomCode
            ? {
                scrollWidth: roomCode.scrollWidth,
                clientWidth: roomCode.clientWidth,
                scrollHeight: roomCode.scrollHeight,
                clientHeight: roomCode.clientHeight,
                height: roomCode.getBoundingClientRect().height,
                overflow: roomCs?.overflow ?? "",
                wordBreak: roomCs?.wordBreak ?? "",
              }
            : null,
        };
      });
      expect(share.scrollHeight, "share scrollHeight <= 800").toBeLessThanOrEqual(800);
      for (const [name, bottom] of [
        ["enter", share.enter],
        ["copy", share.copy],
        ["copy room", share.copyRoom],
        ["back", share.back],
      ] as const) {
        expect(bottom, `${name} bottom <= 790`).toBeLessThanOrEqual(790);
      }
      expect(share.linkText).toContain(encodeURIComponent(longRoom));
      expect(share.linkWhiteSpace).toBe("normal");
      expect(["anywhere", "break-word"]).toContain(share.linkOverflowWrap);
      expect(share.linkTextOverflow).toBe("clip");
      expect(share.linkOverflow).toBe("visible");
      expect(share.linkBox).not.toBeNull();
      expect(share.linkBox!.scrollWidth, "link does not ellipsize/clip").toBeLessThanOrEqual(
        share.linkBox!.clientWidth + 1,
      );
      expect(share.linkBox!.height, "link keeps at least the 44px credential box").toBeGreaterThanOrEqual(44);
      expect(share.roomBox, "meeting id box measured").not.toBeNull();
      expect(share.roomBox!.scrollWidth, "meeting id does not overflow horizontally").toBeLessThanOrEqual(
        share.roomBox!.clientWidth + 1,
      );
      expect(
        share.roomBox!.scrollHeight,
        "meeting id box grows to fit every wrapped line instead of spilling out",
      ).toBeLessThanOrEqual(share.roomBox!.clientHeight + 1);
      expect(share.roomBox!.height, "meeting id keeps at least the 44px credential height").toBeGreaterThanOrEqual(
        44,
      );
    } finally {
      await ctx.close();
    }
  });
});

test("quick device popover stays inside a 320x700 viewport with opaque contrast", async ({ browser }) => {
  const ctx = await browser.newContext({ viewport: { width: 320, height: 700 }, locale: "en-US" });
  const page = await ctx.newPage();
  try {
    await h.signIn(page, h.accountId("s3dev"));
    await h.createRoom(page);
    await expect(page.locator("#view-room")).toBeVisible();
    await page.evaluate(() => (document.getElementById("b-mic-devices") as HTMLElement | null)?.click());
    const quick = page.locator("#p-quick");
    await expect(quick).toBeVisible();
    await expect(page.locator("#p-quick-mics > *").first()).toBeVisible();
    await quick.evaluate((el) =>
      Promise.all(
        el.getAnimations().map((a) =>
          a.finished.then(
            () => undefined,
            () => undefined,
          ),
        ),
      ),
    );
    const box = await quick.boundingBox();
    expect(box, "popover box").not.toBeNull();
    if (!box) throw new Error("popover box missing");
    expect(box.x, "left >= 8").toBeGreaterThanOrEqual(8);
    expect(box.x + box.width, "right <= 312").toBeLessThanOrEqual(312);

    const pop = await page.evaluate(() => {
      const el = document.getElementById("p-quick") as HTMLElement;
      const cs = getComputedStyle(el);
      const list = el.querySelector(".dev-list") as HTMLElement;
      const lcs = list ? getComputedStyle(list) : null;
      const item = el.querySelector(".dev-item") as HTMLElement | null;
      const ics = item ? getComputedStyle(item) : null;
      const bg = cs.backgroundColor.match(/rgba?\(([^)]+)\)/i);
      const parts = (bg?.[1] ?? "0,0,0,0").split(/[,\s/]+/).filter(Boolean).map(Number);
      return {
        alpha: parts[3] ?? 1,
        backdrop: cs.backdropFilter,
        listOverflowY: lcs?.overflowY ?? "",
        listMaxHeight: lcs?.maxHeight ?? "",
        itemColor: ics?.color ?? "",
        itemBg: ics?.backgroundColor ?? "",
        maxHeight: cs.maxHeight,
        overflowY: cs.overflowY,
      };
    });
    expect(pop.alpha, "popover surface is opaque").toBe(1);
    expect(pop.backdrop === "none" || pop.backdrop === "", "no blur reliance").toBe(true);
    expect(pop.listOverflowY).toBe("auto");
    expect(pop.listMaxHeight).not.toBe("none");
    expect(pop.overflowY).toBe("auto");
    expect(pop.maxHeight).not.toBe("none");
    const itemContrast = await page.evaluate(() => {
      const item = document.querySelector<HTMLElement>("#p-quick .dev-item");
      const popEl = document.getElementById("p-quick") as HTMLElement;
      if (!item) return null;
      const parse = (css: string): number[] => {
        const m = css.match(/rgba?\(([^)]+)\)/i);
        return (m?.[1] ?? "0,0,0,0").split(/[,\s/]+/).filter(Boolean).map(Number);
      };
      const lum = (p: number[]): number => {
        const lin = (v: number): number => {
          const s = v / 255;
          return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
        };
        return 0.2126 * lin(p[0] ?? 0) + 0.7152 * lin(p[1] ?? 0) + 0.0722 * lin(p[2] ?? 0);
      };
      const fg = parse(getComputedStyle(item).color);
      const bg = parse(getComputedStyle(popEl).backgroundColor);
      const l1 = lum(fg);
      const l2 = lum(bg);
      return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
    });
    expect(itemContrast, "device row text clears AA").not.toBeNull();
    expect(itemContrast!).toBeGreaterThanOrEqual(4.5);
  } finally {
    await ctx.close();
  }
});

test("a room error closes the reaction picker: zero overlap", async ({ browser }) => {
  const room = await singleRoom(browser);
  const { page } = room;
  try {
    await page.evaluate(() => {
      Object.defineProperty(navigator, "clipboard", {
        configurable: true,
        value: { writeText: () => Promise.reject(new Error("denied")) },
      });
    });
    await page.click("#b-reaction");
    await expect(page.locator("#reaction-picker")).toBeVisible();
    await page.click("#b-copy");
    await expect(page.locator("#room-error")).toBeVisible();
    await expect(page.locator("#reaction-picker")).toBeHidden();
    const pickerBox = await page.locator("#reaction-picker").boundingBox();
    const toastBox = await page.locator("#room-error").boundingBox();
    expect(toastBox, "room error toast visible").not.toBeNull();
    const area = pickerBox && toastBox ? overlapArea(pickerBox, toastBox) : 0;
    expect(area, "toast/picker overlap area === 0").toBe(0);
    await page.click("#b-room-error-close");
    await expect(page.locator("#room-error")).toBeHidden();
  } finally {
    await room.close();
  }
});

test("breakout broadcast toast sits >=8px below the member HUD with zero overlap", async ({ browser }) => {
  const pair = await h.twoPersonRoom(browser, ["camera", "microphone"]);
  const { alice: host, bob: guest, bobName } = pair;
  try {
    // twoPersonRoom uses bare contexts (Playwright's default 1280x720); the
    // Breakout dock/solo-tile requirement is specifically 1280x800.
    await guest.setViewportSize({ width: 1280, height: 800 });
    await expect(host.locator("#b-breakout")).toBeVisible({ timeout: 30_000 });
    await host.click("#b-breakout");
    await expect(host.locator("#dlg-breakout")).toBeVisible();
    await expect(host.locator("#breakout-setup")).toBeVisible();

    // Both numeric inputs share the 42px control height.
    const countHeight = await host.locator("#b-room-count").evaluate((el) => el.getBoundingClientRect().height);
    expect(Math.abs(countHeight - 42), "room-count input height 42").toBeLessThanOrEqual(1);

    await host.fill("#b-room-count", "2");
    await host.dispatchEvent("#b-room-count", "change");
    await host.selectOption("#b-mode", "manual");
    const row = host.locator(`#b-assignments .breakout-assign-row[data-name="${bobName}"] select`);
    await expect(row).toHaveCount(1);
    await row.selectOption("1");
    await host.click("#b-breakout-open");
    await h.poll(
      () => h.breakoutState(guest),
      (state) => state.roomIndex === 1 && !state.transitioning,
      45_000,
      "guest seated in breakout room 1",
    );
    const closeHeight = await host.locator("#b-close-countdown").evaluate((el) => el.getBoundingClientRect().height);
    expect(Math.abs(closeHeight - 42), "close-countdown input height 42").toBeLessThanOrEqual(1);

    if (!(await host.locator("#dlg-breakout").isVisible())) await host.click("#b-breakout");
    await expect(host.locator("#dlg-breakout")).toBeVisible();
    const text = h.accountId("s3bcast");
    await host.fill("#b-announce-input", text);
    await host.click("#b-announce-send");
    await expect(guest.locator("#breakout-toast-text")).toHaveText(text);
    // The host in the main room receives the same broadcast with no member
    // HUD: the fixed toast must sit >=8px below the room header, never over it.
    await expect(host.locator("#breakout-toast-text")).toHaveText(text);
    await expect
      .poll(
        () =>
          host.evaluate(() => {
            const toast = document.getElementById("breakout-toast")?.getBoundingClientRect();
            const header = document.querySelector(".room-header")?.getBoundingClientRect();
            if (!toast || !header) return -999;
            return toast.top - header.bottom;
          }),
        { timeout: 4_000 },
      )
      .toBeGreaterThanOrEqual(7.5);
    const hostToast = await host.evaluate(() => {
      const toast = document.getElementById("breakout-toast") as HTMLElement;
      const header = document.querySelector(".room-header") as HTMLElement;
      const a = toast.getBoundingClientRect();
      const b = header.getBoundingClientRect();
      const w = Math.max(0, Math.min(a.right, b.right) - Math.max(a.left, b.left));
      const h = Math.max(0, Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top));
      return { top: a.top, headerBottom: b.bottom, overlap: w * h };
    });
    expect(hostToast.overlap, "no-HUD toast/header overlap area === 0").toBe(0);
    await expect(guest.locator("#breakout-hud")).toBeVisible();
    // The move tears down the old room's subscriber/publisher; a stale refused
    // offer from that room must not surface as a 401 toast in the new one.
    await guest.waitForTimeout(700);
    await expect(guest.locator("#room-error")).toBeHidden();
    // Copy puts a fresh info banner up (2.5 s) while the broadcast toast (8 s)
    // is still showing. Measure immediately after it appears and keep the
    // settle poll well inside the banner lifetime; every box is required to be
    // genuinely visible (not display:none with a zero rect).
    await guest.click("#b-copy");
    await expect(guest.locator("#room-banner")).toBeVisible({ timeout: 5_000 });

    // Guest Breakout at 1280x800: HUD + banner + toast + solo stage must not
    // push the 64px dock below the fold. Poll until settled, then assert the
    // dock/controls fit inside 800px, the solo tile fits its stage row, and
    // all overlay/dock/tile intersections are 0.
    await expect
      .poll(
        () =>
          guest.evaluate(() => {
            const vis = (el: Element | null): boolean => {
              if (!el) return false;
              const he = el as HTMLElement;
              const cs = getComputedStyle(el);
              const r = el.getBoundingClientRect();
              return !he.hidden && cs.display !== "none" && cs.visibility !== "hidden" && r.width > 0 && r.height > 0;
            };
            const w = document.querySelector("#view-room > .controlbar-wrap");
            const d = document.querySelector("#view-room > .controlbar-wrap .controlbar");
            const hud = document.getElementById("breakout-hud");
            const toast = document.getElementById("breakout-toast");
            const banner = document.getElementById("room-banner");
            const tile = document.querySelector("#tiles > .tile");
            const tiles = document.getElementById("tiles");
            const empty = document.getElementById("stage-empty");
            if (![w, d, hud, toast, banner, tile, tiles, empty].every(vis)) return 9999;
            const a = hud!.getBoundingClientRect();
            const b = toast!.getBoundingClientRect();
            const c = banner!.getBoundingClientRect();
            const dd = d!.getBoundingClientRect();
            const ww = w!.getBoundingClientRect();
            const tt = tile!.getBoundingClientRect();
            const ts = tiles!.getBoundingClientRect();
            const ee = empty!.getBoundingClientRect();
            const ov = (p: DOMRect, q: DOMRect): number =>
              Math.max(0, Math.min(p.right, q.right) - Math.max(p.left, q.left)) *
              Math.max(0, Math.min(p.bottom, q.bottom) - Math.max(p.top, q.top));
            const expectedH = innerHeight - 330 - 50 - 51;
            const expectedW = (expectedH * 16) / 9;
            return Math.max(
              Math.abs(innerWidth - 1280),
              Math.abs(innerHeight - 800),
              document.documentElement.scrollHeight - innerHeight,
              dd.bottom - innerHeight,
              ww.bottom - innerHeight,
              tt.height - (expectedH + 2),
              tt.width - (expectedW + 2),
              ts.top - tt.top - 1.5,
              tt.bottom - ts.bottom - 1.5,
              7.5 - (b.top - a.bottom),
              7.5 - (b.top - c.bottom),
              7.5 - (dd.top - b.bottom),
              7.5 - (dd.top - ee.bottom),
              ov(a, b),
              ov(a, c),
              ov(c, b),
              ov(a, dd),
              ov(c, dd),
              ov(b, dd),
              ov(tt, c),
              ov(tt, ee),
            );
          }),
        { timeout: 2_000 },
      )
      .toBeLessThanOrEqual(0.5);
    await expect(guest.locator("#view-room > .controlbar-wrap .controlbar")).toBeVisible();
    for (const sel of ["#b-mic", "#b-cam", "#b-leave"]) await expect(guest.locator(sel)).toBeVisible();

    const g = await guest.evaluate(() => {
      const rect = (sel: string): (Box & { visible: boolean }) | null => {
        const el = document.querySelector<HTMLElement>(sel);
        if (!el) return null;
        const cs = getComputedStyle(el);
        const r = el.getBoundingClientRect();
        return {
          x: r.x,
          y: r.y,
          width: r.width,
          height: r.height,
          visible: !el.hidden && cs.display !== "none" && cs.visibility !== "hidden" && r.width > 0 && r.height > 0,
        };
      };
      return {
        viewport: { width: window.innerWidth, height: window.innerHeight },
        scrollHeight: document.documentElement.scrollHeight,
        wrap: rect("#view-room > .controlbar-wrap"),
        dock: rect("#view-room > .controlbar-wrap .controlbar"),
        hud: rect("#breakout-hud"),
        banner: rect("#room-banner"),
        toast: rect("#breakout-toast"),
        tile: rect("#tiles > .tile"),
        tiles: rect("#tiles"),
        stageEmpty: rect("#stage-empty"),
        controls: ["#b-mic", "#b-cam", "#b-leave"].map((sel) => ({ sel, box: rect(sel) })),
      };
    });
    expect(g.viewport, "guest viewport is 1280x800").toEqual({ width: 1280, height: 800 });
    expect(g.scrollHeight, "guest Breakout scrollHeight <= 800").toBeLessThanOrEqual(800.5);
    const required = [g.wrap, g.dock, g.hud, g.banner, g.toast, g.tile, g.tiles, g.stageEmpty];
    expect(required.every((box) => box?.visible), "guest Breakout boxes present and visible").toBe(true);
    expect(g.dock!.height, "meeting dock visible height").toBeGreaterThanOrEqual(44);
    expect(g.dock!.y, "meeting dock top within viewport").toBeGreaterThanOrEqual(0);
    expect(g.dock!.y + g.dock!.height, "dock.bottom <= 800").toBeLessThanOrEqual(800.5);
    expect(g.wrap!.y + g.wrap!.height, "controlbar wrap bottom <= 800").toBeLessThanOrEqual(800.5);
    for (const { sel, box } of g.controls) {
      expect(box?.visible, `${sel} visible`).toBe(true);
      if (!box) continue;
      expect(box.x, `${sel} left >= 0`).toBeGreaterThanOrEqual(0);
      expect(box.y, `${sel} top >= 0`).toBeGreaterThanOrEqual(0);
      expect(box.x + box.width, `${sel} right <= 1280`).toBeLessThanOrEqual(1280.5);
      expect(box.y + box.height, `${sel} bottom <= 800`).toBeLessThanOrEqual(800.5);
    }
    const boxes = [
      ["breakout HUD", g.hud!],
      ["room banner", g.banner!],
      ["breakout toast", g.toast!],
      ["meeting dock", g.dock!],
    ] as const;
    for (let i = 0; i < boxes.length; i += 1) {
      for (let j = i + 1; j < boxes.length; j += 1) {
        expect(overlapArea(boxes[i]![1], boxes[j]![1]), `${boxes[i]![0]}/${boxes[j]![0]} overlap === 0`).toBe(0);
      }
    }
    expect(g.banner!.y - (g.hud!.y + g.hud!.height), "banner >= 8px below HUD").toBeGreaterThanOrEqual(7.5);
    expect(g.toast!.y - (g.banner!.y + g.banner!.height), "toast >= 8px below banner").toBeGreaterThanOrEqual(7.5);
    expect(g.dock!.y - (g.toast!.y + g.toast!.height), "toast clears dock by >= 8px").toBeGreaterThanOrEqual(7.5);

    // The solo tile must shrink for the HUD+banner rows instead of overflowing
    // its #tiles row or colliding with the banner/empty state/dock.
    const expectedTileH = g.viewport.height - 330 - 50 - 51;
    const expectedTileW = (expectedTileH * 16) / 9;
    expect(g.tile!.height, "solo tile height budget with HUD+banner").toBeGreaterThan(200);
    expect(g.tile!.height, "solo tile height <= 800-330-HUD-banner").toBeLessThanOrEqual(expectedTileH + 2);
    expect(g.tile!.width, "solo tile width <= 16:9 budget").toBeLessThanOrEqual(expectedTileW + 2);
    expect(g.tile!.y, "tile top inside #tiles").toBeGreaterThanOrEqual(g.tiles!.y - 1.5);
    expect(g.tile!.y + g.tile!.height, "tile bottom inside #tiles").toBeLessThanOrEqual(g.tiles!.y + g.tiles!.height + 1.5);
    expect(overlapArea(g.tile!, g.banner!), "tile/banner overlap === 0").toBe(0);
    expect(overlapArea(g.tile!, g.stageEmpty!), "tile/stage-empty overlap === 0").toBe(0);
    expect(g.stageEmpty!.y + g.stageEmpty!.height, "empty state above dock").toBeLessThanOrEqual(g.dock!.y - 7.5);
  } finally {
    await pair.close();
  }
});

test("whiteboard open shows one toolbar: pen dock and pen canvas are hidden", async ({ browser }) => {
  const room = await singleRoom(browser);
  const { page } = room;
  try {
    await page.click("#b-pen");
    await expect(page.locator("#pen-canvas")).toHaveClass(/armed/);
    await expect(page.locator("#pen-dock")).toBeVisible();
    await page.click("#b-whiteboard");
    await expect(page.locator("#wb-panel")).toBeVisible();
    const state = await page.evaluate(() => ({
      dockDisplay: getComputedStyle(document.getElementById("pen-dock") as HTMLElement).display,
      canvasDisplay: getComputedStyle(document.getElementById("pen-canvas") as HTMLElement).display,
      textDisplay: getComputedStyle(document.querySelector(".pen-text-host") as HTMLElement).display,
      wbDisplay: getComputedStyle(document.getElementById("wb-panel") as HTMLElement).display,
      penPressed: document.getElementById("b-pen")?.getAttribute("aria-pressed"),
    }));
    expect(state.dockDisplay, "pen dock hidden while whiteboard is open").toBe("none");
    expect(state.canvasDisplay, "pen canvas hidden while whiteboard is open").toBe("none");
    expect(state.textDisplay, "pen text host hidden while whiteboard is open").toBe("none");
    expect(state.wbDisplay).not.toBe("none");
    expect(state.penPressed, "pen disarmed when whiteboard opens").toBe("false");
    await expect(page.locator("#pen-dock")).toBeHidden();
    await expect(page.locator("#wb-panel")).toBeVisible();
    await page.click("#wb-close");
    await expect(page.locator("#wb-panel")).toBeHidden();
    await expect(page.locator("#pen-dock")).toBeHidden();
  } finally {
    await room.close();
  }
});

test("overflow menu has only the enabled Settings row and no dead shells", async ({ browser }) => {
  const room = await singleRoom(browser);
  const { page } = room;
  try {
    await page.click("#b-more");
    await expect(page.locator("#dlg-more")).toBeVisible();
    await expect(page.locator("#more-list .more-item")).toHaveCount(1);
    await expect(page.locator("#more-list .more-item:disabled")).toHaveCount(0);
    await expect(page.locator("#more-list .badge.notwired")).toHaveCount(0);
    await expect(page.locator("#more-list .more-item")).toBeEnabled();
    await page.click("#b-more-close");
  } finally {
    await room.close();
  }
});

test("VI drawer tabs read Thành viên / Chat on one line while #b-people keeps its label", async ({ browser }) => {
  const room = await singleRoom(browser);
  const { page } = room;
  try {
    // English first: "Participants" must fit its segment without ellipsis.
    await page.click("#b-people");
    await expect(page.locator("#panel-people")).toBeVisible();
    await expect(page.locator("#tab-people")).toHaveText("Participants");
    const english = await page.evaluate(() => {
      const el = document.getElementById("tab-people") as HTMLElement;
      return { scrollWidth: el.scrollWidth, clientWidth: el.clientWidth };
    });
    expect(english.scrollWidth, "English tab label is not truncated").toBeLessThanOrEqual(
      english.clientWidth + 1,
    );
    await page.click("#b-people");
    await expect(page.locator("#panel-people")).toBeHidden();

    await setLang(page, "vi");
    await page.click("#b-people");
    await expect(page.locator("#panel-people")).toBeVisible();
    await expect(page.locator("#tab-people")).toHaveText("Thành viên");
    await expect(page.locator("#tab-chat")).toHaveText("Chat");
    await expect(page.locator("#b-people")).toHaveAttribute("aria-label", "Người tham gia");
    const tabs = await page.evaluate(() => {
      return ["tab-people", "tab-chat"].map((id) => {
        const el = document.getElementById(id) as HTMLElement;
        const cs = getComputedStyle(el);
        const box = el.getBoundingClientRect();
        return {
          id,
          whiteSpace: cs.whiteSpace,
          overflow: cs.overflow,
          textOverflow: cs.textOverflow,
          height: box.height,
          scrollHeight: el.scrollHeight,
        };
      });
    });
    for (const tab of tabs) {
      expect(tab.whiteSpace, `${tab.id} nowrap`).toBe("nowrap");
      expect(tab.overflow, `${tab.id} clips overflow`).toBe("hidden");
      expect(tab.textOverflow, `${tab.id} ellipsis`).toBe("ellipsis");
      expect(tab.height, `${tab.id} one line tall`).toBeLessThanOrEqual(34);
      expect(tab.scrollHeight, `${tab.id} does not wrap`).toBeLessThanOrEqual(34);
    }
  } finally {
    await room.close();
  }
});

test("solo gallery tile keeps 16:9 and height <=640 at 1280x800", async ({ browser }) => {
  const room = await singleRoom(browser);
  const { page } = room;
  try {
    const tile = await page.evaluate(() => {
      const el = document.querySelector<HTMLElement>("#tiles[data-layout='gallery'] > .tile");
      if (!el) return null;
      const b = el.getBoundingClientRect();
      return { width: b.width, height: b.height, count: document.querySelectorAll("#tiles > .tile").length };
    });
    expect(tile, "solo tile present").not.toBeNull();
    if (!tile) throw new Error("solo tile missing");
    expect(tile.count).toBe(1);
    expect(tile.height, "tile height <= 640").toBeLessThanOrEqual(640.5);
    expect(tile.width / tile.height, "tile aspect ~16:9").toBeGreaterThan(1.72);
    expect(tile.width / tile.height, "tile aspect ~16:9").toBeLessThan(1.83);

    // With the empty-state prompt under the solo tile, the room must still fit
    // the 1280x800 viewport: no page scroll and the dock stays above the fold.
    const layout = await page.evaluate(() => {
      const dock = document.querySelector<HTMLElement>("#view-room > .controlbar-wrap");
      return {
        scrollHeight: document.documentElement.scrollHeight,
        dockBottom: dock ? dock.getBoundingClientRect().bottom : 9999,
      };
    });
    expect(layout.scrollHeight, "meeting page does not scroll at 1280x800").toBeLessThanOrEqual(800);
    expect(layout.dockBottom, "control dock bottom stays within the viewport").toBeLessThanOrEqual(800.5);
  } finally {
    await room.close();
  }
});

test("room header keeps the clock off the facts/capsule and the capsule on one line", async ({ browser }) => {
  const ctx = await browser.newContext({ viewport: { width: 1280, height: 800 }, locale: "en-US" });
  const page = await ctx.newPage();
  try {
    await h.signIn(page, h.accountId("s3hdr"));
    const longRoom = `hdr-${"a".repeat(48)}-${Date.now().toString(36)}`;
    await h.createRoom(page, "", longRoom);
    await expect(page.locator("#view-room")).toBeVisible();
    await expect(page.locator("#room-clock")).toBeVisible({ timeout: 10_000 });
    const overlap = (a: Box, b: Box): number =>
      Math.max(0, Math.min(a.x + a.width, b.x + b.width) - Math.max(a.x, b.x)) *
      Math.max(0, Math.min(a.y + a.height, b.y + b.height) - Math.max(a.y, b.y));

    // 1280x800: the centred clock and the left facts/capsule share no pixels.
    const wide = await page.evaluate(() => {
      const rect = (sel: string): Box | null => {
        const el = document.querySelector<HTMLElement>(sel);
        if (!el) return null;
        const r = el.getBoundingClientRect();
        return { x: r.x, y: r.y, width: r.width, height: r.height };
      };
      const code = document.querySelector<HTMLElement>("#room-id");
      return {
        clock: rect("#room-clock"),
        left: rect(".room-head-left"),
        copy: rect("#b-copy"),
        codeClipped: code ? code.scrollWidth > code.clientWidth : false,
      };
    });
    expect(wide.clock).not.toBeNull();
    expect(wide.left).not.toBeNull();
    expect(wide.copy).not.toBeNull();
    expect(overlap(wide.clock!, wide.left!), "clock/left facts overlap area === 0").toBe(0);
    expect(overlap(wide.clock!, wide.copy!), "clock/copy overlap area === 0").toBe(0);
    expect(wide.codeClipped, "a long room id ellipsises instead of running under the clock").toBe(true);

    // 320x700: the clock is hidden and the status capsule stays one line.
    await page.setViewportSize({ width: 320, height: 700 });
    await expect(page.locator("#room-clock")).toBeHidden();
    const narrow = await page.evaluate(() => {
      const meta = document.querySelector<HTMLElement>(".room-meta");
      const badge = document.querySelector<HTMLElement>("#conn");
      const copy = document.getElementById("b-copy")?.getBoundingClientRect();
      if (!meta || !badge || !copy) return null;
      const cs = getComputedStyle(meta);
      const mr = meta.getBoundingClientRect();
      const br = badge.getBoundingClientRect();
      return {
        whiteSpace: cs.whiteSpace,
        badgeHeight: br.height,
        metaRight: mr.right,
        copyLeft: copy.left,
      };
    });
    expect(narrow).not.toBeNull();
    expect(narrow!.whiteSpace).toBe("nowrap");
    expect(narrow!.badgeHeight, "status capsule text is one line tall").toBeLessThanOrEqual(20);
    expect(narrow!.metaRight, "capsule stays clear of the copy button").toBeLessThanOrEqual(narrow!.copyLeft);
  } finally {
    await ctx.close();
  }
});

test("active states use indigo, CTAs/off icons/lacquer follow the red policy in light and dark", async ({ browser }) => {
  const room = await singleRoom(browser);
  const { page } = room;
  try {
    await expect(page.locator("#b-breakout")).toBeVisible({ timeout: 30_000 });
    for (const theme of ["light", "dark"] as const) {
      await setTheme(page, theme);
      const active = theme === "light" ? "rgb(70, 85, 213)" : "rgb(99, 114, 241)";
      const activeInk = theme === "light" ? "rgb(255, 255, 255)" : "rgb(0, 0, 0)";
      const ctaBg = theme === "light" ? "rgb(208, 39, 55)" : "rgb(196, 23, 42)";
      const lacquerRed = theme === "light" ? "rgb(208, 39, 55)" : "rgb(242, 73, 91)";

      // Drawer active tab: indigo ink + underline, not red.
      await page.click("#b-people");
      await expect(page.locator("#panel-people")).toBeVisible();
      await expect(page.locator("#tab-people")).toHaveAttribute("aria-selected", "true");
      const tab = await page.evaluate(() => {
        const el = document.getElementById("tab-people") as HTMLElement;
        const cs = getComputedStyle(el);
        return { color: cs.color, shadow: cs.boxShadow, bg: cs.backgroundColor };
      });
      expect(tab.color, `${theme}: active tab ink`).toBe(active);
      expect(tab.shadow, `${theme}: active tab underline`).toContain(active);
      const tabContrast = await contrastOf(page, "#tab-people");
      expect(tabContrast.ratio, `${theme}: active tab AA`).toBeGreaterThanOrEqual(4.5);
      await page.click("#b-people"); // close drawer

      // Pen dock active tool/size/swatch.
      await page.click("#b-pen");
      await expect(page.locator("#pen-dock")).toBeVisible();
      const penState = await page.evaluate(() => {
        const tool = document.querySelector<HTMLElement>("#pen-dock .pd-btn[aria-pressed='true']");
        const swatch = document.querySelector<HTMLElement>("#pen-dock .pd-swatch[aria-pressed='true']");
        return {
          toolBg: tool ? getComputedStyle(tool).backgroundColor : "",
          toolColor: tool ? getComputedStyle(tool).color : "",
          swatchOutline: swatch ? getComputedStyle(swatch).outlineColor : "",
        };
      });
      expect(penState.toolBg, `${theme}: active pen tool`).toBe(active);
      expect(penState.toolColor, `${theme}: active pen ink`).toBe(activeInk);
      expect(penState.swatchOutline, `${theme}: active pen swatch ring`).toBe(active);
      const penContrast = await contrastOf(page, "#pen-dock .pd-btn[aria-pressed='true']");
      expect(penContrast.ratio, `${theme}: active pen tool AA`).toBeGreaterThanOrEqual(4.5);
      await page.click("#b-pen"); // disarm

      // Whiteboard active tool/width.
      await page.click("#b-whiteboard");
      await expect(page.locator("#wb-panel")).toBeVisible();
      const wbState = await page.evaluate(() => {
        const tool = document.querySelector<HTMLElement>(".wb-tool[aria-pressed='true']");
        const width = document.querySelector<HTMLElement>(".wb-width[aria-pressed='true']");
        return {
          toolBorder: tool ? getComputedStyle(tool).borderTopColor : "",
          toolShadow: tool ? getComputedStyle(tool).boxShadow : "",
          widthShadow: width ? getComputedStyle(width).boxShadow : "",
        };
      });
      expect(wbState.toolBorder, `${theme}: whiteboard active tool border`).toBe(active);
      expect(wbState.toolShadow, `${theme}: whiteboard active tool underline`).toContain(active);
      expect(wbState.widthShadow, `${theme}: whiteboard active width underline`).toContain(active);
      await page.click("#wb-close");

      // Quick-device popover switch (on = active indigo).
      await page.evaluate(() => (document.getElementById("b-mic-devices") as HTMLElement | null)?.click());
      await expect(page.locator("#p-quick")).toBeVisible();
      const switchBg = await page.evaluate(() => {
        const el = document.getElementById("p-quick-ns") as HTMLElement;
        el.classList.add("on");
        const bg = getComputedStyle(el).backgroundColor;
        el.classList.remove("on");
        return bg;
      });
      expect(switchBg, `${theme}: switch on is active indigo`).toBe(active);
      await page.keyboard.press("Escape");
      await expect(page.locator("#p-quick")).toBeHidden();

      // Primary CTA: contrast-safe red face.
      await page.click("#b-breakout");
      await expect(page.locator("#dlg-breakout")).toBeVisible();
      const cta = await page.locator("#b-breakout-open").evaluate((el) => {
        const cs = getComputedStyle(el);
        return { bg: cs.backgroundColor, color: cs.color };
      });
      expect(cta.bg, `${theme}: primary CTA red face`).toBe(ctaBg);
      expect(cta.color, `${theme}: primary CTA ink`).toBe("rgb(255, 255, 255)");
      const ctaContrast = await contrastOf(page, "#b-breakout-open");
      expect(ctaContrast.ratio, `${theme}: primary CTA AA`).toBeGreaterThanOrEqual(4.5);
      await page.click("#b-breakout-close");

      // Muted/off critical icon stays red-bright and dashed.
      const wasOff = await page.locator("#b-mic").evaluate((el) => el.classList.contains("off"));
      if (!wasOff) await page.click("#b-mic");
      await expect(page.locator("#b-mic")).toHaveClass(/off/);
      const off = await page.evaluate(() => {
        const mic = document.getElementById("b-mic") as HTMLElement;
        const pill = mic.closest(".split-ctl") as HTMLElement;
        return { color: getComputedStyle(mic).color, borderStyle: getComputedStyle(pill).borderTopStyle };
      });
      expect(off.color, `${theme}: muted mic icon red-bright`).toBe("rgb(255, 30, 45)");
      expect(off.borderStyle, `${theme}: muted pill dashed`).toBe("dashed");
      if (!wasOff) await page.click("#b-mic");

      // Leave stays lacquer glass (gradient), not flat.
      const leave = await page.locator("#b-leave").evaluate((el) => {
        const cs = getComputedStyle(el);
        return { bgImage: cs.backgroundImage, bgColor: cs.backgroundColor, color: cs.color };
      });
      expect(leave.bgImage, `${theme}: Leave keeps lacquer gradient`).toContain("linear-gradient");
      expect(leave.bgImage, `${theme}: Leave lacquer includes its red face`).toContain(lacquerRed);
      expect(leave.bgColor, `${theme}: Leave not flat`).toBe("rgba(0, 0, 0, 0)");
      expect(leave.color).toBe("rgb(255, 255, 255)");
    }
  } finally {
    await room.close();
  }
});

test("a stale display picker cannot overwrite a newer room's live share", async ({ browser }) => {
  const room = await singleRoom(browser);
  const { page } = room;
  type Picker = { resolve: (stream: MediaStream) => void; reject: (error: Error) => void };
  try {
    await page.evaluate(() => {
      const w = window as unknown as {
        __pickers: Picker[];
        __fetchLog: Array<{ url: string; method: string }>;
        __streamA: MediaStream;
        __streamB: MediaStream;
      };
      w.__pickers = [];
      w.__fetchLog = [];
      const originalFetch = window.fetch.bind(window);
      window.fetch = (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
        const url =
          typeof input === "string" ? input : input instanceof URL ? input.href : (input as Request).url;
        const method = (
          init?.method ??
          (typeof input === "object" && "method" in input ? (input as Request).method : "GET")
        ).toUpperCase();
        if (url.includes("/share") || url.includes("/offer")) w.__fetchLog.push({ url, method });
        return originalFetch(input, init);
      };
      navigator.mediaDevices.getDisplayMedia = () =>
        new Promise<MediaStream>((resolve, reject) => {
          w.__pickers.push({ resolve, reject });
        });
    });
    await page.click("#b-screen");
    await expect
      .poll(() => page.evaluate(() => (window as unknown as { __pickers: unknown[] }).__pickers.length))
      .toBe(1);
    await page.click("#b-leave");
    await expect(page.locator("#dlg-leave")).toBeVisible();
    await page.click("#b-leave-confirm");
    await expect(page.locator("#view-welcome")).toBeVisible();

    // Re-enter a fresh room while the first room's display picker is still open.
    const roomB = `s3stale-${Date.now().toString(36)}`;
    await h.createRoom(page, "", roomB);
    await expect(page.locator("#view-room")).toBeVisible();
    await page.click("#b-screen");
    await expect
      .poll(() => page.evaluate(() => (window as unknown as { __pickers: unknown[] }).__pickers.length))
      .toBe(2);

    // The new room's picker resolves first: its share must go live and stay live.
    await page.evaluate(() => {
      const w = window as unknown as { __pickers: Picker[]; __streamB: MediaStream };
      const canvas = document.createElement("canvas");
      canvas.width = 160;
      canvas.height = 90;
      canvas.getContext("2d")?.fillRect(0, 0, 160, 90);
      const stream = canvas.captureStream(5);
      w.__streamB = stream;
      w.__pickers[1]!.resolve(stream);
    });
    await expect.poll(() => page.evaluate(() => window.__or.share().sharing)).toBe(true);
    await expect(page.locator("#tile-local-screen")).toHaveCount(1);
    await expect
      .poll(() => page.evaluate(() => window.__or.screenTier()?.running ?? false))
      .toBe(true);

    // Now the old room's stale picker resolves. It must stop its own capture,
    // never touch the new room's slot/publisher/share, and issue no claim/offer.
    const mark = await page.evaluate(() => (window as unknown as { __fetchLog: unknown[] }).__fetchLog.length);
    await page.evaluate(() => {
      const w = window as unknown as { __pickers: Picker[]; __streamA: MediaStream };
      const canvas = document.createElement("canvas");
      canvas.width = 64;
      canvas.height = 36;
      canvas.getContext("2d")?.fillRect(0, 0, 64, 36);
      const stream = canvas.captureStream(5);
      w.__streamA = stream;
      w.__pickers[0]!.resolve(stream);
    });
    await expect
      .poll(() =>
        page.evaluate(() =>
          (window as unknown as { __streamA: MediaStream }).__streamA
            .getTracks()
            .every((track) => track.readyState === "ended"),
        ),
      )
      .toBe(true);
    await page.waitForTimeout(500);
    const after = await page.evaluate((from) => {
      const w = window as unknown as {
        __streamB: MediaStream;
        __fetchLog: Array<{ url: string; method: string }>;
      };
      return {
        newRequests: w.__fetchLog.slice(from),
        streamBLive: w.__streamB.getTracks().every((track) => track.readyState === "live"),
        sharing: window.__or.share().sharing,
        tiles: document.querySelectorAll("#tile-local-screen").length,
        tierRunning: window.__or.screenTier()?.running ?? false,
        errorHidden: (document.getElementById("room-error") as HTMLElement).hidden,
        bannerHidden: (document.getElementById("room-banner") as HTMLElement).hidden,
      };
    }, mark);
    expect(after.newRequests, "a stale picker issues no share/offer request").toEqual([]);
    expect(after.streamBLive, "the new room's live capture stays live").toBe(true);
    expect(after.sharing, "the new room's share stays live").toBe(true);
    expect(after.tiles, "the new room's local screen tile stays mounted").toBe(1);
    expect(after.tierRunning, "the new room's screen tier poll stays armed").toBe(true);
    expect(after.errorHidden, "the stale picker raises no room error").toBe(true);
    expect(after.bannerHidden, "the stale picker raises no banner").toBe(true);
  } finally {
    await room.close();
  }
});

test("a display picker rejected after leaving records no stale capture error", async ({ browser }) => {
  const room = await singleRoom(browser);
  const { page } = room;
  try {
    await page.evaluate(() => {
      navigator.mediaDevices.getDisplayMedia = () =>
        new Promise<MediaStream>((_resolve, reject) => {
          Object.assign(window, { __rejectStalePicker: reject });
        });
    });
    await page.click("#b-screen");
    await page.waitForFunction(() => typeof (window as unknown as { __rejectStalePicker?: unknown }).__rejectStalePicker === "function");
    await page.click("#b-leave");
    await expect(page.locator("#dlg-leave")).toBeVisible();
    await page.click("#b-leave-confirm");
    await expect(page.locator("#view-welcome")).toBeVisible();
    await page.evaluate(() => {
      (window as unknown as { __rejectStalePicker: (e: Error) => void }).__rejectStalePicker(
        new DOMException("cancelled", "NotAllowedError"),
      );
    });
    await expect.poll(() => page.evaluate(() => window.__or.capture().error)).toBeNull();
    expect(
      await page.evaluate(() => (document.getElementById("room-error") as HTMLElement).hidden),
      "stale picker rejection leaves the error toast hidden",
    ).toBe(true);
  } finally {
    await room.close();
  }
});

test("fullscreen: zoom preserved, pen works in fullscreen, HUD and ann-bar fade and wake", async ({ browser }) => {
  const ctxA = await browser.newContext({ viewport: { width: 1280, height: 800 }, locale: "en-US" });
  const ctxB = await browser.newContext({ viewport: { width: 1280, height: 800 }, locale: "en-US" });
  const alice = await ctxA.newPage();
  const bob = await ctxB.newPage();
  try {
    await h.installFakeDisplay(alice);
    await h.installFakeDisplay(bob);
    const aliceName = h.accountId("s3fsa");
    const bobName = h.accountId("s3fsb");
    await h.signIn(alice, aliceName);
    const room = await h.createRoom(alice);
    await h.signIn(bob, bobName);
    await h.joinRoom(bob, room);
    const aliceId = await h.pidOf(alice, aliceName);

    await alice.click("#b-screen");
    await h.poll(() => h.shareState(bob), (state) => state.presenterId === aliceId, 20_000, "viewer sees presenter");
    await expect(bob.locator(".ann-bar")).toBeVisible({ timeout: 40_000 });

    // Set 1:1 before entering fullscreen (the HUD button exists in the DOM).
    await bob.evaluate(() => (document.getElementById("b-fs-native") as HTMLButtonElement).click());
    await expect(bob.locator("#tiles > .tile.screen")).toHaveClass(/native/);
    await expect(bob.locator("#b-fit")).toHaveAttribute("aria-pressed", "false");

    await bob.click("#b-fullscreen");
    await expect
      .poll(() => bob.evaluate(() => document.fullscreenElement?.id ?? null), { timeout: 10_000 })
      .toBe("tiles");
    // Zoom choice survives entering fullscreen.
    await expect(bob.locator("#tiles > .tile.screen")).toHaveClass(/native/);
    await expect(bob.locator("#b-fs-native")).toHaveAttribute("aria-pressed", "true");
    await expect(bob.locator("#b-fs-fit")).toHaveAttribute("aria-pressed", "false");

    // Pen works inside fullscreen without exiting it.
    await bob.click("#b-fs-pen");
    await expect(bob.locator("#b-fs-pen")).toHaveAttribute("aria-pressed", "true");
    await expect(bob.locator("#pen-canvas")).toHaveClass(/armed/);
    expect(await bob.evaluate(() => document.fullscreenElement?.id ?? null)).toBe("tiles");
    expect(
      await bob.evaluate(() => {
        const tiles = document.getElementById("tiles");
        const pen = document.getElementById("pen-canvas");
        return !!tiles && !!pen && tiles.contains(pen);
      }),
      "pen canvas mounted inside fullscreen #tiles",
    ).toBe(true);
    const canvasBox = await bob.locator("#pen-canvas").boundingBox();
    expect(canvasBox).not.toBeNull();
    if (!canvasBox) throw new Error("pen canvas box missing");
    expect(canvasBox.width, "pen canvas covers viewport width").toBeGreaterThanOrEqual(1270);
    expect(canvasBox.height, "pen canvas covers viewport height").toBeGreaterThanOrEqual(790);

    // Let the fullscreen layout / annotation picture rect settle before
    // mapping the ink stroke (native 1:1 letterbox rejects outside points).
    await bob.evaluate(
      () => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))),
    );
    const pic = await bob.evaluate(() => window.__or.ann.canvasRect());
    const p0 =
      pic && pic.w > 0 && pic.h > 0
        ? { x: pic.x + pic.w * 0.45, y: pic.y + pic.h * 0.45 }
        : { x: 640, y: 400 };
    const p1 = { x: p0.x + 90, y: p0.y + 35 };
    await bob.mouse.move(p0.x, p0.y);
    await bob.mouse.down();
    await bob.mouse.move(p1.x, p1.y, { steps: 10 });
    await bob.mouse.up();
    const ink = await bob.evaluate(() => {
      const canvas = document.getElementById("pen-canvas") as HTMLCanvasElement | null;
      if (!canvas || !canvas.width || !canvas.height) return 0;
      const ctx = canvas.getContext("2d");
      if (!ctx) return 0;
      const data = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
      let sum = 0;
      for (let i = 3; i < data.length; i += 4) sum += data[i] ?? 0;
      return sum;
    });
    expect(ink, "pen stroke draws in fullscreen").toBeGreaterThan(0);

    // Idle > 2.5s: the HUD, annotation bar, pen palette, ink input and tile
    // name plate all fade to opacity 0 and stop taking pointer input.
    const opacityOf = (): Promise<{
      hud: string;
      bar: string;
      pen: string;
      name: string;
      canvasEvents: string;
    }> =>
      bob.evaluate(() => {
        const hud = document.querySelector<HTMLElement>(".fs-hud");
        const bar = document.querySelector<HTMLElement>(".ann-bar");
        const dock = document.getElementById("pen-dock");
        const name = document.querySelector<HTMLElement>("#tiles > .tile.screen .tile-name");
        const canvas = document.getElementById("pen-canvas");
        return {
          hud: hud ? getComputedStyle(hud).opacity : "missing",
          bar: bar ? getComputedStyle(bar).opacity : "missing",
          pen: dock ? getComputedStyle(dock).opacity : "missing",
          name: name ? getComputedStyle(name).opacity : "missing",
          canvasEvents: canvas ? getComputedStyle(canvas).pointerEvents : "missing",
        };
      });
    const awake = { hud: "1", bar: "1", pen: "1", name: "1", canvasEvents: "auto" };
    const asleep = { hud: "0", bar: "0", pen: "0", name: "0", canvasEvents: "none" };
    await expect.poll(() => opacityOf(), { timeout: 7_000, intervals: [100, 150, 200] }).toEqual(asleep);

    // Hovering the annotation bar holds the HUD awake beyond the idle window.
    const barBox = await bob.locator(".ann-bar").boundingBox();
    expect(barBox).not.toBeNull();
    if (!barBox) throw new Error("ann-bar box missing");
    await bob.mouse.move(barBox.x + barBox.width / 2, barBox.y + barBox.height / 2);
    await expect.poll(() => opacityOf(), { timeout: 2_000, intervals: [50] }).toEqual(awake);
    // A second move lands on the now-hit-testable bar, firing pointerenter.
    await bob.mouse.move(barBox.x + barBox.width / 2 + 1, barBox.y + barBox.height / 2 + 1);
    await bob.waitForTimeout(2_800);
    expect(await opacityOf(), "bar hover holds HUD awake").toEqual(awake);

    // Clicking the bar (its visible grip in the view-only state) keeps the
    // hover-hold: pointerup alone must not start the idle countdown while the
    // pointer still rests on the bar.
    await bob.click(".ann-bar .ann-drag");
    await bob.waitForTimeout(2_800);
    expect(await opacityOf(), "clicking the bar while hovering keeps HUD awake").toEqual(awake);

    // Leaving the bar restarts the idle timer and fades everything again.
    await bob.mouse.move(640, 300);
    await expect.poll(() => opacityOf(), { timeout: 7_000, intervals: [100, 150, 200] }).toEqual(asleep);

    // Pointer movement wakes both within 300ms (opacity back to 1).
    await bob.mouse.move(620, 320);
    const wakeMs = await bob.evaluate(
      () =>
        new Promise<number>((resolve) => {
          const start = performance.now();
          const tick = (): void => {
            const hud = document.querySelector<HTMLElement>(".fs-hud");
            const bar = document.querySelector<HTMLElement>(".ann-bar");
            const ho = hud ? Number.parseFloat(getComputedStyle(hud).opacity) : 0;
            const bo = bar ? Number.parseFloat(getComputedStyle(bar).opacity) : 0;
            if (ho >= 0.99 && bo >= 0.99) {
              resolve(performance.now() - start);
              return;
            }
            if (performance.now() - start > 2000) {
              resolve(9999);
              return;
            }
            requestAnimationFrame(tick);
          };
          requestAnimationFrame(tick);
        }),
    );
    expect(wakeMs, "HUD and ann-bar wake within 300ms of pointer move").toBeLessThanOrEqual(300);

    // Hiding the bar while the pointer actually rests on it removes the hovered
    // node without a pointerleave: the stale hold must be dropped so the HUD
    // still idles (and wakes on the next pointer move), never sticks awake.
    const hiddenBar = await bob.locator(".ann-bar").boundingBox();
    expect(hiddenBar).not.toBeNull();
    if (!hiddenBar) throw new Error("hover ann-bar box missing");
    await bob.mouse.move(hiddenBar.x + hiddenBar.width / 2, hiddenBar.y + hiddenBar.height / 2);
    await expect.poll(() => opacityOf(), { timeout: 2_000, intervals: [50] }).toEqual(awake);
    await bob.evaluate(() => {
      const bar = document.querySelector<HTMLElement>(".ann-bar");
      if (!bar) throw new Error("ann-bar missing");
      bar.hidden = true;
      // Poke the HUD without moving the pointer: it can only notice the hidden
      // bar by dropping the stale hover hold and arming the idle timer.
      document.dispatchEvent(new MouseEvent("mousemove", { bubbles: true }));
    });
    await expect
      .poll(() => opacityOf(), { timeout: 7_000, intervals: [100, 150, 200] })
      .toEqual(asleep);
    await bob.mouse.move(620, 320);
    await expect.poll(() => opacityOf(), { timeout: 2_000, intervals: [50] }).toEqual(awake);

    // Leaving fullscreen keeps 1:1 and returns the pen layer to the Stage.
    await bob.click("#b-fs-exit");
    await expect.poll(() => bob.evaluate(() => document.fullscreenElement === null), { timeout: 10_000 }).toBe(true);
    await expect(bob.locator("#tiles > .tile.screen")).toHaveClass(/native/);
    await expect(bob.locator("#b-fs-native")).toHaveAttribute("aria-pressed", "true");
    await expect(bob.locator("#b-fit")).toHaveAttribute("aria-pressed", "false");
    expect(
      await bob.evaluate(() => {
        const stage = document.querySelector(".stage");
        const pen = document.getElementById("pen-canvas");
        return !!stage && !!pen && stage.contains(pen);
      }),
      "pen canvas restored to Stage after fullscreen",
    ).toBe(true);
  } finally {
    await ctxA.close();
    await ctxB.close();
  }
});
