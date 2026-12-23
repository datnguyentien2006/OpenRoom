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
  // Reactions (Wave 4): the Fluffy 3D clay emblems, copied from the design
  // prototype (40x40, `fill="none"`). The orb and the ink are CSS custom
  // properties so the glyph follows the theme; `CLAY_NAMES` below tells
  // `icon()` to draw them on their own 40x40 grid instead of the 24x24 stroke
  // one. Geometry and attributes are the prototype's, verbatim.
  reactionThumbsUp:
    '<circle class="fr-orb" cx="20" cy="20" r="17" stroke="var(--clay-rim)" stroke-width="1"/><ellipse cx="15" cy="10.5" rx="6" ry="2.4" fill="#fff" opacity="0.26"/><path d="M15.2 18.8c1.6-2.2 2.2-4.4 2.4-6.5.2-1.5 2.7-1.4 2.6.4l-.4 3.5h5.2c1.9 0 2.9 1.4 2.5 3.1l-1.3 6.1c-.3 1.4-1.5 2.4-2.9 2.4h-8.1V18.8z" fill="var(--clay-ink)"/><rect x="10.5" y="17.8" width="3.6" height="10" rx="1.8" fill="var(--clay-ink)"/>',
  reactionClap:
    '<circle class="fr-orb" cx="20" cy="20" r="17" stroke="var(--clay-rim)" stroke-width="1"/><ellipse cx="15" cy="10.5" rx="6" ry="2.4" fill="#fff" opacity="0.26"/><rect x="13" y="16.5" width="5.8" height="12" rx="2.9" transform="rotate(-10 15.9 22.5)" fill="var(--clay-ink)"/><rect x="21.2" y="16.5" width="5.8" height="12" rx="2.9" transform="rotate(10 24.1 22.5)" fill="var(--clay-ink)"/><path d="M15.5 13.2a6 6 0 0 1 9 0" stroke="var(--clay-ink)" stroke-width="1.8" stroke-linecap="round"/><path d="M13.2 10.6a9 9 0 0 1 13.6 0" stroke="var(--clay-ink)" stroke-width="1.4" stroke-linecap="round" opacity="0.55"/>',
  reactionHeart:
    '<circle class="fr-orb" cx="20" cy="20" r="17" stroke="var(--clay-rim)" stroke-width="1"/><ellipse cx="15" cy="10.5" rx="6" ry="2.4" fill="#fff" opacity="0.26"/><path d="M20 29.2c-5.8-4.6-8.4-7.8-8.4-11 0-3 2.3-5.2 5.1-5.2 1.5 0 2.7.7 3.3 1.8.6-1.1 1.8-1.8 3.3-1.8 2.8 0 5.1 2.2 5.1 5.2 0 3.2-2.6 6.4-8.4 11z" fill="var(--clay-ink)"/>',
  reactionLaugh:
    '<circle class="fr-orb" cx="20" cy="20" r="17" stroke="var(--clay-rim)" stroke-width="1"/><ellipse cx="15" cy="10.5" rx="6" ry="2.4" fill="#fff" opacity="0.26"/><path d="M14 17.5c.8-1.2 2.2-1.2 3 0" stroke="var(--clay-ink)" stroke-width="2" stroke-linecap="round"/><path d="M23 17.5c.8-1.2 2.2-1.2 3 0" stroke="var(--clay-ink)" stroke-width="2" stroke-linecap="round"/><path d="M13.5 22.5a6.8 6.8 0 0 0 13 0z" fill="var(--clay-ink)"/>',
  poll: '<path d="M5 20.5V11"/><path d="M12 20.5V5"/><path d="M19 20.5v-6"/><path d="M3 20.5h18"/>',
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
  // The always-on pen's tools and actions.
  pen: '<path d="M4 20l4.5-1 10-10a2.1 2.1 0 00-3-3l-10 10L4 20z"/><path d="M13.5 7.5l3 3"/>',
  highlighter:
    '<path d="M5 19.5h14"/><path d="M8.5 16L16 8.5a2.1 2.1 0 013 3L11.5 19H7l1.5-3z"/>',
  arrowTool: '<path d="M5 19L19 5"/><path d="M11 5h8v8"/>',
  rectTool: '<rect x="4.5" y="6.5" width="15" height="11" rx="1.5"/>',
  textTool: '<path d="M6 6h12"/><path d="M12 6v13"/><path d="M9 19h6"/>',
  laser:
    '<circle cx="12" cy="12" r="2.4"/><path d="M12 3.5v3M12 17.5v3M3.5 12h3M17.5 12h3"/>',
  eraser:
    '<path d="M8 19.5l-4-4a1.8 1.8 0 010-2.6l8.4-8.4a1.8 1.8 0 012.6 0l3.4 3.4a1.8 1.8 0 010 2.6L11 19.5z"/><path d="M6.5 10.5l7 7"/><path d="M4 21h16"/>',
  undo: '<path d="M8 7L4 11l4 4"/><path d="M4 11h10a6 6 0 016 6v1"/>',
  redo: '<path d="M16 7l4 4-4 4"/><path d="M20 11H10a6 6 0 00-6 6v1"/>',
  trash:
    '<path d="M4.5 7h15"/><path d="M9 7V4.5h6V7"/><path d="M6.5 7l1 13h9l1-13"/><path d="M10 11v5M14 11v5"/>',
  chevronDown: '<path d="M6 9l6 6 6-6"/>',
  grip: '<circle cx="9" cy="7" r="1.3" fill="currentColor"/><circle cx="15" cy="7" r="1.3" fill="currentColor"/><circle cx="9" cy="12" r="1.3" fill="currentColor"/><circle cx="15" cy="12" r="1.3" fill="currentColor"/><circle cx="9" cy="17" r="1.3" fill="currentColor"/><circle cx="15" cy="17" r="1.3" fill="currentColor"/>',
  // The redesign's extra chrome glyphs: dock carets, the stage tools, the
  // whiteboard's floating controls and the breakout HUD verbs.
  chevronUp: '<path d="M6 15l6-6 6 6"/>',
  plus: '<path d="M12 5.5v13"/><path d="M5.5 12h13"/>',
  minus: '<path d="M5.5 12h13"/>',
  prev: '<path d="M14.5 6.5L9 12l5.5 5.5"/>',
  next: '<path d="M9.5 6.5L15 12l-5.5 5.5"/>',
  fit: '<rect x="4" y="5.5" width="16" height="13" rx="2"/><path d="M8.5 9.5h7v5h-7z"/>',
  scale11:
    '<path d="M7.5 8.5v7"/><path d="M16.5 8.5v7"/><path d="M12 10.2h.01"/><path d="M12 13.8h.01"/><rect x="3.5" y="5" width="17" height="14" rx="2.5"/>',
  fullscreen:
    '<path d="M8.5 4.5H4.5v4"/><path d="M15.5 4.5h4v4"/><path d="M8.5 19.5H4.5v-4"/><path d="M15.5 19.5h4v-4"/>',
  fullscreenExit:
    '<path d="M4.5 9H9V4.5"/><path d="M19.5 9H15V4.5"/><path d="M4.5 15H9v4.5"/><path d="M19.5 15H15v4.5"/>',
  exportPng:
    '<rect x="3.5" y="4.5" width="17" height="15" rx="2.5"/><path d="M12 9v6"/><path d="M9.2 12.2L12 15l2.8-2.8"/>',
  print:
    '<path d="M7 9V4.5h10V9"/><rect x="4.5" y="9" width="15" height="8" rx="2"/><path d="M7.5 14.5h9v5h-9z"/>',
  megaphone:
    '<path d="M4.5 10v4a1.5 1.5 0 001.5 1.5h2.2l6.8 3.6a1 1 0 001.5-.9V5.8a1 1 0 00-1.5-.9L8.2 8.5H6A1.5 1.5 0 004.5 10z"/><path d="M19.5 9.5a4 4 0 010 5"/>',
  help: '<circle cx="12" cy="12" r="8.8"/><path d="M9.6 9.5a2.5 2.5 0 014.8.8c0 1.7-2.4 2.1-2.4 3.7"/><circle cx="12" cy="17.2" r="0.8" fill="currentColor"/>',
  returnMain:
    '<path d="M9 14L4.5 9.5 9 5"/><path d="M5 9.5h9.5a4.8 4.8 0 010 9.6H11"/>',
  // The product mark, shared with the desktop client
  // (crates/openroom-desktop/assets/icons/room-logo.svg): a 64x64 squircle
  // with layered gradients, a door and a leaf. Drawn on its own grid with its
  // own paint, like the clay reactions - `icon()` must not add the 24x24 stroke
  // defaults to it. Its gradient ids are made unique per instance below.
  roomLogo: `
<defs>
<radialGradient id="ic-body" cx="32%" cy="20%" r="90%"><stop offset="0" stop-color="#fff"/><stop offset=".5" stop-color="#f3f3f6"/><stop offset=".86" stop-color="#d4d4dc"/><stop offset="1" stop-color="#b6b6c2"/></radialGradient>
<radialGradient id="ic-puff" cx="50%" cy="46%" r="56%"><stop offset=".62" stop-color="#000" stop-opacity="0"/><stop offset="1" stop-color="#3a3a48" stop-opacity=".34"/></radialGradient>
<linearGradient id="ic-leaf" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#fff"/><stop offset="1" stop-color="#c6c6d0"/></linearGradient>
<linearGradient id="ic-door" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#2c2c33"/><stop offset="1" stop-color="#040406"/></linearGradient>
<filter id="ic-blur" x="-30%" y="-80%" width="160%" height="260%"><feGaussianBlur stdDeviation="2.2"/></filter>
<clipPath id="ic-clip"><rect x="5" y="4" width="54" height="52" rx="21"/></clipPath>
</defs>
<ellipse cx="32" cy="58.2" rx="20" ry="3" fill="#0a0a10" opacity=".3" filter="url(#ic-blur)"/>
<rect x="5" y="4" width="54" height="52" rx="21" fill="url(#ic-body)"/>
<rect x="5" y="4" width="54" height="52" rx="21" fill="url(#ic-puff)"/>
<rect x="6" y="5" width="52" height="50" rx="20" fill="none" stroke="#fff" stroke-opacity=".9" stroke-width="1.2"/>
<ellipse cx="24" cy="12.5" rx="14" ry="4.4" fill="#fff" opacity=".95"/>
<rect x="19.5" y="14.5" width="25" height="35" rx="7.5" fill="url(#ic-door)"/>
<path d="M23.4 19.2 36.2 22.4V44.6L23.4 47.8Z" fill="url(#ic-leaf)" stroke="url(#ic-leaf)" stroke-width="2" stroke-linejoin="round"/>
<circle cx="33.2" cy="33.6" r="1.5" fill="#0b0b0f"/>
<g clip-path="url(#ic-clip)"><rect x="-30" y="0" width="10" height="64" fill="#fff" opacity=".5" transform="skewX(-20)"><animate attributeName="x" values="-30;90;90" keyTimes="0;.3;1" dur="8s" repeatCount="indefinite"/></rect></g>
`,
} as const;

