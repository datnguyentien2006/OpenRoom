// The status banner above the stage: connecting, reconnecting, capture errors,
// the socket closing. One element, one message at a time, a kind that colours
// it and a `role="status"` so a change is announced.

import { byId } from "../dom";
import { icon, type IconName } from "../icons";

export type BannerKind = "info" | "warn" | "danger";

const ICON: Record<BannerKind, IconName> = { info: "info", warn: "warn", danger: "warn" };

const BANNER = "room-banner";

export function setBanner(message: string | null, kind: BannerKind = "info"): void {
  const el = byId(BANNER);
  el.className = `banner ${kind}`;
  el.hidden = message === null;
  el.replaceChildren();
  if (message === null) return;
  el.append(icon(ICON[kind]), document.createTextNode(message));
}

export function clearBanner(): void {
  setBanner(null);
}
