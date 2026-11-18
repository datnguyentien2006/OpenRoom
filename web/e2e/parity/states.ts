// Bring the shell to the state each prototype draws, at an exact viewport.
//
// The shell is a different product: these are the same walks the functional
// suite takes (helpers.ts), not a fixture that writes markup by hand. A parity
// result measured on hand-built markup would not be the shipped screen.

import { expect, type Browser, type Page } from "@playwright/test";
import { accountId, joinRoom, openShell, signIn } from "../helpers";
import type { ViewportSpec } from "./roles";

export type Prepared = {
  page: Page;
  /** Extra pages opened for this state (the second participant). */
  others: Page[];
  close: () => Promise<void>;
};

async function newContext(browser: Browser, vp: ViewportSpec) {
  return browser.newContext({
    viewport: { width: vp.width, height: vp.height },
    deviceScaleFactor: 1,
    colorScheme: "light",
  });
}

async function openAt(browser: Browser, vp: ViewportSpec, dark: boolean): Promise<Page> {
  const ctx = await newContext(browser, vp);
  const page = await ctx.newPage();
  if (dark) await page.emulateMedia({ colorScheme: "dark" });
  await openShell(page);
  return page;
}

/** Welcome: the first screen, with the name filled so the hero is not empty. */
async function welcome(page: Page): Promise<void> {
  await expect(page.locator("#view-welcome")).toBeVisible();
  await page.fill("#f-name", "Parity Host");
}

/** Share: create a room and stop on the screen that shows its credentials. */
const PASSCODE = "Parity#2026";

async function share(page: Page): Promise<string> {
  await welcome(page);
  const room = accountId("parity");
  await page.fill("#f-new-room", room);
  await page.fill("#f-passcode", PASSCODE);
  await page.click("#b-create");
  await expect(page.locator("#view-share")).toBeVisible();
  await expect(page.locator("#share-room")).toHaveText(room);
  return room;
}

/**
 * Park the pointer and let the hover transition finish.
 *
 * Playwright leaves the cursor where it last clicked, which is inside a card;
 * `.card:hover` then animates the border over 0.2 s. A measurement taken in
 * that window reads a colour that is in neither theme.
 */
async function settle(page: Page): Promise<void> {
  await page.mouse.move(1, 1);
  await page.waitForTimeout(250);
}

/** Pre-join: the host's own hand-off, with capture settled. */
async function prejoin(page: Page): Promise<string> {
  const room = await share(page);
  await page.click("#b-enter");
  await expect(page.locator("#view-prejoin")).toBeVisible();
  await expect(page.locator("#b-join-now")).toBeEnabled();
  return room;
}

/**
 * Open the shell on `screen` at `vp`.
 *
 * The meeting needs a second person: the prototype draws two tiles, and a solo
 * stage would compare a one-tile grid against a two-tile one.
 */
export async function prepare(
  browser: Browser,
  vp: ViewportSpec,
  screen: string,
): Promise<Prepared> {
  const dark = screen === "meeting";
  const page = await openAt(browser, vp, dark);
  const others: Page[] = [];
  const ctxs = [page.context()];
  const close = async () => {
    for (const c of ctxs) await c.close();
  };

  switch (screen) {
    case "welcome":
      await welcome(page);
      break;

    case "share":
      await share(page);
      break;

    case "prejoin":
      await prejoin(page);
      break;

    case "meeting": {
      const room = await prejoin(page);
      await page.click("#b-join-now");
      await expect(page.locator("#view-room")).toBeVisible();

      const bob = await openAt(browser, vp, dark);
      ctxs.push(bob.context());
      others.push(bob);
      await signIn(bob, "Parity Guest");
      await joinRoom(bob, room, PASSCODE);

      // Both stages must be showing both tiles: the comparison is of the grid
      // the prototype draws, not of a tile that happens to have arrived.
      await expect(page.locator("#tiles > .tile")).toHaveCount(2);
      await expect(bob.locator("#tiles > .tile")).toHaveCount(2);
      break;
    }

    default:
      throw new Error(`unknown parity screen ${screen}`);
  }

  await settle(page);
  return { page, others, close };
}