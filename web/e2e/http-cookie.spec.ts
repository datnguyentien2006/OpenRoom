// Gate 3b — the premise behind ADR-0012, measured instead of assumed.
//
// The session cookie is `Secure` unconditionally. Browsers only store a Secure
// cookie from a "potentially trustworthy" origin — `https://`, `localhost`,
// `127.0.0.1`, `[::1]`. On `http://<lan-ip>` the Set-Cookie is silently
// discarded: registration returns 200 and the UI moves on, then the first
// authenticated call is 401. That is the failure the TLS gate exists to
// prevent, and this spec is its regression test.
//
// Run it with: scripts/e2e.ps1 -Lan -Spec http-cookie.spec.ts
// (skipped on every other run: needs a plain-http, non-loopback origin).

import { test, expect } from "@playwright/test";
import * as h from "./helpers";

test("plain http on a LAN origin drops the Secure cookie: register 200, /api/me 401", async ({
  browser,
  baseURL,
}) => {
  const origin = baseURL ?? "";
  const host = origin ? new URL(origin).hostname : "";
  test.skip(origin.startsWith("https://"), "that is tls.spec.ts's job");
  test.skip(
    ["localhost", "127.0.0.1", "::1", ""].includes(host),
    "not a LAN origin: run scripts/e2e.ps1 -Lan",
  );

  const ctx = await browser.newContext();
  const page = await ctx.newPage();
  try {
    // `apiJson` fetches a relative path from inside the page, and a relative URL
    // cannot resolve on the fresh `about:blank` a new tab starts on. Navigate to
    // the origin first.
    await page.goto(origin);
    // The account surface exists only in accounts mode, and that is the mode
    // the -Tls/-Lan gates boot; the anonymous product has no cookie at all.
    const mode = await h.apiJson(page, "/api/mode");
    test.skip(
      (mode.json as { auth_mode?: string }).auth_mode !== "accounts",
      "accounts mode only: run scripts/e2e.ps1 -Lan",
    );

    // Registration still succeeds server-side: the account exists, the UI moves
    // to the welcome screen. Only the cookie is refused by the browser.
    const user = h.accountId("lanuser");
    await h.registerAccount(page, user, "password123");

    const cookie = (await ctx.cookies()).find((c) => c.name === "zr_session");
    expect(cookie, `browser stored a Secure cookie from ${origin}?`).toBeUndefined();

    // And the very next authenticated call proves it: no session, no user.
    const me = await h.apiJson(page, "/api/me");
    expect(me.status, `GET /api/me over ${origin} without a cookie`).toBe(401);

    // The account itself was created — the 401 is about transport, not auth.
    const login = await h.apiJson(page, "/api/login", {
      user_id: user,
      password: "password123",
    });
    expect(login.status, "the same credentials over the same origin").toBe(200);

    console.log(
      `PASS: ${origin} — register 200, Set-Cookie dropped (no zr_session in the jar), ` +
        `/api/me 401; this is why the gate runs over TLS`,
    );
  } finally {
    await ctx.close();
  }
});