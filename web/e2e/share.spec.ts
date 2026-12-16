// The share surface, end to end: the QR is a real code that decodes back to
// the invitation link, the link's fragment carries the passcode and is stripped
// once read, and the anonymous session neither asks for an account nor keeps
// its credential anywhere a stranger with the machine could find it.
//
// The decoder is jsQR (Apache-2.0, see THIRD-PARTY-NOTICES.md) â€” the same
// independent library a phone scanner is, not the encoder reading its own
// output back. Pixels go in, the link comes out.

import { test, expect, Browser } from "@playwright/test";
import jsQR from "jsqr";
import * as h from "./helpers";

/** The canvas as raw RGBA plus its size, base64'd to keep the transfer small. */
async function canvasPixels(
  page: import("@playwright/test").Page,
  selector: string,
): Promise<{ width: number; height: number; rgba: Uint8ClampedArray }> {
  const shot = await page.evaluate((sel) => {
    const canvas = document.querySelector<HTMLCanvasElement>(sel);
    if (!canvas) throw new Error(`no canvas at ${sel}`);
    const ctx = canvas.getContext("2d");
    if (!ctx) throw new Error("2d context unavailable");
    const { width, height } = canvas;
    const data = ctx.getImageData(0, 0, width, height).data;
    let binary = "";
    const CHUNK = 0x8000;
    for (let i = 0; i < data.length; i += CHUNK) {
      binary += String.fromCharCode(...Array.from(data.subarray(i, i + CHUNK)));
    }
    return { width, height, b64: btoa(binary) };
  }, selector);
  const bytes = Buffer.from(shot.b64, "base64");
  return { width: shot.width, height: shot.height, rgba: new Uint8ClampedArray(bytes) };
}

async function decode(page: import("@playwright/test").Page, selector: string): Promise<string> {
  const { width, height, rgba } = await canvasPixels(page, selector);
  const code = jsQR(rgba, width, height, { inversionAttempts: "dontInvert" });
  if (!code) throw new Error(`the QR at ${selector} did not decode (${width}x${height})`);
  return code.data;
}

/** Create a room through the UI and stop on the share screen. */
async function toShareScreen(
  browser: Browser,
  opts: { room?: string; passcode?: string } = {},
): Promise<{
  page: import("@playwright/test").Page;
  room: string;
  passcode: string;
  close: () => Promise<void>;
}> {
  const ctx = await browser.newContext();
  const page = await ctx.newPage();
  await h.signIn(page, "Share Host");
  const room = opts.room ?? `Share-${h.accountId("sync")}#2026`;
  const passcode = opts.passcode ?? "Pass#99";
  await page.fill("#f-new-room", room);
  await page.fill("#f-passcode", passcode);
  await page.click("#b-create");
  await expect(page.locator("#view-share")).toBeVisible();
  await expect(page.locator("#share-room")).toHaveText(room);
  return { page, room, passcode, close: () => ctx.close() };
}

test("the share QR decodes to the invitation link, which round-trips back into the form", async ({
  browser,
}) => {
  const host = await toShareScreen(browser);
  try {
    const link = await host.page.textContent("#share-link");
    expect(link, "the link is on screen").toBeTruthy();
    // The identifying half is the ID; the secret half is the passcode â€” and both
    // live in the fragment, the part no browser ever sends to a server.
    const url = new URL(link!);
    expect(url.search, "nothing identifying in the query string").toBe("");
    const params = new URLSearchParams(url.hash.slice(1));
    expect(params.get("join")).toBe(host.room);
    expect(params.get("passcode")).toBe(host.passcode);

    const decoded = await decode(host.page, "#share-qr");
    expect(decoded, "the QR encodes exactly the link on screen").toBe(link);

    // A guest opens the link: both fields are filled, and the fragment â€” the
    // passcode with it â€” is gone from the address bar before anything renders.
    const guestCtx = await browser.newContext();
    const guest = await guestCtx.newPage();
    try {
      await guest.goto(link!);
      await guest.waitForFunction(() => typeof window.__or === "object");
      await expect(guest.locator("#view-welcome")).toBeVisible();
      await expect(guest.locator("#f-room")).toHaveValue(host.room);
      await expect(guest.locator("#f-join-passcode")).toHaveValue(host.passcode);
      expect(await guest.evaluate(() => location.hash), "the fragment is stripped").toBe("");
    } finally {
      await guestCtx.close();
    }
  } finally {
    await host.close();
  }
});

