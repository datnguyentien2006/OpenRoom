// The side panel (participants this pass, more later).
//
// One panel is open at a time; opening it is a layout change on `.room-body`
// (`with-panel`) so the stage reflows rather than being covered.

import { byId } from "../dom";

const PANEL = "panel-people";
const BODY = "room-body";
const TOGGLE = "b-people";

export function isPanelOpen(): boolean {
  return !byId(PANEL).hidden;
}

export function setPanelOpen(open: boolean): void {
  byId(PANEL).hidden = !open;
  byId(BODY).classList.toggle("with-panel", open);
  byId(TOGGLE).setAttribute("aria-pressed", String(open));
}

export function togglePanel(): boolean {
  const next = !isPanelOpen();
  setPanelOpen(next);
  return next;
}
