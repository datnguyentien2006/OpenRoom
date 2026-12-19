// Gate - breakout rooms (web): the binary codec and the transition barrier are
// checked without a server, then a live three-tab meeting drives the whole
// product path - host opens two rooms, two guests land in different rooms,
// chat/reactions stay inside a room, a broadcast reaches both, a help request
// reaches the host, the host hops into Room 2, and Close All brings everyone
// back to Main with the three publisher data channels open and none on the
// subscriber.
//
// Every live verdict is a fact the page reports through `window.__or.breakout`
// (or a DOM state the server's fan-out produced), never "the click did not
// throw".

import { test, expect, type BrowserContext, type Page } from "@playwright/test";
import * as h from "./helpers";
import {
  HelpQueue,
  MAX_ANTI_HERD_JITTER_MS,
  MAX_HELP_QUEUE,
  TransitionBarrier,
  countdownTone,
  decodeBreakoutMessage,
  formatMmSs,
  toastAlive,
  type TransitionTarget,
} from "../src/breakout";

/* -- frame builders (little-endian, the proto's layout) --------------------- */

const u16 = (n: number): number[] => [n & 0xff, (n >> 8) & 0xff];
const u32 = (n: number): number[] => [n & 0xff, (n >>> 8) & 0xff, (n >>> 16) & 0xff, (n >>> 24) & 0xff];
const u64 = (n: bigint): number[] => {
  const out: number[] = [];
  for (let i = 0n; i < 8n; i++) out.push(Number((n >> (8n * i)) & 0xffn));
  return out;
};
const text = (s: string): number[] => {
  const bytes = [...new TextEncoder().encode(s)];
  return [...u16(bytes.length), ...bytes];
};
const frame = (opcode: number, body: number[]): Uint8Array => Uint8Array.from([1, opcode, ...body]);

/** Two rooms, as the state notice carries them. */
const roomsBody = (): number[] => [2, 1, 7, ...text("Nhóm 1"), 2, 0, ...text("")];

const stateNoticeBody = (over: { phase?: number; roomCount?: number; firstIndex?: number } = {}): number[] => [
  ...u32(9),
  ...u64(42n),
  over.phase ?? 2,
  1,
  ...u32(123),
  ...u16(30),
  over.roomCount ?? 2,
  over.firstIndex ?? 1,
  7,
  ...text("Nhóm 1"),
  2,
  0,
  ...text(""),
];

const announcementBody = (s: string): number[] => [...u32(9), ...u32(3), ...u64(0x0102030405060708n), ...text(s)];
const helpBody = (roomIndex: number, name: string): number[] => [...u32(9), roomIndex, ...u64(77n), ...text(name)];
const moveBody = (reason: number): number[] => [...u32(9), ...u64(43n), 0, reason];
const extendedBody = (added: number): number[] => [...u32(9), ...u64(44n), ...u32(added), ...u32(900)];

function expectError(label: string, bytes: Uint8Array, error: string): void {
  const result = decodeBreakoutMessage(label, bytes);
  expect(result.ok, `expected ${error}, got ${result.ok ? "ok" : result.error}`).toBe(false);
  if (!result.ok) expect(result.error).toBe(error);
}

