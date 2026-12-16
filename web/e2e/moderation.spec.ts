// Gate 3 — the moderation controls, proved through the real UI.
//
// Every control the room view enables must have a spec here or it does not
// ship enabled. The verdicts are the server's own fan-out (roster roles, mute
// flags, the removed member's landing screen) read through `window.__or` and
// the DOM — never "the click did not throw".
//
// What the UI enables for moderation, and where each is proven:
//   mute member      -> "the host mutes a guest…" (this file)
//   release a mute   -> "the host releases a mute in a strict room…"
//   lock meeting     -> "the host locks the meeting…"
//   remove member    -> "the host removes a guest…"
//   appoint co-host  -> "the host appoints a co-host…"
//   transfer host    -> "the host transfers the meeting…"

import { test, expect, Browser } from "@playwright/test";
import * as h from "./helpers";

// The moderate controls' labels are asserted as text below; pin the language
// rather than depend on the machine's navigator.language.
test.use({ locale: "en-US" });

type Pair = h.Pair;

async function openPeople(page: import("@playwright/test").Page): Promise<void> {
  await page.click("#b-people");
  await expect(page.locator("#panel-people")).toBeVisible();
}

/** The one roster row for a member, in this window's panel. */
function row(page: import("@playwright/test").Page, userId: string) {
  return page.locator(`#roster li [data-target="${userId}"]`).locator("xpath=ancestor::li");
}

/** A host and a guest in one room, sockets included. */
async function pairOf(browser: Browser): Promise<Pair> {
  return h.twoPersonRoom(browser);
}

test("the host mutes a guest from the roster, and both windows see it", async ({ browser }) => {
  // Strict mode is the opt-in rule (ADR-0018): the room is created with it so
  // the disabled control has something to prove.
  const pair = await h.twoPersonRoom(browser, [], { muteMode: "strict" });
  try {
    await openPeople(pair.alice);
    await pair.alice.click(`[data-action="mute"][data-target="${pair.bobId}"]`);

    // The flag is the room's shared truth: it flips on the muter's window
    // first, then everywhere — and the muted guest's own stale local state
    // (a media_state re-send from a join still in flight) cannot talk the
    // room out of a host mute; the server broadcasts the enforced truth.
    await h.poll(
      () => h.roster(pair.alice),
      (ros) => ros.find((r) => r.name === pair.bobName)?.mic_muted === true,
      15_000,
      "alice: bob's mic flag down",
    );
    await h.poll(
      () => h.roster(pair.bob),
      (ros) => ros.find((r) => r.name === pair.bobName)?.mic_muted === true,
      15_000,
      "bob: his own mic flag down",
    );

    // Strict mode (opted into above): the mute is the host's, so the guest's
    // mic control is not his to press — it says why and is disabled (ADR-0018).
    await h.poll(
      () => h.roster(pair.bob),
      (ros) => ros.find((r) => r.name === pair.bobName)?.host_muted === true,
      15_000,
      "bob: the mute is marked as the host's",
    );
    expect(await pair.bob.isDisabled("#b-mic")).toBe(true);
    // The dock is icon-only, so the reason lives in the accessible name and the
    // tooltip rather than in a visible label.
    await expect(pair.bob.locator("#b-mic")).toHaveAttribute("aria-label", "Muted by host");
    await expect(pair.bob.locator("#b-mic")).toHaveAttribute("title", "Muted by host");
  } finally {
    await pair.close();
  }
});

test("in the default (allow-mode) room the muted guest takes his mic back, on both windows", async ({
  browser,
}) => {
  // No mute_mode on the create call: allow is the default (ADR-0018).
  const pair = await h.twoPersonRoom(browser);
  try {
    await openPeople(pair.alice);
    await pair.alice.click(`[data-action="mute"][data-target="${pair.bobId}"]`);

    await h.poll(
      () => h.roster(pair.bob),
      (ros) => ros.find((r) => r.name === pair.bobName)?.host_muted === true,
      15_000,
      "bob: host-muted",
    );
    // Allow mode: the same mute, but the control stays live.
    expect(await pair.bob.isDisabled("#b-mic")).toBe(false);

    await pair.bob.click("#b-mic");
    await h.poll(
      () => h.roster(pair.bob),
      (ros) => {
        const me = ros.find((r) => r.name === pair.bobName);
        return me?.mic_muted === false && me?.host_muted === false;
      },
      15_000,
      "bob: the server accepted his unmute and cleared the host's flag",
    );
    await h.poll(
      () => h.roster(pair.alice),
      (ros) => {
        const him = ros.find((r) => r.name === pair.bobName);
        return him?.mic_muted === false && him?.host_muted === false;
      },
      15_000,
      "alice: hears the release too",
    );
  } finally {
    await pair.close();
  }
});

