// Sprint 2 regression suite (Web-only, default Playwright config).
//
// Covers the contrast fixes (room code and empty-state ink in both themes),
// the compact single-row annotation bar's geometry and hit-testing over an
// armed pen, presenter bar hiding, fullscreen persistence, leave/rejoin 401
// hygiene, guest/breakout 403 hygiene, and WOFF2/Vietnamese font delivery.

import { test, expect, type Browser, type BrowserContext, type Page } from "@playwright/test";
import * as h from "./helpers";

test.use({ locale: "en-US" });

const VIEWPORT = { width: 1280, height: 800 } as const;

async function newContext(
  browser: Browser,
  viewport: { width: number; height: number } = { width: VIEWPORT.width, height: VIEWPORT.height },
): Promise<BrowserContext> {
  return browser.newContext({ viewport, locale: "en-US" });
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

/** WCAG contrast of `selector`'s ink against its effective opaque background. */
async function contrastOf(
  page: Page,
  selector: string,
): Promise<{ selector: string; color: string; bg: string; ratio: number } | null> {
  return page.evaluate((sel) => {
    type RGBA = { r: number; g: number; b: number; a: number };
    const parse = (css: string): RGBA => {
      const rgba = css.match(/rgba?\(([^)]+)\)/i);
      if (rgba) {
        const parts = (rgba[1] ?? "")
          .split(/[,\s/]+/)
          .filter(Boolean)
          .map((part) => Number.parseFloat(part));
        return { r: parts[0] ?? 0, g: parts[1] ?? 0, b: parts[2] ?? 0, a: parts[3] ?? 1 };
      }
      const srgb = css.match(/color\(srgb\s+([\d.]+)\s+([\d.]+)\s+([\d.]+)(?:\s*\/\s*([\d.]+))?\)/i);
      if (srgb) {
        return {
          r: Number(srgb[1]) * 255,
          g: Number(srgb[2]) * 255,
          b: Number(srgb[3]) * 255,
          a: srgb[4] === undefined ? 1 : Number(srgb[4]),
        };
      }
      throw new Error(`unparsed color: ${css}`);
    };
    const over = (top: RGBA, bottom: RGBA): RGBA => {
      const a = top.a + bottom.a * (1 - top.a);
      if (a === 0) return { r: 0, g: 0, b: 0, a: 0 };
      return {
        r: (top.r * top.a + bottom.r * bottom.a * (1 - top.a)) / a,
        g: (top.g * top.a + bottom.g * bottom.a * (1 - top.a)) / a,
        b: (top.b * top.a + bottom.b * bottom.a * (1 - top.a)) / a,
        a,
      };
    };
    const effectiveBackground = (el: Element): RGBA => {
      const layers: RGBA[] = [];
      for (let node: Element | null = el; node; node = node.parentElement) {
        const bg = parse(getComputedStyle(node).backgroundColor);
        if (bg.a > 0) {
          layers.push(bg);
          if (bg.a >= 0.999) break;
        }
      }
      let result: RGBA = { r: 255, g: 255, b: 255, a: 1 };
      for (let i = layers.length - 1; i >= 0; i -= 1) result = over(layers[i]!, result);
      return result;
    };
    const luminance = (c: RGBA): number => {
      const linear = (v: number): number => {
        const s = v / 255;
        return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
      };
      return 0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b);
    };
    const el = document.querySelector(sel);
    if (!el) return null;
    const color = getComputedStyle(el).color;
    const fg = over(parse(color), effectiveBackground(el));
    const bg = effectiveBackground(el);
    const l1 = luminance(fg);
    const l2 = luminance(bg);
    const hi = Math.max(l1, l2);
    const lo = Math.min(l1, l2);
    return {
      selector: sel,
      color,
      bg: `rgb(${bg.r}, ${bg.g}, ${bg.b})`,
      ratio: (hi + 0.05) / (lo + 0.05),
    };
  }, selector);
}

