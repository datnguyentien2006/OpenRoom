// Gate 4 - the collaboration controls this pass wired: the chat transcript, the
// raise-hand toggle and the active-speaker ring. Every verdict is a DOM state the
// server's fan-out confirms (a delivered `chat` line, a `hand_raised` frame) or a
// page-side fact (the transcript renders the body as text, never markup) — never
// "the click did not throw".
//
// One meeting drives the whole file (`test.describe.serial`): the controls act
// in order, and the last test proves that leaving clears the transcript, the
// unread badge, the raised hand and the drawer. Chat and Raise hand are real
// dock controls now, so the overflow (`#more-list`) holds the five remaining
// "not wired" rows and is covered by controls.spec.ts, not here.

import { test, expect, Page } from "@playwright/test";
import * as h from "./helpers";

// The roster carries `hand_raised` (and `speaking`) on every entry, but the
// shared `RosterEntry` type narrows to the fields the older specs read.
// Widen it here rather than change the shared type other specs depend on.
type RosterLive = h.RosterEntry & { hand_raised?: boolean; speaking?: boolean };

type Ctx = { pair: h.Pair };
let fixture: Ctx;

/** The transcript line whose text contains `body` (bodies are unique per test). */
function lineWith(page: Page, body: string) {
  return page.locator("#chat-list .chat-line", { hasText: body });
}

/** The rendered `.chat-text` node carrying `body` verbatim. */
function textWith(page: Page, body: string) {
  return page.locator("#chat-list .chat-text", { hasText: body });
}

/** Type into the composer and submit it the way a person does: Enter. */
async function sendChat(page: Page, body: string): Promise<void> {
  await page.fill("#chat-input", body);
  await page.press("#chat-input", "Enter");
}

/** Whether the dock's unread badge is shown, and what it reads. */
async function badge(page: Page): Promise<{ hidden: boolean; text: string }> {
  return page.evaluate(() => {
    const el = document.getElementById("chat-badge") as HTMLElement;
    return { hidden: el.hidden, text: el.textContent ?? "" };
  });
}