test("the host releases a mute in a strict room: the guest is allowed to unmute himself", async ({
  browser,
}) => {
  // Strict mode is where a host mute has no route out for the guest (ADR-0018:
  // "the host releases it"). The release clears the host's rule, but it must
  // NOT open the guest's microphone: the row reads "Allow ... to speak", the
  // guest is left muted, and he unmutes himself.
  const pair = await h.twoPersonRoom(browser, [], { muteMode: "strict" });
  try {
    await openPeople(pair.alice);
    await pair.alice.click(`[data-action="mute"][data-target="${pair.bobId}"]`);
    await h.poll(
      () => h.roster(pair.bob),
      (ros) => ros.find((r) => r.name === pair.bobName)?.host_muted === true,
      15_000,
      "bob: host-muted",
    );
    expect(await pair.bob.isDisabled("#b-mic")).toBe(true);

    // The same row now offers the release, and its label says what it does: it
    // allows the guest to speak, it does not unmute him.
    const release = pair.alice.locator(`[data-action="release"][data-target="${pair.bobId}"]`);
    await expect(release).toHaveAttribute("aria-label", `Allow ${pair.bobName} to speak`);
    await release.click();

    // The host's rule is gone, but the mic flag stays down on both windows:
    // the release did not turn his microphone on.
    await h.poll(
      () => h.roster(pair.alice),
      (ros) => {
        const him = ros.find((r) => r.name === pair.bobName);
        return him?.mic_muted === true && him?.host_muted === false;
      },
      15_000,
      "alice: the release cleared the host flag and left the mic down",
    );
    await h.poll(
      () => h.roster(pair.bob),
      (ros) => {
        const me = ros.find((r) => r.name === pair.bobName);
        return me?.mic_muted === true && me?.host_muted === false;
      },
      15_000,
      "bob: released, still muted",
    );
    // The dock is his again — enabled — but it reads Unmute: he has to press it.
    expect(await pair.bob.isDisabled("#b-mic")).toBe(false);
    await expect(pair.bob.locator("#b-mic")).toHaveAttribute("aria-label", "Unmute");

    // His own unmute is what speaks, and both windows see it.
    await pair.bob.click("#b-mic");
    await h.poll(
      () => h.roster(pair.bob),
      (ros) => {
        const me = ros.find((r) => r.name === pair.bobName);
        return me?.mic_muted === false && me?.host_muted === false;
      },
      15_000,
      "bob: his own unmute opened the mic",
    );
    await h.poll(
      () => h.roster(pair.alice),
      (ros) => ros.find((r) => r.name === pair.bobName)?.mic_muted === false,
      15_000,
      "alice: hears him unmute himself",
    );
  } finally {
    await pair.close();
  }
});

test("the host locks the meeting: badge on both windows, control reads pressed", async ({
  browser,
}) => {
  const pair = await pairOf(browser);
  try {
    await openPeople(pair.alice);
    await pair.alice.click("#b-lock");

    await h.poll(
      () => pair.alice.getAttribute("#lock-badge", "hidden"),
      (hidden) => hidden === null,
      15_000,
      "alice: the lock badge is shown",
    );
    expect(await pair.alice.getAttribute("#b-lock", "aria-pressed")).toBe("true");

    await h.poll(
      () => pair.bob.getAttribute("#lock-badge", "hidden"),
      (hidden) => hidden === null,
      15_000,
      "bob: the lock badge is shown",
    );
  } finally {
    await pair.close();
  }
});