export type IconName = keyof typeof ICONS;

/**
 * The 40x40 clay emblems. They are drawn on the prototype's own grid with its
 * own paint (no stroke defaults), so `icon()` branches on this set instead of
 * stretching them onto the 24x24 stroke grid.
 */
const CLAY_NAMES = new Set<IconName>([
  "reactionThumbsUp",
  "reactionClap",
  "reactionHeart",
  "reactionLaugh",
]);

/**
 * The product mark's own grid and paint. Its gradient/filter ids are document
 * globals in SVG, and the mark is drawn several times on one page (topbar,
 * heroes, transition card), so every instance's ids are suffixed to keep each
 * one self-contained: removing one instance can never strip another's paint.
 */
const LOGO_NAMES = new Set<IconName>(["roomLogo"]);
let logoSeq = 0;

function uniqueLogoIds(markup: string): string {
  const n = ++logoSeq;
  return markup
    .replace(/id="(ic-[a-z]+)"/g, (_match, id: string) => `id="${id}-${n}"`)
    .replace(/url\(#(ic-[a-z]+)\)/g, (_match, id: string) => `url(#${id}-${n})`);
}

/** The clay orb gradients, injected once: `url(#fr-clay-*)` needs a document
 *  definition, and repeating the ids inside every glyph would be invalid. */
function ensureClayDefs(): void {
  if (document.getElementById("clay-defs")) return;
  const holder = document.createElementNS(NS, "svg");
  holder.id = "clay-defs";
  holder.setAttribute("aria-hidden", "true");
  holder.setAttribute("focusable", "false");
  holder.setAttribute("style", "position:absolute;width:0;height:0;overflow:hidden");
  holder.innerHTML =
    '<defs><radialGradient id="fr-clay-light" cx="30%" cy="22%" r="76%"><stop offset="0%" stop-color="#ffffff"/><stop offset="56%" stop-color="#e6e6eb"/><stop offset="100%" stop-color="#bdbdc6"/></radialGradient><radialGradient id="fr-clay-dark" cx="30%" cy="22%" r="76%"><stop offset="0%" stop-color="#40404a"/><stop offset="56%" stop-color="#202026"/><stop offset="100%" stop-color="#0c0c10"/></radialGradient></defs>';
  document.body.prepend(holder);
}

export function icon(name: IconName, opts: { size?: number; title?: string } = {}): SVGSVGElement {
  const svg = document.createElementNS(NS, "svg");
  const clay = CLAY_NAMES.has(name);
  const logo = LOGO_NAMES.has(name);
  svg.setAttribute("viewBox", logo ? "0 0 64 64" : clay ? "0 0 40 40" : "0 0 24 24");
  svg.setAttribute("fill", "none");
  if (clay) {
    ensureClayDefs();
    svg.classList.add("fluffy-react");
  } else if (!logo) {
    svg.setAttribute("stroke", "currentColor");
    svg.setAttribute("stroke-width", "1.7");
    svg.setAttribute("stroke-linecap", "round");
    svg.setAttribute("stroke-linejoin", "round");
  }
  // A default intrinsic size: an SVG with only a viewBox is 100%x100% of its
  // container, which is a giant glyph anywhere CSS does not name the element.
  // CSS rules that target an icon still win over these presentation attributes.
  const size = opts.size ?? 20;
  svg.setAttribute("width", String(size));
  svg.setAttribute("height", String(size));
  svg.innerHTML = logo ? uniqueLogoIds(ICONS[name]) : ICONS[name];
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