test("the in-meeting invite shows the same decodable code", async ({ browser }) => {
  const host = await toShareScreen(browser);
  try {
    await host.page.click("#b-enter");
    // Entering the room is the same pre-join step a guest gets.
    await expect(host.page.locator("#view-prejoin")).toBeVisible();
    await host.page.click("#b-join-now");
    await expect(host.page.locator("#view-room")).toBeVisible();
    await host.page.click("#b-share");
    await expect(host.page.locator("#dlg-invite")).toBeVisible();

    const invite = await host.page.textContent("#invite-link");
    expect(invite).toContain(`join=${encodeURIComponent(host.room)}`);
    const decoded = await decode(host.page, "#invite-qr");
    expect(decoded, "the dialog's QR is the same link").toBe(invite);
  } finally {
    await host.close();
  }
});

test("an anonymous boot asks for no account and keeps the credential in sessionStorage only", async ({
  browser,
}) => {
  const ctx = await browser.newContext();
  const page = await ctx.newPage();
  const paths: string[] = [];
  page.on("request", (req) => {
    const url = new URL(req.url());
    if (url.pathname.startsWith("/api/")) paths.push(url.pathname);
  });
  try {
    await h.signIn(page, "Anon Host");
    const room = await h.createRoom(page);
    // The socket has attached by the time the room view is up; give the
    // `/api/mode` probe and the join POST time to be observed too.
    expect(paths).toContain("/api/mode");
    expect(paths, "anonymous mode has no /api/me to ask").not.toContain("/api/me");

    // The credential is a tab-scoped secret: sessionStorage, never localStorage.
    const held = await page.evaluate(() => ({
      session: sessionStorage.getItem("or.participant"),
      local: localStorage.getItem("or.participant"),
    }));
    expect(held.local, "a room credential must not outlive the tab").toBeNull();
    const cred = JSON.parse(held.session ?? "{}") as { room_id?: string; token?: string };
    expect(cred.room_id).toBe(room);
    expect(cred.token, "the tab holds a real credential").toBeTruthy();
  } finally {
    await ctx.close();
  }
});

test("the signalling socket offers or.v1 and the credential, and the server answers or.v1", async ({
  browser,
}) => {
  const host = await toShareScreen(browser);
  try {
    const room = host.room;
    await host.page.click("#b-enter");
    await expect(host.page.locator("#view-prejoin")).toBeVisible();
    await host.page.click("#b-join-now");
    await expect(host.page.locator("#view-room")).toBeVisible();

    // A second socket on the same credential, opened from the page so the
    // browser builds the handshake exactly as the product does. The negotiated
    // protocol is the family name: an echoed token here would put the secret in
    // every proxy log and in devtools history.
    const result = await host.page.evaluate(
      ([roomId]) =>
        new Promise<{ protocol: string; token: string }>((resolve, reject) => {
          const cred = JSON.parse(sessionStorage.getItem("or.participant") ?? "{}") as {
            token?: string;
          };
          const token = cred.token ?? "";
          const scheme = location.protocol === "https:" ? "wss" : "ws";
          const ws = new WebSocket(`${scheme}://${location.host}/api/rooms/${encodeURIComponent(roomId!)}/ws`, [
            "or.v1",
            `or.auth.${token}`,
          ]);
          const timer = setTimeout(() => reject(new Error("the socket never opened")), 15_000);
          ws.onopen = () => {
            clearTimeout(timer);
            const protocol = ws.protocol;
            ws.close();
            resolve({ protocol, token });
          };
          ws.onerror = () => {
            clearTimeout(timer);
            reject(new Error("the socket was refused"));
          };
        }),
      [room],
    );
    expect(result.token, "there was a credential to offer").toBeTruthy();
    expect(result.protocol, "the server selects the family protocol").toBe("or.v1");
    expect(result.protocol, "and never the credential").not.toContain(result.token);
  } finally {
    await host.close();
  }
});

