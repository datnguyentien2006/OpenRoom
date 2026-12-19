// The icon set: 24×24 stroke glyphs drawn for this project (ADR-0014).
//
// Owned outright — no third-party icon font or sprite, no licence file to
// track. Every glyph is a handful of primitives on a single grid, drawn with
// `currentColor` so it inherits the surrounding text colour and needs no
// per-theme variant. Icons are decorative by default (`aria-hidden`), and the
// control that holds one carries the accessible name.

const NS = "http://www.w3.org/2000/svg";

export const ICONS = {
  mic:
    '<rect x="9" y="2.5" width="6" height="11" rx="3"/><path d="M5.5 11a6.5 6.5 0 0013 0"/><path d="M12 17.5V21"/><path d="M9 21h6"/>',
  micOff:
    '<rect x="9" y="2.5" width="6" height="11" rx="3"/><path d="M5.5 11a6.5 6.5 0 0013 0"/><path d="M12 17.5V21"/><path d="M9 21h6"/><path d="M4 4l16 16"/>',
  camera:
    '<rect x="2.5" y="6.5" width="12.5" height="11" rx="2.5"/><path d="M15 11.5l6-3.5v8l-6-3.5z"/>',
  cameraOff:
    '<rect x="2.5" y="6.5" width="12.5" height="11" rx="2.5"/><path d="M15 11.5l6-3.5v8l-6-3.5z"/><path d="M3 3l18 18"/>',
  share:
    '<rect x="2.5" y="4.5" width="19" height="13" rx="2.5"/><path d="M12 14V8"/><path d="M9.5 10.5L12 8l2.5 2.5"/><path d="M8 20.5h8"/>',
  people:
    '<circle cx="9" cy="8.5" r="3.2"/><path d="M3.5 19a5.5 5.5 0 0111 0"/><path d="M16 5.7a3.2 3.2 0 010 5.6"/><path d="M17.5 19a5.5 5.5 0 00-2-4.2"/>',
  rooms:
    '<rect x="3" y="3" width="7.5" height="7.5" rx="1.5"/><rect x="13.5" y="3" width="7.5" height="7.5" rx="1.5"/><rect x="3" y="13.5" width="7.5" height="7.5" rx="1.5"/><rect x="13.5" y="13.5" width="7.5" height="7.5" rx="1.5"/>',
  chat:
    '<path d="M20.5 12.2c0 4-3.8 7.2-8.5 7.2a10 10 0 01-2.6-.3L4.5 21l1.2-3.4A6.9 6.9 0 013.5 12.2C3.5 8.2 7.3 5 12 5s8.5 3.2 8.5 7.2z"/>',
  more:
    '<circle cx="5.5" cy="12" r="1.4" fill="currentColor"/><circle cx="12" cy="12" r="1.4" fill="currentColor"/><circle cx="18.5" cy="12" r="1.4" fill="currentColor"/>',
  leave:
    '<path d="M14 4.5H7.5A2.5 2.5 0 005 7v10a2.5 2.5 0 002.5 2.5H14"/><path d="M11 12h9"/><path d="M17 9l3 3-3 3"/>',
  gallery:
    '<rect x="3.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="3.5" y="13.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="13.5" width="7" height="7" rx="1.5"/>',
  speaker:
    '<rect x="3.5" y="4" width="17" height="10.5" rx="2"/><rect x="3.5" y="16.5" width="5" height="4" rx="1"/><rect x="9.5" y="16.5" width="5" height="4" rx="1"/><rect x="15.5" y="16.5" width="5" height="4" rx="1"/>',
  link:
    '<path d="M10 13.5a4 4 0 005.7 0l2.3-2.3a4 4 0 10-5.7-5.7l-1 1"/><path d="M14 10.5a4 4 0 00-5.7 0l-2.3 2.3a4 4 0 105.7 5.7l1-1"/>',
  close: '<path d="M6 6l12 12"/><path d="M18 6L6 18"/>',
  settings:
    '<circle cx="12" cy="12" r="3"/><path d="M12 3.5v2.2M12 18.3v2.2M20.5 12h-2.2M5.7 12H3.5M18 6l-1.6 1.6M7.6 16.4L6 18M18 18l-1.6-1.6M7.6 7.6L6 6"/>',
  globe:
    '<circle cx="12" cy="12" r="8.5"/><path d="M3.5 12h17"/><path d="M12 3.5c2.6 2.6 2.6 14.4 0 17"/><path d="M12 3.5c-2.6 2.6-2.6 14.4 0 17"/>',
  sun:
    '<circle cx="12" cy="12" r="4"/><path d="M12 2.5v2.5M12 19v2.5M2.5 12H5M19 12h2.5M5.6 5.6l1.8 1.8M16.6 16.6l1.8 1.8M18.4 5.6l-1.8 1.8M7.4 16.6l-1.8 1.8"/>',
  moon: '<path d="M20 14.6A8.5 8.5 0 019.4 4a8.5 8.5 0 1010.6 10.6z"/>',
  monitor:
    '<rect x="2.5" y="4" width="19" height="12.5" rx="2"/><path d="M9 20.5h6"/><path d="M12 16.5v4"/>',
  hand:
    '<path d="M9 11.6V6.8a1.4 1.4 0 012.8 0v3.9"/><path d="M11.8 10.7V5.4a1.4 1.4 0 012.8 0v5.3"/><path d="M14.6 10.7V7.2a1.4 1.4 0 012.8 0v7c0 3.1-2.4 5.4-5.5 5.4a5 5 0 01-3.7-1.7l-3-3.3a1.5 1.5 0 012.2-2l1 1.1"/>',
  reaction:
    '<circle cx="12" cy="12" r="8.5"/><path d="M8.5 14.4a4.6 4.6 0 007 0"/><circle cx="9" cy="10" r="0.9" fill="currentColor"/><circle cx="15" cy="10" r="0.9" fill="currentColor"/>',
  // Reactions (Wave 4): filled gesture glyphs. The svg sets fill="none" for the
  // stroke set, so each filled shape carries its own fill="currentColor"
  // (stroke="none"), and CSS colours the whole glyph per gesture.
  reactionThumbsUp:
    '<path fill="currentColor" stroke="none" d="M8.2 10.9c1.7-2.2 2.3-4.3 2.5-6.5.2-1.7 2.9-1.5 2.7.3l-.5 3.6h5.3c2.1 0 3.1 1.5 2.7 3.2l-1.4 6.5c-.3 1.4-1.5 2.4-2.9 2.4H8.2zM3.2 9.6h3.6v10.8H3.2z"/>',
  reactionClap:
    '<rect x="5.2" y="9" width="5.6" height="10.6" rx="2.8" fill="currentColor" stroke="none"/><rect x="13.2" y="9" width="5.6" height="10.6" rx="2.8" fill="currentColor" stroke="none"/><path d="M8.2 6.6a5.4 5.4 0 017.6 0"/><path d="M6.2 4.2a8.2 8.2 0 0111.6 0"/>',
  reactionHeart:
    '<path fill="currentColor" stroke="none" d="M12 20.8c-6.1-5-8.6-8.3-8.6-11.5 0-3.1 2.4-5.4 5.4-5.4 1.5 0 2.6.7 3.2 1.7.6-1 1.7-1.7 3.2-1.7 3 0 5.4 2.3 5.4 5.4 0 3.2-2.5 6.5-8.6 11.5z"/>',
  reactionLaugh:
    '<circle cx="12" cy="12" r="8.6" fill="currentColor" stroke="none"/><circle cx="9" cy="9.6" r="1.15" fill="#1F2937" stroke="none"/><circle cx="15" cy="9.6" r="1.15" fill="#1F2937" stroke="none"/><path d="M7.6 13.4a5 5 0 008.8 0" fill="none" stroke="#1F2937" stroke-width="1.7"/>',  poll: '<path d="M5 20.5V11"/><path d="M12 20.5V5"/><path d="M19 20.5v-6"/><path d="M3 20.5h18"/>',
  whiteboard:
    '<rect x="3" y="4" width="18" height="13" rx="2"/><path d="M12 17v3.5"/><path d="M8.5 20.5h7"/><path d="M7.5 12.2l3-3 2.5 2.5 3.5-3.6"/>',
  shield:
    '<path d="M12 3.5l7 2.5v5.5c0 4.3-2.9 7.3-7 8.5-4.1-1.2-7-4.2-7-8.5V6z"/>',
  dialpad:
    '<circle cx="7" cy="6" r="1.3"/><circle cx="12" cy="6" r="1.3"/><circle cx="17" cy="6" r="1.3"/><circle cx="7" cy="12" r="1.3"/><circle cx="12" cy="12" r="1.3"/><circle cx="17" cy="12" r="1.3"/><circle cx="7" cy="18" r="1.3"/><circle cx="12" cy="18" r="1.3"/><circle cx="17" cy="18" r="1.3"/>',
  invite:
    '<circle cx="9" cy="8.5" r="3.2"/><path d="M3.5 19a5.5 5.5 0 0111 0"/><path d="M17.5 8.5v5M15 11h5"/>',
  check: '<path d="M5 12.5l4.5 4.5L19 7"/>',
  warn:
    '<path d="M12 4.2l8.2 14.3H3.8z"/><path d="M12 10v4"/><circle cx="12" cy="16.6" r="0.9" fill="currentColor"/>',
  info:
    '<circle cx="12" cy="12" r="8.5"/><path d="M12 11v5"/><circle cx="12" cy="7.8" r="0.9" fill="currentColor"/>',
  user: '<circle cx="12" cy="8.5" r="3.5"/><path d="M5 19.5a7 7 0 0114 0"/>',
  lock:
    '<rect x="5" y="10.5" width="14" height="9.5" rx="2"/><path d="M8 10.5V8a4 4 0 018 0v2.5"/>',
  refresh: '<path d="M20 12a8 8 0 11-2.3-5.6"/><path d="M20.5 3.5v4.2h-4.2"/>',
} as const;