test.describe("breakout codec and barrier", () => {
  test("a well-formed state notice decodes field by field", () => {
    const decoded = decodeBreakoutMessage("or-rel", frame(0x50, stateNoticeBody()));
    expect(decoded.ok).toBe(true);
    if (!decoded.ok || decoded.msg.type !== "stateNotice") return;
    expect(decoded.msg.sessionId).toBe(9);
    expect(decoded.msg.revision).toBe(42n);
    expect(decoded.msg.phase).toBe("closing");
    expect(decoded.msg.allowSelfSelect).toBe(true);
    expect(decoded.msg.remainingSecs).toBe(123);
    expect(decoded.msg.countdownSecs).toBe(30);
    expect(decoded.msg.rooms).toEqual([
      { index: 1, memberCount: 7, title: "Nhóm 1" },
      { index: 2, memberCount: 0, title: "" },
    ]);
  });

  test("the other four opcodes decode", () => {
    const ann = decodeBreakoutMessage("or-rel", frame(0x51, announcementBody("check-in")));
    expect(ann.ok && ann.msg.type === "announcement" && ann.msg.text === "check-in").toBe(true);
    const help = decodeBreakoutMessage("or-rel", frame(0x52, helpBody(2, "An")));
    expect(help.ok && help.msg.type === "helpRequest" && help.msg.roomIndex === 2).toBe(true);
    const move = decodeBreakoutMessage("or-rel", frame(0x53, moveBody(6)));
    expect(move.ok && move.msg.type === "moveNotice" && move.msg.reason === "host_hop").toBe(true);
    const ext = decodeBreakoutMessage("or-rel", frame(0x54, extendedBody(300)));
    expect(ext.ok && ext.msg.type === "timeExtended" && ext.msg.newRemainingSecs === 900).toBe(true);
  });

  test("header, channel and opcode are refused in the Rust order", () => {
    expectError("or-rel", Uint8Array.from([]), "TooShort");
    expectError("or-rel", Uint8Array.from([1]), "TooShort");
    expectError("or-rel", Uint8Array.from([2, 0x50]), "BadVersion");
    expectError("or-rel", Uint8Array.from([1, 0x5f]), "UnknownOpcode");
    expectError("or-rel", Uint8Array.from([1, 0x40]), "UnknownOpcode");
    expectError("or-rt", frame(0x50, stateNoticeBody()), "WrongChannel");
    expectError("or-files", frame(0x51, announcementBody("ok")), "WrongChannel");
  });

  test("lengths, enums, indexes, text and UTF-8 are refused exactly", () => {
    const notice = frame(0x50, stateNoticeBody());
    expectError("or-rel", notice.slice(0, notice.length - 2), "BadLength");
    expectError("or-rel", Uint8Array.from([...notice, 0]), "BadLength");
    expectError("or-rel", frame(0x50, stateNoticeBody({ phase: 3 })), "BadPhase");
    expectError("or-rel", frame(0x50, stateNoticeBody({ roomCount: 1 })), "BadRoomCount");
    expectError("or-rel", frame(0x50, stateNoticeBody({ roomCount: 11 })), "BadRoomCount");
    expectError("or-rel", frame(0x50, stateNoticeBody({ firstIndex: 2 })), "BadRoomIndex");
    expectError("or-rel", frame(0x52, helpBody(0, "A")), "BadRoomIndex");
    expectError("or-rel", frame(0x52, helpBody(11, "A")), "BadRoomIndex");
    expectError("or-rel", frame(0x53, moveBody(7)), "BadMoveReason");
    expectError("or-rel", frame(0x53, moveBody(0)), "BadMoveReason");
    expectError("or-rel", frame(0x54, extendedBody(0)), "BadLength");
    expectError("or-rel", frame(0x51, announcementBody("")), "BadText");
    expectError("or-rel", frame(0x51, announcementBody("line\nbreak")), "BadText");
    expectError("or-rel", frame(0x52, helpBody(1, "esc\u001b[31m")), "BadText");
    expectError("or-rel", frame(0x51, announcementBody("x".repeat(301))), "BadText");
    // A one-byte text field holding 0xff is not UTF-8.
    expectError("or-rel", frame(0x51, [...u32(1), ...u32(1), ...u64(1n), 1, 0, 0xff]), "BadUtf8");
    // An empty title is allowed; the state notice above already proves it.
  });

  test("adversarial bytes never throw", () => {
    let state = 0x12345678;
    for (let i = 0; i < 500; i++) {
      state = (state * 1103515245 + 12345) >>> 0;
      const len = state % 96;
      const bytes: number[] = [1, 0x50];
      for (let j = 0; j < len; j++) {
        state = (state * 1103515245 + 12345) >>> 0;
        bytes.push((state >>> 16) & 0xff);
      }
      const result = decodeBreakoutMessage("or-rel", Uint8Array.from(bytes));
      expect(typeof result.ok).toBe("boolean");
    }
  });

  test("the barrier waits for all three teardown facts plus the jitter", () => {
    const target = (rev: number): TransitionTarget => ({
      sessionId: 4,
      revision: rev,
      roomIndex: 2,
      roomId: "main--b4-2",
      parentRoomId: "main",
      transitionToken: "0123456789abcdef0123456789abcdef",
      reason: "assigned",
    });
    const barrier = new TransitionBarrier();
    expect(barrier.beginTransition(target(1), 50)).toBe(true);
    expect(barrier.tick(100)).toBeNull();
    barrier.markMediaStopped();
    expect(barrier.tick(100)).toBeNull();
    barrier.markFilesCleaned();
    expect(barrier.tick(100)).toBeNull();
    // Overlay still open: ticking far in the future changes nothing.
    expect(barrier.tick(10_000)).toBeNull();
    barrier.markOverlayClosed();
    // All facts true: enter the jitter wait, no connect yet.
    expect(barrier.tick(10_000)).toBeNull();
    const waiting = barrier.phase();
    expect(waiting.name).toBe("waitingJitter");
    if (waiting.name === "waitingJitter") expect(waiting.connectAtMs).toBe(10_050);
    expect(barrier.tick(10_049)).toBeNull();
    expect(barrier.tick(10_050)).toEqual({ kind: "connectTarget", target: target(1) });
    expect(barrier.onTargetJoined()).toBe(true);

    // Duplicate and stale revisions never start a second transition.
    expect(barrier.beginTransition(target(1), 0)).toBe(false);
    expect(barrier.beginTransition(target(2), 0)).toBe(true);
    expect(barrier.onTargetFailed("410 room ended")).toEqual({
      kind: "fallbackToMain",
      roomId: "main",
      error: "410 room ended",
    });
    expect(barrier.onTargetFailed("again")).toBeNull();
  });

  test("jitter is clamped to the shared ceiling", () => {
    const barrier = new TransitionBarrier();
    const target: TransitionTarget = {
      sessionId: 1,
      revision: 1,
      roomIndex: 1,
      roomId: "r--b1-1",
      parentRoomId: "r",
      transitionToken: "tok",
      reason: "host_moved",
    };
    expect(barrier.beginTransition(target, 99_999)).toBe(true);
    barrier.markMediaStopped();
    barrier.markFilesCleaned();
    barrier.markOverlayClosed();
    expect(barrier.tick(0)).toBeNull();
    const waiting = barrier.phase();
    expect(waiting.name).toBe("waitingJitter");
    if (waiting.name === "waitingJitter") {
      expect(waiting.connectAtMs).toBe(MAX_ANTI_HERD_JITTER_MS);
    }
  });

  test("formatters, countdown tones and the help queue are pure and capped", () => {
    expect(formatMmSs(0)).toBe("00:00");
    expect(formatMmSs(65)).toBe("01:05");
    expect(formatMmSs(6_000)).toBe("100:00");
    expect(countdownTone(false, 3)).toBe("normal");
    expect(countdownTone(true, 30)).toBe("normal");
    expect(countdownTone(true, 8)).toBe("amber");
    expect(countdownTone(true, 4)).toBe("danger");
    expect(toastAlive(1_000, 8_999)).toBe(true);
    expect(toastAlive(1_000, 9_000)).toBe(false);

    const queue = new HelpQueue();
    for (let roomIndex = 1; roomIndex <= 12; roomIndex++) {
      queue.push({
        sessionId: 1,
        roomIndex,
        requesterId: roomIndex,
        requesterName: `p${roomIndex}`,
        receivedAtMs: roomIndex,
      });
    }
    expect(queue.len()).toBe(MAX_HELP_QUEUE);
    expect(queue.all().some((alert) => alert.roomIndex <= 2)).toBe(false);
    queue.push({
      sessionId: 1,
      roomIndex: 5,
      requesterId: 5,
      requesterName: "p5",
      receivedAtMs: 99,
    });
    expect(queue.len()).toBe(MAX_HELP_QUEUE);
    expect(queue.all().filter((alert) => alert.roomIndex === 5)).toHaveLength(1);
    expect(queue.all().find((alert) => alert.roomIndex === 5)?.receivedAtMs).toBe(99);
    queue.dismissRoom(5);
    expect(queue.all().some((alert) => alert.roomIndex === 5)).toBe(false);
    queue.clear();
    expect(queue.isEmpty()).toBe(true);
  });
});