test("the passcode is masked by default, can be revealed, and can be generated", async ({ browser }) => {
  const ctx = await browser.newContext();
  const page = await ctx.newPage();
  try {
    await h.signIn(page, "Mask Host");

    // The create form masks the passcode and offers a reveal toggle.
    await expect(page.locator("#f-passcode")).toHaveAttribute("type", "password");
    await page.click("#b-pass-gen");
    const generated = await page.inputValue("#f-passcode");
    expect(generated, "the generator makes a read-aloud passcode").toMatch(/^[a-z0-9]+-[a-z0-9]+-[a-z0-9]+$/);
    expect(generated.length, "at least the passcode minimum").toBeGreaterThanOrEqual(8);
    await page.click("#b-pass-gen");
    expect(await page.inputValue("#f-passcode"), "two generations differ").not.toBe(generated);

    await page.click("#b-pass-reveal");
    await expect(page.locator("#f-passcode")).toHaveAttribute("type", "text");
    await page.click("#b-pass-reveal");
    await expect(page.locator("#f-passcode")).toHaveAttribute("type", "password");

    // On the share screen the passcode starts masked; Show puts it on screen.
    const room = `Mask-${h.accountId("sync")}#2026`;
    await page.fill("#f-new-room", room);
    await page.fill("#f-passcode", "Room-Pass-1");
    await page.click("#b-create");
    await expect(page.locator("#view-share")).toBeVisible();
    expect(await page.textContent("#share-pass"), "the passcode is not on screen by default").not.toContain(
      "Room-Pass-1",
    );
    await page.click("#b-pass-show");
    await expect(page.locator("#share-pass")).toHaveText("Room-Pass-1");
    await expect(page.locator("#b-pass-show")).toHaveAttribute("aria-pressed", "true");
  } finally {
    await ctx.close();
  }
});

test("copy falls back to a legacy execCommand when the clipboard API is absent", async ({ browser }) => {
  const ctx = await browser.newContext();
  // No `navigator.clipboard` (the insecure-context / old-browser case), so the
  // only way the copy can succeed is the hidden-textarea fallback.
  await ctx.addInitScript(() => {
    (window as unknown as { __copyCalls: number }).__copyCalls = 0;
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: undefined });
    document.execCommand = ((command: string) => {
      if (command === "copy") (window as unknown as { __copyCalls: number }).__copyCalls += 1;
      return true;
    }) as typeof document.execCommand;
  });
  const page = await ctx.newPage();
  try {
    await h.signIn(page, "Copy Host");
    await page.fill("#f-new-room", `Copy-${h.accountId("sync")}#2026`);
    await page.fill("#f-passcode", "Pass#99");
    await page.click("#b-create");
    await expect(page.locator("#view-share")).toBeVisible();
    await page.click("#b-copy-link");
    const calls = await page.evaluate(() => (window as unknown as { __copyCalls: number }).__copyCalls);
    expect(calls, "the fallback path ran").toBeGreaterThanOrEqual(1);
  } finally {
    await ctx.close();
  }
});

test("the share screen warns that anyone with the code can join and that a loopback link is local-only", async ({
  browser,
}) => {
  const ctx = await browser.newContext({ locale: "en-US" });
  const page = await ctx.newPage();
  try {
    await h.signIn(page, "Warn Host");
    await page.fill("#f-new-room", `Warn-${h.accountId("sync")}#2026`);
    await page.fill("#f-passcode", "Pass#99");
    await page.click("#b-create");
    await expect(page.locator("#view-share")).toBeVisible();

    await expect(page.locator("#share-qr-warn")).toBeVisible();
    await expect(page.locator("#share-qr-warn")).toContainText("Anyone who sees this code can join");

    // The gate serves from http://localhost:8080, so no other device can open
    // the link and the screen has to say so.
    await expect(page.locator("#share-unreachable")).toBeVisible();
    await expect(page.locator("#share-unreachable")).toContainText("only this computer");
  } finally {
    await ctx.close();
  }
});