async function measureAnnBar(page: Page): Promise<{
  width: number;
  height: number;
  toolCount: number;
  swatchCount: number;
  controlCount: number;
  toolTopSpread: number;
  controlCenterSpread: number;
  missingLabels: string[];
}> {
  return page.evaluate(() => {
    const bar = document.querySelector<HTMLElement>(".ann-bar");
    if (!bar) throw new Error("ann-bar missing");
    const r = bar.getBoundingClientRect();
    const tools = [...bar.querySelectorAll<HTMLElement>("[data-wb-tool], [data-wb-width], [data-ann-action]")];
    const swatches = [...bar.querySelectorAll<HTMLElement>("[data-wb-color]")];
    const buttons = [...bar.querySelectorAll<HTMLElement>("button:not([hidden])")].filter(
      (el) => getComputedStyle(el).display !== "none",
    );
    const topValues = tools.map((el) => el.getBoundingClientRect().top);
    const centerValues = buttons.map((el) => {
      const box = el.getBoundingClientRect();
      return box.top + box.height / 2;
    });
    const labels = [...bar.querySelectorAll<HTMLElement>("button, .ann-drag")]
      .filter((el) => !el.hidden && getComputedStyle(el).display !== "none")
      .map((el) => ({ cls: el.className, label: (el.getAttribute("aria-label") ?? "").trim() }));
    return {
      width: r.width,
      height: r.height,
      toolCount: tools.length,
      swatchCount: swatches.length,
      controlCount: buttons.length,
      toolTopSpread: topValues.length ? Math.max(...topValues) - Math.min(...topValues) : 999,
      controlCenterSpread: centerValues.length ? Math.max(...centerValues) - Math.min(...centerValues) : 999,
      missingLabels: labels.filter((item) => !item.label).map((item) => item.cls),
    };
  });
}

async function penAlphaSum(page: Page): Promise<number> {
  return page.evaluate(() => {
    const canvas = document.getElementById("pen-canvas") as HTMLCanvasElement | null;
    if (!canvas || !canvas.width || !canvas.height) return 0;
    const ctx = canvas.getContext("2d");
    if (!ctx) throw new Error("pen canvas context missing");
    const data = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
    let sum = 0;
    for (let i = 3; i < data.length; i += 4) sum += data[i] ?? 0;
    return sum;
  });
}

test("room code and empty-state ink clear WCAG AA in light and dark", async ({ browser }) => {
  const ctx = await newContext(browser);
  const page = await ctx.newPage();
  try {
    await h.signIn(page, h.accountId("s2contrast"));
    await h.createRoom(page);
    await expect(page.locator("#view-room")).toBeVisible();
    await expect(page.locator(".stage-empty")).toBeVisible({ timeout: 20_000 });
    await expect(page.locator(".room-header .room-code")).toBeVisible();

    for (const theme of ["light", "dark"] as const) {
      await setTheme(page, theme);
      for (const selector of [
        ".room-header .room-code",
        ".stage-empty",
        ".stage-empty strong",
        ".stage-empty .muted",
      ]) {
        const result = await contrastOf(page, selector);
        expect(result, `${theme}: ${selector} exists`).not.toBeNull();
        expect(
          result!.ratio,
          `${theme}: ${selector} contrast (${result!.color} on ${result!.bg})`,
        ).toBeGreaterThanOrEqual(4.5);
      }
    }
  } finally {
    await ctx.close();
  }
});

