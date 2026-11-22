// Gate 3 — TLS from a NON-localhost origin (ADR-0012).
//
// The session cookie is `Secure` unconditionally, so over plain `http://` a
// browser refuses to store it on any origin that is not a loopback secure
// context — login "works" and then every following call is 401. This spec is
// the proof that the same flow works over TLS from the LAN-facing address the
// media plane already advertises (the WSL eth0 IP).
//
// Run it with: scripts/e2e.ps1 -Tls   (skipped on a plain-http run).

import { test, expect } from "@playwright/test";
import * as h from "./helpers";

test("login over TLS from a non-localhost origin stores and uses the Secure cookie", async ({
  browser,
  baseURL,
}) => {
  const origin = baseURL ?? "";
  test.skip(!origin.startsWith("https://"), "TLS gate: run scripts/e2e.ps1 -Tls");
  const host = new URL(origin).hostname;
  expect(
    ["localhost", "127.0.0.1", "::1"].includes(host),
    `this gate must run against a non-loopback origin, got ${host}`,
  ).toBe(false);

  const ctx = await browser.newContext();
  const page = await ctx.newPage();
  try {
    // Navigate to the origin before the first probe: `apiJson` fetches a
    // *relative* path from inside the page, and a relative URL cannot resolve
    // on the fresh `about:blank` a new tab starts on ("Failed to parse URL from
    // /api/mode"). Navigation is what gives the tab its origin.
    await page.goto(origin);
    const mode = await h.apiJson(page, "/api/mode");
    test.skip(
      (mode.json as { auth_mode?: string }).auth_mode !== "accounts",
      "accounts mode only: run scripts/e2e.ps1 -Tls",
    );
    const user = h.accountId("tlsuser");
    await h.registerAccount(page, user, "password123");

    // 1. The cookie survives: /api/me is only 200 if the browser stored the
    //    Secure cookie and echoed it back over the same TLS connection.
    const me = await h.apiJson(page, "/api/me");
    expect(me.status, `GET /api/me over ${origin}`).toBe(200);
    expect((me.json as { user_id: string }).user_id).toBe(user);

    // 2. Flags as the browser sees them, not as the server claims.
    const cookie = (await ctx.cookies()).find((c) => c.name === "zr_session");
    expect(cookie, "zr_session cookie present in the browser jar").toBeDefined();
    expect(cookie?.secure, "cookie is Secure").toBe(true);
    expect(cookie?.httpOnly, "cookie is HttpOnly").toBe(true);
    expect(cookie?.sameSite, "cookie is SameSite=Lax").toBe("Lax");

    // 3. HttpOnly means script cannot read the token.
    expect(await page.evaluate(() => document.cookie)).not.toContain("zr_session");

    // 4. The signalling socket upgraded over wss:// on the same origin: the
    //    roster arrives with alice seated.
    const room = await h.createRoom(page);
    const ros = await h.poll(() => h.roster(page), (r) => r.length === 1, 20_000, "roster over wss");
    expect(ros[0]?.name).toBe(user);

    console.log(
      `PASS: ${origin} (room ${room}) — Secure+HttpOnly cookie stored, /api/me 200, wss roster 1`,
    );
  } finally {
    await ctx.close();
  }
});

// The anonymous flow has no cookie at all: its credential is a bearer token in
// sessionStorage, so the accounts test above proves nothing about it. What it
// does need from TLS is the *secure context* itself — `getUserMedia` is refused
// on a plain-http origin that is not loopback, which would make the shipped
// default unusable from any other machine on the LAN. This test is the proof.
test("anonymous flow over TLS from a non-localhost origin: capture, wss and a room", async ({
  browser,
  baseURL,
}) => {
  const origin = baseURL ?? "";
  test.skip(!origin.startsWith("https://"), "TLS gate: run scripts/e2e.ps1 -Tls");
  const host = new URL(origin).hostname;
  expect(["localhost", "127.0.0.1", "::1"].includes(host), `non-loopback origin required, got ${host}`).toBe(
    false,
  );

  const ctx = await browser.newContext();
  const page = await ctx.newPage();
  try {
    // Same reason as the accounts test above: the relative `fetch` in `apiJson`
    // needs the tab to be on the origin first.
    await page.goto(origin);
    const mode = await h.apiJson(page, "/api/mode");
    test.skip(
      (mode.json as { auth_mode?: string }).auth_mode === "accounts",
      "anonymous mode only: run scripts/e2e.ps1 -Tls against the default deployment",
    );

    await h.signIn(page, h.accountId("tlson"));
    expect(await page.evaluate(() => window.isSecureContext), "secure context over TLS").toBe(true);

    const room = await h.createRoom(page);
    const capture = await h.capture(page);
    expect(capture.error, "getUserMedia over TLS").toBeNull();
    expect(capture.video, "a video track is live").toBe(true);

    const ros = await h.poll(() => h.roster(page), (r) => r.length === 1, 20_000, "roster over wss");
    expect(ros[0]?.role, "the anonymous host is seated").toBe("host");
    expect((await page.evaluate(() => location.protocol)), "wss namespace").toBe("https:");

    // The credential is held by the tab, not by a cookie jar.
    const cookies = await ctx.cookies();
    expect(cookies.find((c) => c.name === "zr_session"), "no session cookie in anonymous mode").toBeUndefined();

    console.log(`PASS: ${origin} (room ${room}) — secure context, capture, wss roster 1, no cookie`);
  } finally {
    await ctx.close();
  }
});