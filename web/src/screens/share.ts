// Share: what the host sees the moment their room exists.
//
// The room ID is the host's, so it is shown exactly as stored — copied, never
// retyped. The invitation link carries the ID and passcode percent-encoded in
// the URL *fragment*: browsers do not send a fragment to a server, so the
// passcode stays out of request logs and proxy history while a QR scan still
// fills both fields. The QR is drawn locally from that same link.

import { byId, setError, setText } from "../dom";
import { t } from "../i18n";
import { drawQr, downloadQr } from "../qr";
import { credentialFor } from "../session";

export type ShareDeps = {
  /** Enter the meeting: mint nothing, the host already holds a credential. */
  onEnter: () => void;
  /** Leave the share screen without entering; the room stays live. */
  onDone: () => void;
};

let link = "";
let current: { room: string; passcode: string } | null = null;

/** The room whose share screen is showing (the meeting's entry point). */
export function currentShare(): { room: string; passcode: string } | null {
  return current;
}

export function initShare(deps: ShareDeps): void {
  byId("b-copy-room").addEventListener("click", () => void copy(byId("share-room").textContent ?? ""));
  byId("b-copy-pass").addEventListener("click", () => void copy(byId("share-pass").textContent ?? ""));
  byId("b-copy-link").addEventListener("click", () => void copy(link));
  byId("b-qr-download").addEventListener("click", () => {
    const canvas = byId<HTMLCanvasElement>("share-qr");
    const room = byId("share-room").textContent ?? "room";
    downloadQr(canvas, `invite-${room.replace(/[^\w.-]+/g, "_")}.png`);
  });
  byId("b-qr-print").addEventListener("click", () => window.print());
  byId("b-enter").addEventListener("click", () => deps.onEnter());
  byId("b-share-back").addEventListener("click", () => deps.onDone());
}

/** Build the link for a room. The passcode goes in the fragment, never the path. */
export function inviteLink(room: string, passcode: string): string {
  const params = new URLSearchParams({ join: room });
  if (passcode) params.set("passcode", passcode);
  return `${location.origin}${location.pathname}#${params.toString()}`;
}

/** Show the room that was just created: credentials, link and QR. */
export function openShare(room: string, passcode: string): void {
  const held = credentialFor(room);
  current = { room, passcode };
  setError("share-error", null);
  setText("share-room", room);
  setText("share-pass", passcode);
  byId("pass-block").hidden = passcode === "";
  link = inviteLink(room, passcode);
  setText("share-link", link);
  setText("share-host", held?.display_name ?? "");
  drawQr(byId<HTMLCanvasElement>("share-qr"), link);
}

async function copy(text: string): Promise<void> {
  if (!text) return;
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    // Clipboard access can be denied (insecure context, no permission). The
    // value is on screen and selectable, so say so rather than pretend.
    setError("share-error", t("share.copyDenied"));
  }
}