test("web loads WOFF2 subsets and renders Vietnamese labels with Inter", async ({ browser }) => {
  const ctx = await newContext(browser);
  const page = await ctx.newPage();
  const woff2: string[] = [];
  const ttf: string[] = [];
  page.on("request", (request) => {
    const url = request.url();
    if (/\/fonts\/[^/]+\.woff2(?:\?|$)/.test(url)) woff2.push(url);
    if (/\/fonts\/[^/]+\.ttf(?:\?|$)/.test(url)) ttf.push(url);
  });
  try {
    await h.signIn(page, h.accountId("s2fonts"));
    await page.evaluate(async () => {
      await document.fonts.ready;
    });
    await setLang(page, "vi");
    await expect(page.locator("#welcome-title")).toContainText("Tạo hoặc tham gia cuộc họp");
    await expect(page.locator("#b-create")).toBeVisible();
    const fontState = await page.evaluate(async () => {
      const sample = "Người tham gia Trò chuyện Chia sẻ màn hình Đang kết nối Tắt tiếng";
      const glyphChars = ["ệ", "ư", "ơ", "đ", "ắ", "ộ", "ữ", "ẫ"];
      const loaded = await document.fonts.load("600 14px Inter", sample);
      await document.fonts.load("600 64px Inter", glyphChars.join(""));
      await document.fonts.ready;

      // Canvas probe: a missing glyph in Inter falls back to the same system
      // font as a deliberately nonexistent family, producing identical pixels.
      // Distinct bitmaps prove each Vietnamese precomposed glyph came from Inter.
      const canvas = document.createElement("canvas");
      canvas.width = 96;
      canvas.height = 96;
      const ctx = canvas.getContext("2d", { willReadFrequently: true });
      if (!ctx) throw new Error("2d canvas unavailable");
      const drawGlyph = (font: string, ch: string): Uint8ClampedArray => {
        ctx.clearRect(0, 0, canvas.width, canvas.height);
        ctx.fillStyle = "#000000";
        ctx.textAlign = "left";
        ctx.textBaseline = "alphabetic";
        ctx.font = font;
        ctx.fillText(ch, 12, 72);
        return ctx.getImageData(0, 0, canvas.width, canvas.height).data;
      };
      const glyphs = glyphChars.map((ch) => {
        const inter = drawGlyph("600 64px Inter", ch);
        const fallback = drawGlyph('600 64px "__OpenRoomNoSuchFont__"', ch);
        let differentPixels = 0;
        let interInk = 0;
        let fallbackInk = 0;
        for (let i = 0; i < inter.length; i += 4) {
          const a0 = inter[i] ?? 0;
          const a1 = inter[i + 1] ?? 0;
          const a2 = inter[i + 2] ?? 0;
          const a3 = inter[i + 3] ?? 0;
          const b0 = fallback[i] ?? 0;
          const b1 = fallback[i + 1] ?? 0;
          const b2 = fallback[i + 2] ?? 0;
          const b3 = fallback[i + 3] ?? 0;
          if (a3 > 0) interInk += 1;
          if (b3 > 0) fallbackInk += 1;
          if (a0 !== b0 || a1 !== b1 || a2 !== b2 || a3 !== b3) differentPixels += 1;
        }
        return { char: ch, differentPixels, interInk, fallbackInk };
      });

      return {
        check: document.fonts.check("600 14px Inter", sample),
        loadedCount: loaded.length,
        faces: [...document.fonts]
          .filter((face) => face.family.replace(/["']/g, "").toLowerCase() === "inter")
          .map((face) => ({ weight: face.weight, status: face.status })),
        glyphs,
      };
    });
    expect(fontState.check, "document.fonts.check sees Inter 600").toBe(true);
    expect(fontState.loadedCount, "document.fonts.load found an Inter 600 face").toBeGreaterThan(0);
    expect(
      fontState.faces.some((face) => face.status === "loaded"),
      `Inter faces loaded: ${JSON.stringify(fontState.faces)}`,
    ).toBe(true);
    expect(fontState.glyphs, "Vietnamese glyph probes").toHaveLength(8);
    for (const glyph of fontState.glyphs) {
      expect(glyph.interInk, `${glyph.char}: Inter drew ink`).toBeGreaterThan(0);
      expect(glyph.fallbackInk, `${glyph.char}: fallback drew ink`).toBeGreaterThan(0);
      expect(
        glyph.differentPixels,
        `${glyph.char}: Inter bitmap differs from system fallback`,
      ).toBeGreaterThan(0);
    }

    await h.createRoom(page);
    await expect(page.locator("#room-id")).toBeVisible();
    await expect(page.locator("#b-people")).toHaveAttribute("aria-label", "Người tham gia");
    await expect(page.locator("#b-people")).toBeVisible();
    await expect(page.locator("#b-screen")).toHaveAttribute("aria-label", "Chia sẻ màn hình");

    expect(ttf, `no TTF requests, got: ${ttf.join(", ")}`).toEqual([]);
    expect(woff2.length, "at least one WOFF2 request").toBeGreaterThan(0);
  } finally {
    await ctx.close();
  }
});

test("leave then rejoin the same room with its passcode produces no 401 loop", async ({ browser }) => {
  const ctx = await newContext(browser);
  const page = await ctx.newPage();
  const unauthorized: string[] = [];
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on("response", (response) => {
    if (response.status() === 401) {
      unauthorized.push(`${response.status()} ${response.request().method()} ${response.url()}`);
    }
  });
  page.on("console", (message) => {
    if (message.type() !== "error") return;
    const text = message.text();
    if (/401|websocket/i.test(text)) consoleErrors.push(text);
  });
  page.on("pageerror", (error) => pageErrors.push(error.message));
  try {
    const name = h.accountId("s2rejoin");
    const passcode = "sprint2pass";
    await h.signIn(page, name);
    const room = await h.createRoom(page, passcode);
    await expect(page.locator("#view-room")).toBeVisible();

    await page.click("#b-leave");
    await expect(page.locator("#dlg-leave")).toBeVisible();
    await page.click("#b-leave-confirm");
    await expect(page.locator("#view-welcome")).toBeVisible();

    await page.fill("#f-name", name);
    await page.fill("#f-room", room);
    await page.fill("#f-join-passcode", passcode);
    await page.click("#join-form button");
    await expect(page.locator("#view-prejoin")).toBeVisible();
    await expect(page.locator("#b-join-now")).toBeEnabled({ timeout: 20_000 });
    await page.click("#b-join-now");
    await expect(page.locator("#view-room")).toBeVisible();

    await h.poll(
      () => h.roster(page),
      (list) => list.some((person) => person.name === name),
      20_000,
      "rejoin: roster contains self",
    );
    await page.click("#b-chat");
    await expect(page.locator("#panel-chat-body")).toBeVisible();
    await expect(page.locator("#chat-input")).toBeVisible();
    await page.waitForTimeout(300);

    expect(unauthorized, "401 responses during leave/rejoin").toEqual([]);
    expect(consoleErrors, "console errors mentioning 401/WebSocket").toEqual([]);
    expect(pageErrors, "uncaught page errors").toEqual([]);
  } finally {
    await ctx.close();
  }
});

test("guest breakout flow emits no 403 responses or uncaught 403 console errors", async ({ browser }) => {
  const hostCtx = await newContext(browser);
  const guestCtx = await newContext(browser);
  await hostCtx.grantPermissions(["camera", "microphone"]);
  await guestCtx.grantPermissions(["camera", "microphone"]);
  const host = await hostCtx.newPage();
  const guest = await guestCtx.newPage();
  const forbidden: string[] = [];
  const pageErrors: string[] = [];
  const console403: string[] = [];
  const breakoutRequests = { host: [] as string[], guest: [] as string[] };
  const watch = (label: string, page: Page, sink: string[]): void => {
    page.on("request", (request) => {
      let path = "";
      try {
        path = new URL(request.url()).pathname;
      } catch {
        return;
      }
      if (/^\/api\/rooms\/[^/]+\/breakout\/?$/.test(path)) {
        sink.push(`${request.method()} ${path}`);
      }
    });
    page.on("response", (response) => {
      if (response.status() === 403) {
        forbidden.push(`${label}: ${response.status()} ${response.request().method()} ${response.url()}`);
      }
    });
    page.on("pageerror", (error) => pageErrors.push(`${label}: ${error.message}`));
    page.on("console", (message) => {
      if (message.type() === "error" && /403/.test(message.text())) {
        console403.push(`${label}: ${message.text()}`);
      }
    });
  };
  watch("host", host, breakoutRequests.host);
  watch("guest", guest, breakoutRequests.guest);
  try {
    const hostName = h.accountId("s2host");
    const guestName = h.accountId("s2guest");
    await h.signIn(host, hostName);
    const room = await h.createRoom(host);
    const breakoutPath = `/api/rooms/${encodeURIComponent(room)}/breakout`;
    const exactBreakout = (entry: string): boolean => {
      const path = entry.slice(entry.indexOf(" ") + 1);
      return path === breakoutPath || path === `${breakoutPath}/`;
    };
    await h.signIn(guest, guestName);
    await h.joinRoom(guest, room);
    await h.pidOf(host, guestName);
    // The flow under test starts from a settled meeting: wait until the
    // guest's publish channels are open, so an in-flight first media offer to
    // the parent room is not racing the host's breakout open.
    await h.poll(
      () => guest.evaluate(() => window.__or.channels().pub.map((c) => c.readyState)),
      (states) => states.length > 0 && states.every((s) => s === "open"),
      25_000,
      "guest publisher channels open before breakout",
    );

    await host.click("#b-breakout");
    await expect(host.locator("#dlg-breakout")).toBeVisible();
    await expect(host.locator("#breakout-setup")).toBeVisible();
    await host.fill("#b-room-count", "2");
    await host.dispatchEvent("#b-room-count", "change");
    await host.selectOption("#b-mode", "manual");
    await expect(host.locator("#b-assignments")).toBeVisible();
    const assignment = host.locator(
      `#b-assignments .breakout-assign-row[data-name="${guestName}"] select`,
    );
    await expect(assignment).toHaveCount(1);
    await assignment.selectOption("1");
    await host.click("#b-breakout-open");

    await h.poll(
      () => h.breakoutState(guest),
      (state) => state.roomIndex === 1 && !state.transitioning,
      45_000,
      "guest seated in breakout room 1",
    );
    const hostState = await h.breakoutState(host);
    expect(hostState.active, "host sees the breakout session active").toBe(true);
    expect(hostState.rooms.length, "two breakout rooms exist").toBe(2);
    await guest.waitForTimeout(500);

    const guestBreakout = breakoutRequests.guest.filter(exactBreakout);
    const hostBreakout = breakoutRequests.host.filter(exactBreakout);
    expect(guestBreakout, "guest made zero REST requests to /breakout").toEqual([]);
    expect(hostBreakout.length, "host bootstrap GET /breakout still runs").toBeGreaterThanOrEqual(1);

    expect(forbidden, "HTTP 403 responses on either page").toEqual([]);
    expect(console403, "console errors mentioning 403").toEqual([]);
    expect(pageErrors, "uncaught page errors on either page").toEqual([]);
  } finally {
    await hostCtx.close();
    await guestCtx.close();
  }
});

test.describe.serial("compact annotation bar and fullscreen", () => {
  let pair: h.Pair;

  test.beforeAll(async ({ browser }) => {
    const ctxA = await newContext(browser);
    const ctxB = await newContext(browser);
    const alice = await ctxA.newPage();
    const bob = await ctxB.newPage();
    await h.installFakeDisplay(alice);
    await h.installFakeDisplay(bob);
    const aliceName = h.accountId("s2sa");
    const bobName = h.accountId("s2sb");
    await h.signIn(alice, aliceName);
    const room = await h.createRoom(alice);
    await h.signIn(bob, bobName);
    await h.joinRoom(bob, room);
    pair = {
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
  });

  test.afterAll(async () => {
    if (pair) await pair.close();
  });

  test("presenter hides the whole annotation bar while the viewer sees the view-only pill", async () => {
    const { alice, bob, aliceId } = pair;
    await alice.click("#b-screen");
    await expect(alice.locator("#b-screen")).toHaveAttribute("aria-pressed", "true");
    await expect(alice.locator("#tiles")).toHaveAttribute("data-layout", "stage");
    await h.poll(() => h.shareState(bob), (state) => state.presenterId === aliceId, 20_000, "viewer sees presenter");
    await expect(bob.locator(".ann-bar")).toBeVisible({ timeout: 40_000 });
    await expect(bob.locator(".ann-viewonly")).toBeVisible();
    await expect(bob.locator(".ann-viewer")).toBeHidden();

    await expect
      .poll(
        () =>
          alice.evaluate(() => {
            const bar = document.querySelector<HTMLElement>(".ann-bar");
            return bar ? bar.hidden : false;
          }),
        { timeout: 20_000 },
      )
      .toBe(true);
    await expect(alice.locator(".ann-presenter")).toHaveCount(0);
    const presenter = await alice.evaluate(() => {
      const bars = [...document.querySelectorAll<HTMLElement>(".ann-bar")];
      return bars.map((bar) => {
        const box = bar.getBoundingClientRect();
        return {
          hidden: bar.hidden,
          display: getComputedStyle(bar).display,
          width: box.width,
          height: box.height,
        };
      });
    });
    expect(presenter.length, "one bar node stays mounted, hidden").toBe(1);
    for (const bar of presenter) {
      expect(bar.hidden, "presenter bar hidden attribute").toBe(true);
      expect(bar.display, "presenter bar display none").toBe("none");
      expect(bar.width * bar.height, "presenter bar has no painted box").toBe(0);
    }
  });

  test("viewer bar stays one compact row in EN, VI and with the 344px people drawer", async () => {
    const { alice, bob } = pair;
    await alice.evaluate(() => window.__or.ann.setAllow(true));
    await h.poll(() => h.annState(bob), (state) => state.allow, 20_000, "viewer allow draw");
    await expect(bob.locator(".ann-viewer")).toBeVisible();
    await expect(bob.locator(".ann-viewonly")).toBeHidden();

    const checkBar = async (label: string): Promise<void> => {
      const metrics = await measureAnnBar(bob);
      expect(metrics.width, `${label}: width`).toBeLessThanOrEqual(580);
      expect(metrics.height, `${label}: height`).toBeLessThanOrEqual(44);
      expect(metrics.toolCount, `${label}: 7 tools + 3 widths + 3 actions`).toBe(13);
      expect(metrics.swatchCount, `${label}: 8 swatches`).toBe(8);
      expect(metrics.controlCount, `${label}: 21 controls`).toBe(21);
      expect(metrics.toolTopSpread, `${label}: tool/width/action top row`).toBeLessThanOrEqual(1);
      expect(metrics.controlCenterSpread, `${label}: all controls on one row`).toBeLessThanOrEqual(1);
      expect(metrics.missingLabels, `${label}: every control has an aria-label`).toEqual([]);
    };

    await checkBar("EN");

    await setLang(bob, "vi");
    await expect(bob.locator('.ann-bar [data-wb-tool="pen"]')).toHaveAttribute("aria-label", "Bút");
    await checkBar("VI");

    await bob.click("#b-people");
    await expect(bob.locator("#panel-people")).toBeVisible();
    await expect(bob.locator("#room-body")).toHaveClass(/with-panel/);
    const panelWidth = await bob.evaluate(
      () => document.getElementById("panel-people")?.getBoundingClientRect().width ?? 0,
    );
    expect(panelWidth, "people drawer is 344px").toBeGreaterThanOrEqual(343);
    expect(panelWidth, "people drawer is 344px").toBeLessThanOrEqual(345);
    await checkBar("VI + 344px drawer");

    await bob.click("#b-people");
    await expect(bob.locator("#panel-people")).toBeHidden();
    await setLang(bob, "en");
    await expect(bob.locator('.ann-bar [data-wb-tool="pen"]')).toHaveAttribute("aria-label", "Pen");
  });

  test("armed pen does not steal the grip, drag moves >=200px cleanly, fullscreen keeps the bar", async () => {
    const { bob } = pair;
    await expect(bob.locator(".ann-viewer")).toBeVisible();
    await bob.click("#b-pen");
    await expect(bob.locator("#b-pen")).toHaveAttribute("aria-pressed", "true");
    await expect(bob.locator("#pen-canvas")).toHaveClass(/armed/);

    const before = await bob.locator(".ann-bar").boundingBox();
    const grip = await bob.locator(".ann-drag").boundingBox();
    expect(before, "bar box before drag").not.toBeNull();
    expect(grip, "grip box before drag").not.toBeNull();
    if (!before || !grip) throw new Error("annotation bar geometry missing");
    const from = { x: grip.x + grip.width / 2, y: grip.y + grip.height / 2 };
    const hit = await bob.evaluate(({ x, y }) => {
      const top = document.elementsFromPoint(x, y)[0];
      return {
        cls: top?.getAttribute("class") ?? "",
        insideGrip: top?.closest(".ann-drag") !== null,
      };
    }, from);
    expect(hit.insideGrip, `grip center hit ${JSON.stringify(hit)}`).toBe(true);
    expect(await penAlphaSum(bob), "pen canvas starts empty").toBe(0);

    await bob.mouse.move(from.x, from.y);
    await bob.mouse.down();
    await bob.mouse.move(from.x + 120, from.y + 16, { steps: 4 });
    expect(await penAlphaSum(bob), "no stray pen ink during drag").toBe(0);
    await bob.mouse.move(from.x + 220, from.y + 30, { steps: 4 });
    await bob.mouse.up();
    expect(await penAlphaSum(bob), "no stray pen ink after drag").toBe(0);

    const after = await bob.locator(".ann-bar").boundingBox();
    expect(after, "bar box after drag").not.toBeNull();
    if (!after) throw new Error("annotation bar geometry missing after drag");
    expect(
      Math.hypot(after.x - before.x, after.y - before.y),
      "drag moves the bar by at least 200px",
    ).toBeGreaterThanOrEqual(200);

    await bob.click("#b-fullscreen");
    await expect
      .poll(() => bob.evaluate(() => document.fullscreenElement?.id ?? null), { timeout: 10_000 })
      .toBe("tiles");
    await expect(bob.locator(".ann-bar")).toBeVisible();
    const fullscreen = await bob.evaluate(() => {
      const tiles = document.getElementById("tiles");
      const bar = document.querySelector<HTMLElement>(".ann-bar");
      if (!tiles || !bar) return null;
      const box = bar.getBoundingClientRect();
      return {
        fullscreenId: document.fullscreenElement?.id ?? null,
        matches: tiles.matches(":fullscreen"),
        contained: document.fullscreenElement?.contains(bar) ?? false,
        display: getComputedStyle(bar).display,
        width: box.width,
        height: box.height,
      };
    });
    expect(fullscreen).not.toBeNull();
    expect(fullscreen!.fullscreenId).toBe("tiles");
    expect(fullscreen!.matches, "#tiles matches :fullscreen").toBe(true);
    expect(fullscreen!.contained, "fullscreen element contains .ann-bar").toBe(true);
    expect(fullscreen!.display).not.toBe("none");
    expect(fullscreen!.width).toBeGreaterThan(0);
    expect(fullscreen!.height).toBeGreaterThan(0);
    expect(fullscreen!.width).toBeLessThanOrEqual(580);
    expect(fullscreen!.height).toBeLessThanOrEqual(44);

    await bob.evaluate(() => {
      if (document.fullscreenElement) void document.exitFullscreen();
    });
    await expect.poll(() => bob.evaluate(() => document.fullscreenElement === null), { timeout: 10_000 }).toBe(true);
  });
});

test("narrow phone viewport fits the ann-bar and reaches the last action by horizontal scroll", async ({ browser }) => {
  const hostCtx = await newContext(browser);
  const viewerCtx = await newContext(browser, { width: 390, height: 844 });
  const host = await hostCtx.newPage();
  const viewer = await viewerCtx.newPage();
  await hostCtx.grantPermissions(["camera", "microphone"]);
  await viewerCtx.grantPermissions(["camera", "microphone"]);
  await h.installFakeDisplay(host);
  await h.installFakeDisplay(viewer);
  try {
    const hostName = h.accountId("s2nh");
    const viewerName = h.accountId("s2nv");
    await h.signIn(host, hostName);
    const room = await h.createRoom(host);
    await h.signIn(viewer, viewerName);
    await h.joinRoom(viewer, room);
    const hostId = await h.pidOf(host, hostName);

    await host.click("#b-screen");
    await expect(host.locator("#b-screen")).toHaveAttribute("aria-pressed", "true");
    await h.poll(
      () => h.shareState(viewer),
      (state) => state.presenterId === hostId,
      20_000,
      "phone viewer sees presenter",
    );
    await expect(viewer.locator(".ann-bar")).toBeVisible({ timeout: 40_000 });
    await host.evaluate(() => window.__or.ann.setAllow(true));
    await h.poll(() => h.annState(viewer), (state) => state.allow, 20_000, "phone viewer allow draw");
    await expect(viewer.locator(".ann-viewer")).toBeVisible();
    await expect(viewer.locator(".ann-viewonly")).toBeHidden();

    const fit = await viewer.evaluate(() => {
      const bar = document.querySelector<HTMLElement>(".ann-bar");
      const viewerTools = document.querySelector<HTMLElement>(".ann-bar .ann-viewer");
      const tile = bar?.closest<HTMLElement>(".tile.screen") ?? null;
      if (!bar || !viewerTools || !tile) throw new Error("ann bar or tile missing");
      const br = bar.getBoundingClientRect();
      const tr = tile.getBoundingClientRect();
      const vr = viewerTools.getBoundingClientRect();
      const cs = getComputedStyle(viewerTools);
      return {
        innerWidth: window.innerWidth,
        barLeft: br.left,
        barRight: br.right,
        barWidth: br.width,
        barHeight: br.height,
        tileRight: tr.right,
        tileWidth: tr.width,
        viewerClientWidth: viewerTools.clientWidth,
        viewerScrollWidth: viewerTools.scrollWidth,
        overflowX: cs.overflowX,
        overflowY: cs.overflowY,
      };
    });
    expect(fit.barLeft, "bar starts inside viewport").toBeGreaterThanOrEqual(-1);
    expect(fit.barRight, "bar right fits viewport").toBeLessThanOrEqual(fit.innerWidth + 1);
    expect(fit.barRight, "bar right fits tile").toBeLessThanOrEqual(fit.tileRight + 1);
    expect(fit.barWidth, "bar width fits phone stage").toBeLessThanOrEqual(fit.tileWidth + 1);
    expect(fit.barHeight, "bar stays one row").toBeLessThanOrEqual(44);
    expect(fit.overflowX, "viewer scrolls horizontally").toBe("auto");
    expect(fit.overflowY).toBe("hidden");
    expect(
      fit.viewerScrollWidth,
      "viewer content overflows horizontally at 390px",
    ).toBeGreaterThan(fit.viewerClientWidth);

    const metrics = await measureAnnBar(viewer);
    expect(metrics.width).toBeLessThanOrEqual(fit.tileWidth + 1);
    expect(metrics.height).toBeLessThanOrEqual(44);
    expect(metrics.controlCount).toBe(21);
    expect(metrics.controlCenterSpread, "one row at phone width").toBeLessThanOrEqual(1);
    expect(metrics.missingLabels).toEqual([]);

    const last = viewer.locator('.ann-bar [data-ann-action="clearMine"]');
    await last.scrollIntoViewIfNeeded();
    await viewer.evaluate(() => {
      const viewerTools = document.querySelector<HTMLElement>(".ann-bar .ann-viewer");
      if (viewerTools) viewerTools.scrollLeft = viewerTools.scrollWidth;
    });
    const reached = await viewer.evaluate(() => {
      const bar = document.querySelector<HTMLElement>(".ann-bar");
      const viewerTools = document.querySelector<HTMLElement>(".ann-bar .ann-viewer");
      const lastAction = document.querySelector<HTMLElement>('.ann-bar [data-ann-action="clearMine"]');
      if (!bar || !viewerTools || !lastAction) throw new Error("narrow controls missing");
      const br = bar.getBoundingClientRect();
      const vr = viewerTools.getBoundingClientRect();
      const cr = lastAction.getBoundingClientRect();
      return {
        scrollLeft: viewerTools.scrollLeft,
        innerWidth: window.innerWidth,
        barLeft: br.left,
        barRight: br.right,
        barTop: br.top,
        barBottom: br.bottom,
        viewerLeft: vr.left,
        viewerRight: vr.right,
        controlLeft: cr.left,
        controlRight: cr.right,
        controlTop: cr.top,
        controlBottom: cr.bottom,
      };
    });
    expect(reached.scrollLeft, "scroll container moved").toBeGreaterThan(0);
    expect(reached.controlLeft, "clearMine left inside viewer").toBeGreaterThanOrEqual(reached.viewerLeft - 1);
    expect(reached.controlRight, "clearMine right inside viewer").toBeLessThanOrEqual(reached.viewerRight + 1);
    expect(reached.controlLeft, "clearMine left inside bar").toBeGreaterThanOrEqual(reached.barLeft - 1);
    expect(reached.controlRight, "clearMine right inside bar").toBeLessThanOrEqual(reached.barRight + 1);
    expect(reached.controlRight, "clearMine right inside viewport").toBeLessThanOrEqual(reached.innerWidth + 1);
    expect(reached.controlTop, "clearMine top inside bar").toBeGreaterThanOrEqual(reached.barTop - 1);
    expect(reached.controlBottom, "clearMine bottom inside bar").toBeLessThanOrEqual(reached.barBottom + 1);
  } finally {
    await hostCtx.close();
    await viewerCtx.close();
  }
});
