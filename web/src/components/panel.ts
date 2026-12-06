// The side panel (participants this pass, more later).
//
// One panel is open at a time; opening it is a layout change on `.room-body`
// (`with-panel`) so the stage reflows rather than being covered.

import { byId } from "../dom";

const PANEL = "panel-people";
const BODY = "room-body";

export function isPanelOpen(): boolean {
  return !byId(PANEL).hidden;
}

// Visibility only: the dock's two panel toggles carry their own pressed state,
// painted by the room from the drawer's active face (`paintPanelButtons`).
export function setPanelOpen(open: boolean): void {
  byId(PANEL).hidden = !open;
  byId(BODY).classList.toggle("with-panel", open);
}