test("the host removes a guest: he lands on the lobby and is told why", async ({ browser }) => {
  const pair = await pairOf(browser);
  try {
    await openPeople(pair.alice);
    await pair.alice.click(`[data-action="remove"][data-target="${pair.bobId}"]`);
    // Destructive to the target: behind a confirmation.
    await expect(pair.alice.locator("#dlg-remove")).toBeVisible();
    await pair.alice.click("#b-remove-confirm");

    // The removed window: back at the welcome screen, with the server's reason.
    await h.poll(
      async () => ({
        welcome: await pair.bob.isVisible("#view-welcome"),
        notice: await pair.bob.textContent("#welcome-error"),
      }),
      (s) => s.welcome && /removed/i.test(s.notice ?? ""),
      15_000,
      "bob: removed to the welcome screen with the host's reason",
    );

    // The host's window: the seat is gone.
    await h.poll(
      () => h.roster(pair.alice),
      (ros) => ros.length === 1 && !ros.some((r) => r.name === pair.bobName),
      15_000,
      "alice: bob is off the roster",
    );
  } finally {
    await pair.close();
  }
});

test("the host appoints a co-host: the badge follows, and the co-host gets the controls", async ({
  browser,
}) => {
  const pair = await pairOf(browser);
  try {
    await openPeople(pair.alice);
    await pair.alice.click(`[data-action="cohost"][data-target="${pair.bobId}"]`);

    await h.poll(
      () => h.roster(pair.bob),
      (ros) => ros.find((r) => r.name === pair.bobName)?.role === "cohost",
      15_000,
      "bob: his own badge says co-host",
    );
    // The fan-out is a message, not a synchronous side effect: alice's own
    // window can be a few milliseconds behind bob's even though the server
    // queued her copy first (her page pays for the HTTP response and the
    // re-render, his for a small frame). Wait for the same frame every other
    // assertion in this file waits for; the expected value is unchanged.
    await h.poll(
      () => h.roster(pair.alice),
      (ros) => ros.find((r) => r.name === pair.bobName)?.role === "cohost",
      15_000,
      "alice: bob's badge says co-host",
    );

    // The co-host sees the room control too (lock), but may not touch the
    // host: no action buttons on alice's row.
    await openPeople(pair.bob);
    await expect(pair.bob.locator("#b-lock")).toBeVisible();
    await expect(
      pair.bob.locator(`#roster li [data-target="${pair.aliceId}"]`),
    ).toHaveCount(0);
  } finally {
    await pair.close();
  }
});

test("the host transfers the meeting: both badges swap, and the new host can act", async ({
  browser,
}) => {
  const pair = await pairOf(browser);
  try {
    await openPeople(pair.alice);
    await pair.alice.click(`[data-action="host"][data-target="${pair.bobId}"]`);

    await h.poll(
      () => h.roster(pair.alice),
      (ros) =>
        ros.find((r) => r.name === pair.bobName)?.role === "host" &&
        ros.find((r) => r.name === pair.aliceName)?.role === "cohost",
      15_000,
      "alice: bob is host, she is co-host",
    );
    await h.poll(
      () => h.roster(pair.bob),
      (ros) =>
        ros.find((r) => r.name === pair.bobName)?.role === "host" &&
        ros.find((r) => r.name === pair.aliceName)?.role === "cohost",
      15_000,
      "bob: he is host, alice is co-host",
    );

    // The new host may act on the old one (mute is on the row he owns).
    await openPeople(pair.bob);
    await expect(
      pair.bob.locator(`[data-action="mute"][data-target="${pair.aliceId}"]`),
    ).toBeVisible();
  } finally {
    await pair.close();
  }
});

// Guard against silent drift: a guest sees an honest, quiet roster — the
// moderation buttons exist only for members who may use them.
test("a guest sees no moderation buttons and no lock control", async ({ browser }) => {
  const pair = await pairOf(browser);
  try {
    await openPeople(pair.bob);
    await expect(pair.bob.locator("#b-lock")).toBeHidden();
    await expect(row(pair.bob, pair.aliceId).locator("[data-action]")).toHaveCount(0);
  } finally {
    await pair.close();
  }
});