test.describe.serial("collab: chat and raise hand", () => {
  test.beforeAll(async ({ browser }) => {
    fixture = { pair: await h.twoPersonRoom(browser) };
  });

  test.afterAll(async () => {
    await fixture?.pair.close();
  });

  test("chat crosses both ways: each line reaches the other window with its sender's name", async () => {
    const { alice, bob, aliceName, bobName } = fixture.pair;
    const fromAlice = h.accountId("msg-a");
    const fromBob = h.accountId("msg-b");

    // Alice's Chat opens as the drawer's Chat tab.
    await alice.click("#b-chat");
    await expect(alice.locator("#panel-chat-body")).toBeVisible();
    await sendChat(alice, fromAlice);

    // Her own line is the server's echo, tagged with her display name: the
    // sender label is the name, not the local placeholder.
    await h.poll(
      () => textWith(alice, fromAlice).count(),
      (n) => n === 1,
      15_000,
      "alice: her own line came back",
    );
    await expect(lineWith(alice, fromAlice).locator(".chat-sender")).toHaveText(aliceName);

    // Bob's window never typed it: the line reaches him through the room's
    // fan-out.
    await h.poll(
      () => textWith(bob, fromAlice).count(),
      (n) => n === 1,
      15_000,
      "bob: alice's line arrived",
    );
    await expect(lineWith(bob, fromAlice).locator(".chat-sender")).toHaveText(aliceName);

    // And back the other way: Bob opens Chat, sends, and both carry his line.
    await bob.click("#b-chat");
    await expect(bob.locator("#panel-chat-body")).toBeVisible();
    await sendChat(bob, fromBob);
    await h.poll(
      () => textWith(bob, fromBob).count(),
      (n) => n === 1,
      15_000,
      "bob: his own line came back",
    );
    await expect(lineWith(bob, fromBob).locator(".chat-sender")).toHaveText(bobName);
    await h.poll(
      () => textWith(alice, fromBob).count(),
      (n) => n === 1,
      15_000,
      "alice: bob's line arrived",
    );
    await expect(lineWith(alice, fromBob).locator(".chat-sender")).toHaveText(bobName);
  });

  test("an unread badge counts Chat while it is closed, and opening it spends the count", async () => {
    const { alice, bob } = fixture.pair;

    // The previous test left Bob's drawer open on Chat: close it, so the next
    // line lands as unread rather than being read on arrival.
    await bob.click("#b-chat");
    await expect(bob.locator("#panel-people")).toBeHidden();
    expect((await badge(bob)).hidden).toBe(true);

    const body = h.accountId("unread");
    await sendChat(alice, body);

    // The count is the room's fan-out arriving on a window that is not showing
    // the transcript.
    const shown = await h.poll(
      () => badge(bob),
      (b) => !b.hidden,
      15_000,
      "bob: the dock badge lit up",
    );
    expect(shown.text).toBe("1");

    // Opening Chat is reading it: the count is spent, and the line is there.
    await bob.click("#b-chat");
    await expect(bob.locator("#panel-chat-body")).toBeVisible();
    expect((await badge(bob)).hidden).toBe(true);
    await expect(textWith(bob, body)).toHaveText(body);
  });

  test("a chat body is rendered as literal text: no markup, no executing handler", async () => {
    const { alice, bob } = fixture.pair;
    const payload = '<img src=x onerror="window.__zrxss=1">';

    await sendChat(alice, payload);

    // The exact literal is the transcript text, on both windows.
    await h.poll(
      () => textWith(alice, payload).count(),
      (n) => n === 1,
      15_000,
      "alice: the payload came back as text",
    );
    await expect(textWith(alice, payload)).toHaveText(payload);
    await h.poll(
      () => textWith(bob, payload).count(),
      (n) => n === 1,
      15_000,
      "bob: the payload arrived as text",
    );

    // It did not become a node: no <img> was parsed out of the body, and no
    // attribute handler ran.
    const fact = await alice.evaluate(() => ({
      img: document.querySelector("#chat-list img") !== null,
      fire: (window as unknown as { __zrxss?: number }).__zrxss,
    }));
    expect(fact.img).toBe(false);
    expect(fact.fire).toBeUndefined();
  });

  test("raise hand presses the control, badges the tile, and flags the roster room-wide", async () => {
    const { alice, bob, aliceName } = fixture.pair;

    await alice.click("#b-hand");
    await expect(alice.locator("#b-hand")).toHaveAttribute("aria-pressed", "true");

    // Her own tile carries the hand badge (tile-local is this seat).
    await h.poll(
      () =>
        alice.evaluate(() => {
          const el = document.querySelector<HTMLElement>("#tile-local .tile-hand");
          return el !== null && !el.hidden;
        }),
      (ok) => ok,
      15_000,
      "alice: her tile shows a hand badge",
    );

    // The server fans the frame to the room: Bob's roster entry for her flags it.
    await h.poll(
      async () => (await h.roster(bob)) as RosterLive[],
      (ros) => ros.find((r) => r.name === aliceName)?.hand_raised === true,
      15_000,
      "bob: alice's roster row says hand raised",
    );

    // Lowering it clears every surface again.
    await alice.click("#b-hand");
    await expect(alice.locator("#b-hand")).toHaveAttribute("aria-pressed", "false");
    await h.poll(
      () =>
        alice.evaluate(() => {
          const el = document.querySelector<HTMLElement>("#tile-local .tile-hand");
          return el === null || el.hidden;
        }),
      (ok) => ok,
      15_000,
      "alice: her tile badge is gone",
    );
    await h.poll(
      async () => (await h.roster(bob)) as RosterLive[],
      (ros) => ros.find((r) => r.name === aliceName)?.hand_raised === false,
      15_000,
      "bob: alice's hand is down again",
    );
  });

  test("the active-speaker ring follows this seat's mic, and the room sees the flag", async () => {
    const { alice, bob, aliceName } = fixture.pair;

    // In the product the dock's own analyser drives this; the E2E seam calls the
    // same `onLocalSpeaking` the meter does, so the ring is exercised end to end
    // without a live microphone. It is never contradicted: the analyser only fires
    // on a state change, and its first verdict agrees.
    await alice.evaluate(() => window.__zr.speaking(true));

    // Her own tile takes the ring (`#tile-local` is this seat).
    await h.poll(
      () =>
        alice.evaluate(
          () => document.getElementById("tile-local")?.classList.contains("speaking") ?? false,
        ),
      (ok) => ok,
      15_000,
      "alice: her tile carries the speaking ring",
    );

    // The same call sends the `speaking` frame: the room's fan-out reaches Bob.
    await h.poll(
      async () => (await h.roster(bob)) as RosterLive[],
      (ros) => ros.find((r) => r.name === aliceName)?.speaking === true,
      15_000,
      "bob: alice's roster row says speaking",
    );
  });

  test("leave clears the transcript, the badge, the raised hand and the drawer", async () => {
    const { alice } = fixture.pair;

    // Put some state in the room to clear: a line, and a raised hand.
    await sendChat(alice, h.accountId("bye"));
    await alice.click("#b-hand");
    await expect(alice.locator("#b-hand")).toHaveAttribute("aria-pressed", "true");

    await alice.click("#b-leave");
    await expect(alice.locator("#dlg-leave")).toBeVisible();
    await alice.click("#b-leave-confirm");

    // Back at the lobby, with nothing of the meeting left in the room DOM: the
    // transcript holds no line, the badge and the hand are reset, and the
    // drawer is shut.
    await expect(alice.locator("#view-welcome")).toBeVisible();
    const cleared = await alice.evaluate(() => ({
      lines: document.querySelectorAll("#chat-list .chat-line").length,
      badgeHidden: (document.getElementById("chat-badge") as HTMLElement).hidden,
      panelHidden: (document.getElementById("panel-people") as HTMLElement).hidden,
    }));
    expect(cleared.lines).toBe(0);
    expect(cleared.badgeHidden).toBe(true);
    expect(cleared.panelHidden).toBe(true);
    await expect(alice.locator("#b-hand")).toHaveAttribute("aria-pressed", "false");
  });
});
