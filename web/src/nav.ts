// Screen switching: exactly one `.view` is visible, focus follows the change,
// and one step of history is kept so the settings screen can return you to
// wherever you came from (lobby or the meeting).

import { setView } from "./dom";
import { focusHeading } from "./a11y";

export const VIEWS = [
  "view-welcome",
  "view-share",
  "view-auth",
  "view-prejoin",
  "view-room",
  "view-settings",
] as const;

export type ViewId = (typeof VIEWS)[number];

const HEADING: Partial<Record<ViewId, string>> = {
  "view-welcome": "welcome-title",
  "view-share": "share-title",
  "view-auth": "auth-title",
  "view-prejoin": "prejoin-title",
  "view-settings": "settings-title",
};

let current: ViewId = "view-welcome";
let previous: ViewId | null = null;

export const currentView = (): ViewId => current;

export function showView(
  id: ViewId,
  opts: { remember?: boolean; focus?: boolean; reset?: boolean } = {},
): void {
  if (opts.reset) previous = null;
  if (id !== current) {
    if (opts.remember !== false) previous = current;
    current = id;
  }
  setView(id, VIEWS);
  // The meeting brings its own header, so the app top bar steps aside for it.
  document.body.dataset["view"] = id;
  const heading = HEADING[id];
  if (opts.focus !== false && heading) focusHeading(heading);
}

export function goBack(fallback: ViewId = "view-welcome"): void {
  const target = previous && previous !== "view-settings" ? previous : fallback;
  previous = null;
  showView(target, { remember: false });
}
