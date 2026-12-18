// Gate - file transfer (Phase 4C web parity): offers cross the room over the
// publisher data channels, a pull is unicast (a third tab in the same room
// receives no chunk frames), the receiver verifies the SHA-256 before saving,
// a mid-transfer cancel saves nothing, a departing sender withdraws its
// offers, and a late joiner rebuilds the catalog from the SFU's replay.
// No sleeps: every wait polls observable hook state (window.__or.files).
//
// The wire codec and the pure-TS SHA-256 are also checked without a server
// against Node's own crypto and the client-core sanitiser's exact cases.

import { test, expect, type Page, type Browser } from "@playwright/test";
import { createHash } from "node:crypto";
import * as h from "./helpers";
import { isDangerousExtension, sanitizeFilename, sha256Hex, sha256SelfCheck } from "../src/files";

type Ctx = { pair: h.Pair; close: () => Promise<void> };

let fixture: Ctx;

/** Deterministic pseudo-random bytes for one offer. */
const pattern = (n: number, seed = 0): number[] =>
  Array.from({ length: n }, (_, i) => (i * 37 + seed * 11) & 0xff);

/** The expected digest from an implementation the page does not share. */
const digestOf = (bytes: number[]): string =>
  createHash("sha256").update(Buffer.from(bytes)).digest("hex");

/** Offer from `sender` and wait until `receiver`'s catalog holds it. */
async function offerAndWait(
  sender: Page,
  receiver: Page,
  name: string,
  bytes: number[],
): Promise<h.FileOffer> {
  const sha = await h.filesOffer(sender, name, bytes);
  expect(sha, `offer ${name} was refused`).toHaveLength(64);
  const seen = await h.poll(
    () => h.filesOffers(receiver),
    (list) => list.some((offer) => offer.name === name),
    15_000,
    `receiver: offer ${name}`,
  );
  return seen.find((offer) => offer.name === name) as h.FileOffer;
}

/** Join one more tab to the same room (a third observer). */
async function joinExtra(browser: Browser, room: string): Promise<{ page: Page; close: () => Promise<void> }> {
  const ctx = await browser.newContext();
  const page = await ctx.newPage();
  await h.signIn(page, h.accountId("e2ef"));
  await h.joinRoom(page, room);
  return { page, close: () => ctx.close() };
}

test.describe("file helpers", () => {
  test("the filename sanitiser mirrors the client-core rules", () => {
    expect(sanitizeFilename("../../etc/passwd")).toBe("passwd");
    expect(sanitizeFilename("C:\\Windows\\System32\\cmd.exe")).toBe("cmd.exe");
    expect(sanitizeFilename("\\\\server\\share\\a.txt")).toBe("a.txt");
    expect(sanitizeFilename("C:relative.txt")).toBe("relative.txt");
    expect(sanitizeFilename("CON.txt")).toBe("_CON.txt");
    expect(sanitizeFilename("nul")).toBe("_nul");
    expect(sanitizeFilename("LPT9.pdf")).toBe("_LPT9.pdf");
    expect(sanitizeFilename("Com1.tar.gz")).toBe("_Com1.tar.gz");
    expect(sanitizeFilename("console.txt")).toBe("console.txt");
    expect(sanitizeFilename("evil.exe...   ")).toBe("evil.exe");
    expect(sanitizeFilename('re<po>rt:"|?*.pdf')).toBe("report.pdf");
    expect(sanitizeFilename("   ")).toBe("unnamed_file");
    expect(sanitizeFilename("..")).toBe("unnamed_file");
    expect(sanitizeFilename("///")).toBe("unnamed_file");
    expect(sanitizeFilename("C:")).toBe("unnamed_file");
    const long = sanitizeFilename("báo cáo họp nhóm ".repeat(30) + ".pdf");
    expect(new TextEncoder().encode(long).length).toBeLessThanOrEqual(120);
    expect(long.endsWith(".pdf")).toBe(true);
    expect(long.startsWith("báo")).toBe(true);
    for (const name of ["a.exe", "A.EXE", "setup.PS1", "x.bat", "y.lnk"]) {
      expect(isDangerousExtension(name), name).toBe(true);
    }
    for (const name of ["a.pdf", "a.txt", "noextension", "archive.tar.gz", ".bashrc"]) {
      expect(isDangerousExtension(name), name).toBe(false);
    }
  });

  test("SHA-256 matches the standard vectors and Node's crypto", () => {
    expect(sha256SelfCheck()).toBe(true);
    for (const length of [0, 1, 55, 56, 57, 63, 64, 65, 127, 128, 129, 1000, 32768, 32769]) {
      const bytes = new Uint8Array(pattern(length, length & 0xff));
      expect(sha256Hex(bytes), `length ${length}`).toBe(
        createHash("sha256").update(bytes).digest("hex"),
      );
    }
  });
});

