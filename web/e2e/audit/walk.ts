// The state walk shared by the audit specs: it drives one browser session
// through every screen and state the shell can be in, and hands each state to a
// visitor (the screenshot spec writes an image, the axe spec analyses it).
//
// One definition of "every screen and state" keeps the two audits in step: a
// state added here is captured AND analysed.

import { Browser, BrowserContext, expect, Page } from "@playwright/test";
import * as h from "../helpers";

export type Viewport = { name: string; width: number; height: number };
export type Theme = "light" | "dark";

export const VIEWPORTS: Viewport[] = [
  { name: "phone", width: 390, height: 844 },
  { name: "tablet", width: 834, height: 1112 },
  { name: "desktop", width: 1440, height: 900 },
];

export const THEMES: Theme[] = ["light", "dark"];

/** Ordered state ids and what each one shows (used by the screenshot index). */
export const STATE_DESCRIPTIONS: Array<[string, string]> = [
  ["auth", "Sign-in screen, first load"],
  ["auth-error", "Sign-in with invalid input: inline validation error"],
  ["home", "Home screen, signed in"],
  ["prejoin", "Pre-join: live preview, device choice, join"],
  ["prejoin-camera-off", "Pre-join with the camera toggled off"],
  ["prejoin-capture-failed", "Pre-join when capture cannot start"],
  ["meeting-solo", "In a meeting alone: the empty-state prompt"],
  ["meeting-two", "Two participants, gallery layout"],
  ["meeting-speaker", "Two participants, speaker layout"],
  ["meeting-people", "Participants panel open over the stage"],
  ["meeting-more", "Overflow menu of controls that are not wired yet"],
  ["meeting-leave", "Leave confirmation"],
  ["meeting-capture-failed", "In a meeting without a local camera: the reason is shown"],
  ["settings", "Settings screen"],
];

export type Visitor = (state: string, page: Page) => Promise<void>;

export async function newContext(
  browser: Browser,
  vp: Viewport,
  theme: Theme,
  init?: () => void,
): Promise<BrowserContext> {
  const ctx = await browser.newContext({
    viewport: { width: vp.width, height: vp.height },
    deviceScaleFactor: 1,
  });
  await ctx.addInitScript(
    (t: string) => {
      try {
        localStorage.setItem("zr.theme", t);
      } catch {
        /* ignore */
      }
    },
    theme,
  );
  if (init) await ctx.addInitScript(init);
  return ctx;
}

/** Settle the frame: two RAFs plus a short pause so video has painted. */
async function settle(page: Page): Promise<void> {
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => {
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
      }),
  );
  await page.waitForTimeout(250);
}

export async function walk(browser: Browser, vp: Viewport, theme: Theme, visit: Visitor): Promise<void> {
  const main = await newContext(browser, vp, theme);
  const guest = await newContext(browser, vp, theme);
  const degraded = await newContext(browser, vp, theme, () => {
    // Exactly what a busy/exclusive camera produces (same stub as room.spec.ts).
    navigator.mediaDevices.getUserMedia = () =>
      Promise.reject(new DOMException("Could not start video source", "NotReadableError"));
  });
  const a = await main.newPage();
  const b = await guest.newPage();
  const d = await degraded.newPage();

  try {
    // ---- auth ---------------------------------------------------------------
    await h.openShell(a);
    await expect(a.locator("#view-auth")).toBeVisible();
    await settle(a);
    await visit("auth", a);

    await a.fill("#f-user", "AB");
    await a.fill("#f-pass", "short");
    await a.click("#b-register");
    await expect(a.locator("#auth-error")).toBeVisible();
    await settle(a);
    await visit("auth-error", a);

    // ---- home ---------------------------------------------------------------
    await a.fill("#f-user", h.accountId("audit"));
    await a.fill("#f-pass", "password123");
    await a.fill("#f-name", "Audit Host");
    await a.click("#b-register");
    await expect(a.locator("#view-lobby")).toBeVisible();
    await settle(a);
    await visit("home", a);

    // ---- pre-join -----------------------------------------------------------
    await a.click("#create-form button");
    await expect(a.locator("#view-prejoin")).toBeVisible();
    await expect(a.locator("#b-join-now")).toBeEnabled();
    const room = (await a.textContent("#prejoin-room"))?.trim() ?? "";
    if (!room) throw new Error("pre-join opened with no room id");
    await settle(a);
    await visit("prejoin", a);

    await a.click("#p-cam");
    await settle(a);
    await visit("prejoin-camera-off", a);
    await a.click("#p-cam");

    // ---- meeting, alone -----------------------------------------------------
    await a.click("#b-join-now");
    await expect(a.locator("#view-room")).toBeVisible();
    await h.poll(() => h.tiles(a), (t) => t.length >= 1, 20_000, "the local tile");
    await settle(a);
    await visit("meeting-solo", a);

    // ---- meeting, two participants -----------------------------------------
    await h.register(b, h.accountId("auditb"), "password456");
    await h.joinRoom(b, room);
    await h.poll(
      () => h.tiles(a),
      (t) => t.length >= 2 && t.some((x) => x.id.startsWith("tile-remote") && x.w > 0),
      30_000,
      "alice seeing two tiles",
    );
    await settle(a);
    await visit("meeting-two", a);

    await a.click("#b-layout");
    await settle(a);
    await visit("meeting-speaker", a);
    await a.click("#b-layout");

    await a.click("#b-people");
    await expect(a.locator("#panel-people")).toBeVisible();
    await settle(a);
    await visit("meeting-people", a);
    await a.click("#b-close-people");

    await a.click("#b-more");
    await expect(a.locator("#dlg-more")).toBeVisible();
    await settle(a);
    await visit("meeting-more", a);
    await a.click("#b-more-close");

    await a.click("#b-leave");
    await expect(a.locator("#dlg-leave")).toBeVisible();
    await settle(a);
    await visit("meeting-leave", a);
    await a.click("#b-leave-cancel");

    // ---- settings -----------------------------------------------------------
    await a.click("#b-leave");
    await a.click("#b-leave-confirm");
    await expect(a.locator("#view-lobby")).toBeVisible();
    await a.click("#b-settings");
    await expect(a.locator("#view-settings")).toBeVisible();
    await settle(a);
    await visit("settings", a);
    await a.click("#b-settings-back");

    // ---- degraded capture ---------------------------------------------------
    await h.register(d, h.accountId("auditd"), "password789");
    await d.click("#create-form button");
    await expect(d.locator("#view-prejoin")).toBeVisible();
    await expect(d.locator("#prejoin-error")).toBeVisible();
    await settle(d);
    await visit("prejoin-capture-failed", d);

    await d.click("#b-join-now");
    await expect(d.locator("#view-room")).toBeVisible();
    await h.poll(() => h.capture(d), (c) => c.error !== null, 20_000, "the capture failure to be reported");
    await settle(d);
    await visit("meeting-capture-failed", d);
  } finally {
    await main.close();
    await guest.close();
    await degraded.close();
  }
}