/* -- live three-tab meeting -------------------------------------------------- */

type Live = {
  contexts: BrowserContext[];
  host: Page;
  guestA: Page;
  guestB: Page;
  room: string;
  hostName: string;
  aName: string;
  bName: string;
};

/** Wait until this page reports it is seated in breakout room `index`. */
async function waitRoomIndex(page: Page, index: number): Promise<void> {
  await h.poll(
    () => h.breakoutState(page),
    (state) => state.roomIndex === index && !state.transitioning,
    45_000,
    `room index ${index}`,
  );
}

/** Open the breakout manager unless it is already open (the dock toggles). */
async function ensureBreakoutPanel(page: Page): Promise<void> {
  if (!(await page.locator("#dlg-breakout").isVisible())) await page.click("#b-breakout");
  await expect(page.locator("#dlg-breakout")).toBeVisible();
}

test.describe.serial("breakout rooms live", () => {
  let f: Live;

  test.beforeAll(async ({ browser }) => {
    const contexts = await Promise.all([
      browser.newContext(),
      browser.newContext(),
      browser.newContext(),
    ]);
    for (const context of contexts) await context.grantPermissions(["camera", "microphone"]);
    const [host, guestA, guestB] = await Promise.all(contexts.map((context) => context.newPage()));
    if (!host || !guestA || !guestB) throw new Error("three pages");
    const hostName = h.accountId("e2ehost");
    const aName = h.accountId("e2ea");
    const bName = h.accountId("e2eb");
    await h.signIn(host, hostName);
    const room = await h.createRoom(host);
    await h.signIn(guestA, aName);
    await h.joinRoom(guestA, room);
    await h.signIn(guestB, bName);
    await h.joinRoom(guestB, room);
    // The host's roster is the proof both guests are seated before the
    // assignment list is read.
    await h.pidOf(host, aName);
    await h.pidOf(host, bName);
    f = { contexts, host, guestA, guestB, room, hostName, aName, bName };
  });

  test.afterAll(async () => {
    for (const context of f?.contexts ?? []) await context.close();
  });

  test("the host opens two rooms and the guests land in Room 1 and Room 2", async () => {
    await ensureBreakoutPanel(f.host);
    await expect(f.host.locator("#breakout-setup")).toBeVisible();
    await f.host.fill("#b-room-count", "2");
    await f.host.dispatchEvent("#b-room-count", "change");
    await f.host.selectOption("#b-mode", "manual");
    await expect(f.host.locator("#b-assignments")).toBeVisible();

    const rowA = f.host.locator(
      `#b-assignments .breakout-assign-row[data-name="${f.aName}"] select`,
    );
    const rowB = f.host.locator(
      `#b-assignments .breakout-assign-row[data-name="${f.bName}"] select`,
    );
    await expect(rowA).toHaveCount(1);
    await expect(rowB).toHaveCount(1);
    await rowA.selectOption("1");
    await rowB.selectOption("2");
    await f.host.click("#b-breakout-open");

    await waitRoomIndex(f.guestA, 1);
    await waitRoomIndex(f.guestB, 2);
    const a = await h.breakoutState(f.guestA);
    const b = await h.breakoutState(f.guestB);
    expect(a.roomId).not.toBe(f.room);
    expect(b.roomId).not.toBe(f.room);
    expect(a.roomId).not.toBe(b.roomId);
    // The host stayed in Main and sees the live tree.
    const host = await h.breakoutState(f.host);
    expect(host.roomIndex).toBe(0);
    expect(host.isHost).toBe(true);
    await expect(f.host.locator("#b-room-list li")).toHaveCount(2);
  });

  test("chat and reactions in Room 1 never appear in Room 2", async () => {
    // The host visits Room 1 so the reaction has a receiver that proves it
    // crossed the wire (a sender is not echoed its own broadcast).
    await ensureBreakoutPanel(f.host);
    await f.host.click('#b-room-list [data-join-room="1"]');
    await waitRoomIndex(f.host, 1);

    const line = h.accountId("bchat");
    // The chat composer lives in the side drawer: open it first on the sender
    // and on both readers (a hidden list would make the negative assertion
    // meaningless).
    await f.guestA.click("#b-chat");
    await f.host.click("#b-chat");
    await f.guestB.click("#b-chat");
    await f.guestA.fill("#chat-input", line);
    await f.guestA.press("#chat-input", "Enter");
    await h.poll(
      () => f.host.locator("#chat-list").innerText(),
      (transcript) => transcript.includes(line),
      15_000,
      "room 1: host received the chat line",
    );
    // A negative cannot be polled: give the (impossible) delivery a bounded
    // moment, then prove the other room never saw it.
    await f.guestB.waitForTimeout(1_500);
    await expect(f.guestB.locator("#chat-list")).not.toContainText(line);

    const beforeHost = (await h.reactions(f.host)).length;
    const beforeB = (await h.reactions(f.guestB)).length;
    await f.guestA.click("#b-reaction");
    await f.guestA.click('.reaction-btn[data-reaction="1"]');
    await h.poll(
      () => h.reactions(f.host),
      (list) => list.length > beforeHost,
      15_000,
      "room 1: host accepted the reaction",
    );
    await f.guestB.waitForTimeout(1_500);
    expect((await h.reactions(f.guestB)).length).toBe(beforeB);

    // Back to Main: the host's later hop is into Room 2.
    await f.host.click("#b-breakout-return");
    await waitRoomIndex(f.host, 0);
  });

  test("a host broadcast reaches both rooms and the toast expires", async () => {
    await ensureBreakoutPanel(f.host);
    const text = h.accountId("bcast");
    await f.host.fill("#b-announce-input", text);
    await f.host.click("#b-announce-send");
    await expect(f.guestA.locator("#breakout-toast-text")).toHaveText(text);
    await expect(f.guestB.locator("#breakout-toast-text")).toHaveText(text);
    // The close button dismisses one copy at once...
    await f.guestA.click("#b-breakout-toast-close");
    await expect(f.guestA.locator("#breakout-toast")).toBeHidden();
    // ...and the 8 s TTL is a product rule, checked once on the other page.
    await expect(f.guestB.locator("#breakout-toast")).toBeHidden({ timeout: 12_000 });
  });

  test("Ask for Help alerts the host, who hops into Room 2", async () => {
    await f.guestA.click("#b-breakout-help");
    await h.poll(
      () => h.breakoutHelpQueue(f.host),
      (queue) => queue.some((alert) => alert.roomIndex === 1),
      15_000,
      "host: help alert from room 1",
    );
    // The button mirrors the server's per-room cooldown.
    await expect(f.guestA.locator("#b-breakout-help")).toBeDisabled();

    await ensureBreakoutPanel(f.host);
    await f.host.click('#b-room-list [data-join-room="2"]');
    await waitRoomIndex(f.host, 2);
    const host = await h.breakoutState(f.host);
    expect(host.roomIndex).toBe(2);
    expect(host.isHost).toBe(true);
  });

  test("Close All returns everyone to Main with 3 publisher channels and 0 subscriber", async () => {
    await ensureBreakoutPanel(f.host);
    await f.host.fill("#b-close-countdown", "2");
    await f.host.click("#b-close-all");

    for (const page of [f.host, f.guestA, f.guestB]) await waitRoomIndex(page, 0);

    for (const page of [f.host, f.guestA, f.guestB]) {
      const channels = await h.poll(
        () => h.chanState(page),
        (state) =>
          state.sub === 0 &&
          state.pub.filter((channel) => channel.readyState === "open").length === 3,
        45_000,
        "three publisher data channels open, none on the subscriber",
      );
      expect(channels.pub.map((channel) => channel.label).sort()).toEqual([
        "or-files",
        "or-rel",
        "or-rt",
      ]);
    }
  });
});