test.describe.serial("file transfer", () => {
  test.beforeAll(async ({ browser }) => {
    const pair = await h.twoPersonRoom(browser);
    fixture = { pair, close: pair.close };
    // The cards live in the chat panel: open it on both pages.
    await pair.alice.click("#b-chat");
    await pair.bob.click("#b-chat");
  });

  test.afterAll(async () => {
    await fixture?.close();
  });

  test("an offer appears on the receiver as a card, with the dangerous badge only for .ps1", async () => {
    const { alice, bob } = fixture.pair;
    const script = await offerAndWait(alice, bob, "script.ps1", pattern(4096, 1));
    const notes = await offerAndWait(alice, bob, "notes.txt", pattern(2048, 2));

    const scriptCard = bob.locator(`.file-card[data-file-id="${script.fileId}"]`);
    await expect(scriptCard).toBeVisible();
    await expect(scriptCard.locator(".file-danger")).toBeVisible();

    const notesCard = bob.locator(`.file-card[data-file-id="${notes.fileId}"]`);
    await expect(notesCard).toBeVisible();
    await expect(notesCard.locator(".file-danger")).toHaveCount(0);

    // The sender sees its own offer, with the withdraw action instead of a pull.
    const mine = alice.locator(`.file-card[data-file-id="${script.fileId}"]`);
    await expect(mine.locator(".file-withdraw")).toBeVisible();
    await expect(mine.locator(".file-download")).toHaveCount(0);
  });

  test("a pull is unicast: the receiver completes while a third tab gets zero chunks", async ({ browser }) => {
    const { alice, bob, room } = fixture.pair;
    const extra = await joinExtra(browser, room);
    try {
      const bytes = pattern(300_000, 3);
      const file = await offerAndWait(alice, bob, "unicast.bin", bytes);
      // The observer holds the same catalog entry (the offer is room-wide) ...
      await h.poll(
        () => h.filesOffers(extra.page),
        (list) => list.some((offer) => offer.fileId === file.fileId),
        15_000,
        "third tab: offer in catalog",
      );
      const before = await h.filesObservedChunks(extra.page);
      expect(before).toBe(0);
      // ... but chunks go only to the registered receiver.
      const digest = await h.filesDownload(bob, file.fileId);
      expect(digest).toBe(digestOf(bytes));
      expect(await h.filesObservedChunks(extra.page)).toBe(before);
      expect(await h.filesObservedChunks(bob)).toBeGreaterThan(0);
    } finally {
      await extra.close();
    }
  });

  test("a completed download reports the verified SHA-256 equal to the source", async () => {
    const { alice, bob } = fixture.pair;
    const bytes = pattern(70_000, 4);
    const file = await offerAndWait(alice, bob, "verified.bin", bytes);
    expect(await h.filesChunkCount(bob, file.fileId)).toBe(Math.ceil(bytes.length / 32768));
    const digest = await h.filesDownload(bob, file.fileId);
    expect(digest).toBe(digestOf(bytes));
    expect(digest).toBe(await h.filesSha256Hex(alice, bytes));
    await h.poll(
      () => h.filesOffers(bob),
      (list) => list.some((offer) => offer.fileId === file.fileId && offer.status === "saved"),
      15_000,
      "receiver: saved",
    );
  });

  test("cancelling mid-transfer saves nothing and marks the transfer cancelled", async () => {
    const { alice, bob } = fixture.pair;
    const bytes = pattern(1 * 1024 * 1024, 5);
    const file = await offerAndWait(alice, bob, "cancel.bin", bytes);
    await h.filesStartDownload(bob, file.fileId);
    const mid = await h.poll(
      () => h.filesOffers(bob),
      (list) => {
        const offer = list.find((item) => item.fileId === file.fileId);
        // A running transfer is cancellable; once it is saved the race is lost.
        return offer?.status === "downloading" && offer.transferId !== null;
      },
      15_000,
      "receiver: transfer in flight",
    );
    const transferId = mid.find((offer) => offer.fileId === file.fileId)?.transferId ?? "";
    expect(transferId, "a transfer id to cancel").not.toBe("");
    await h.filesCancel(bob, transferId);
    await h.poll(
      () => h.filesOffers(bob),
      (list) => list.some((offer) => offer.fileId === file.fileId && offer.status === "cancelled"),
      5_000,
      "receiver: cancelled",
    );
    // The verified-download path never ran: no saved status, no digest.
    const after = (await h.filesOffers(bob)).find((offer) => offer.fileId === file.fileId);
    expect(after?.status).toBe("cancelled");
  });

  test("a sender leaving withdraws its offers on the receivers", async ({ browser }) => {
    const pair = await h.twoPersonRoom(browser);
    try {
      const file = await offerAndWait(pair.alice, pair.bob, "leaving.txt", pattern(1024, 6));
      await pair.alice.close();
      await h.poll(
        () => h.filesOffers(pair.bob),
        (list) => list.some((offer) => offer.fileId === file.fileId && offer.status === "withdrawn"),
        20_000,
        "receiver: withdrawn after the sender left",
      );
      const card = pair.bob.locator(`.file-card[data-file-id="${file.fileId}"]`);
      await expect(card.locator(".file-status")).toHaveText("Sender left");
    } finally {
      await pair.close();
    }
  });

  test("a late joiner rebuilds the offer catalog via resync", async ({ browser }) => {
    // Bob offers here: Alice already spent her five-offer burst in the tests
    // above (the SFU's per-peer limiter is 5 per 10 s).
    const { bob } = fixture.pair;
    const file = await offerAndWait(bob, bob, "late.txt", pattern(1500, 7));
    const late = await joinExtra(browser, fixture.pair.room);
    try {
      await h.poll(
        () => h.filesOffers(late.page),
        (list) => list.some((offer) => offer.fileId === file.fileId && offer.name === "late.txt"),
        15_000,
        "late joiner: catalog rebuilt",
      );
      await expect(late.page.locator(`.file-card[data-file-id="${file.fileId}"]`)).toHaveCount(1);
    } finally {
      await late.close();
    }
  });
});
