// Share: what the host sees the moment their room exists.
//
// The room ID is the host's, so it is shown exactly as stored — copied, never
// retyped. The invitation link carries the ID and passcode percent-encoded in
// the URL *fragment*: browsers do not send a fragment to a server, so the
// passcode stays out of request logs and proxy history while a QR scan still
// fills both fields. The QR is drawn locally from that same link.
//
// Two warnings belong on this screen, both about handing the room out: anyone
// who sees the code can join, and a link built on a loopback origin opens here
// and nowhere else.

import { byId, setError, setText } from "../dom";
import { t } from "../i18n";
import { drawQr, downloadQr } from "../qr";
import { credentialFor } from "../session";
import { copyText, selectText } from "../clipboard";
import { isLocalOnlyHost } from "../net-info";
import { buildInviteLink } from "../invite-link";
import { getPublicBaseUrl } from "../api";

export type ShareDeps = {
  /** Enter the meeting: mint nothing, the host already holds a credential. */
  onEnter: () => void;
  /** Leave the share screen without entering; the room stays live. */
  onDone: () => void;
};

/** What a masked passcode shows instead of its value. Fixed width, so it does
 *  not leak the real passcode's length. */
const MASK = "\u2022".repeat(8);

let link = "";
let current: { room: string; passcode: string } | null = null;
let revealed = false;

/** The room whose share screen is showing (the meeting's entry point). */
export function currentShare(): { room: string; passcode: string } | null {
  return current;
}

export function initShare(deps: ShareDeps): void {
  byId("b-copy-room").addEventListener("click", () => void copy(current?.room ?? "", byId("share-room")));
  byId("b-copy-pass").addEventListener("click", () => void copy(current?.passcode ?? "", byId("share-pass")));
  byId("b-copy-link").addEventListener("click", () => void copy(link, byId("share-link")));
  byId("b-pass-show").addEventListener("click", () => {
    revealed = !revealed;
    paintPass();
  });
  byId("b-qr-download").addEventListener("click", () => {
    const canvas = byId<HTMLCanvasElement>("share-qr");
    const room = byId("share-room").textContent ?? "room";
    downloadQr(canvas, `invite-${room.replace(/[^\w.-]+/g, "_")}.png`);
  });
  byId("b-qr-print").addEventListener("click", () => window.print());
  byId("b-enter").addEventListener("click", () => deps.onEnter());
  byId("b-share-back").addEventListener("click", () => deps.onDone());
  document.addEventListener("zr:lang", paintPass);
}

/** Build the link for a room. The passcode goes in the fragment, never the path.
 *  `base` defaults to the deployment's public page URL (a LAN address a phone
 *  can reach) and falls back to this page's own origin. */
export function inviteLink(room: string, passcode: string, base?: string): string {
  return buildInviteLink(room, passcode, base ?? getPublicBaseUrl() ?? `${location.origin}${location.pathname}`);
}

/** The host a link points at, for the "other devices cannot open this" warning. */
function linkHost(link: string): string {
  try {
    return new URL(link).hostname;
  } catch {
    return location.hostname;
  }
}

/** Show the room that was just created: credentials, link and QR. */
export function openShare(room: string, passcode: string): void {
  const held = credentialFor(room);
  current = { room, passcode };
  // Every fresh visit starts masked: a passcode left revealed from the last
  // room would put this one's secret on screen unasked.
  revealed = false;
  setError("share-error", null);
  setText("share-room", room);
  byId("pass-block").hidden = passcode === "";
  link = inviteLink(room, passcode);
  setText("share-link", link);
  setText("share-host", held?.display_name ?? "");
  paintPass();
  byId("share-unreachable").hidden = !isLocalOnlyHost(linkHost(link));
  drawQr(byId<HTMLCanvasElement>("share-qr"), link);
}

/** Mask or reveal the passcode, and keep the reveal control's label honest. */
function paintPass(): void {
  const passcode = current?.passcode ?? "";
  setText("share-pass", revealed ? passcode : MASK);
  const button = byId("b-pass-show");
  button.textContent = t(revealed ? "share.hidePass" : "share.showPass");
  button.setAttribute("aria-pressed", revealed ? "true" : "false");
}

async function copy(text: string, source: HTMLElement): Promise<void> {
  if (!text) return;
  setError("share-error", null);
  const outcome = await copyText(text);
  if (outcome !== "manual") return;
  // No clipboard at all: put the real value on screen and select it, so a
  // manual copy is one keystroke. The passcode has to be revealed to be read.
  if (source.id === "share-pass" && !revealed) {
    revealed = true;
    paintPass();
  }
  selectText(source);
  setError("share-error", t("share.copyDenied"));
}