export type IconName = keyof typeof ICONS;

export function icon(name: IconName, opts: { size?: number; title?: string } = {}): SVGSVGElement {
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "1.7");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  // A default intrinsic size: an SVG with only a viewBox is 100%x100% of its
  // container, which is a giant glyph anywhere CSS does not name the element.
  // CSS rules that target an icon still win over these presentation attributes.
  const size = opts.size ?? 20;
  svg.setAttribute("width", String(size));
  svg.setAttribute("height", String(size));
  svg.innerHTML = ICONS[name];
  if (opts.title) {
    svg.setAttribute("role", "img");
    const title = document.createElementNS(NS, "title");
    title.textContent = opts.title;
    svg.insertBefore(title, svg.firstChild);
  } else {
    svg.setAttribute("aria-hidden", "true");
  }
  return svg;
}

/**
 * Fill a `[data-icon]` slot with its glyph. Passing `name` re-points the slot
 * (used when a control's icon changes with its state, e.g. mic → micOff) and
 * keeps `data-icon` truthful for the next hydration pass.
 */
export function setIcon(slot: HTMLElement, name?: IconName): void {
  if (name) slot.dataset.icon = name;
  const key = slot.dataset.icon as IconName | undefined;
  if (!key || !(key in ICONS)) return;
  slot.replaceChildren(icon(key));
}

/** Fill every `[data-icon]` slot under `root`, once, after the DOM is ready. */
export function hydrateIcons(root: ParentNode = document): void {
  for (const slot of root.querySelectorAll<HTMLElement>("[data-icon]")) setIcon(slot);
}
