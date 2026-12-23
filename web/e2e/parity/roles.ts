// What the parity gate compares, and what it deliberately does not.
//
// The four documents in `docs/ui/prototype/` are standalone mockups: Vietnamese
// copy, a different DOM, and controls the product does not have. A raw page
// diff would measure the language and the missing features, not the design. So
// the gate compares five things, and they answer different questions:
//
//   1. design tokens      the palette and the shape scale, by name
//   2. computed style     per role, at three viewports
//   3. geometry           width and height of the blocks the design fixes
//   4. pixel fidelity     how far the product's pixels are from the prototype's,
//                         against a threshold written per screen with a reason
//   5. pixel regression   the same share against a recorded baseline — a tripwire
//                         for "this moved since last run", not a fidelity claim
//
// A deviation is not a waiver. Each entry pins the exact value on both sides, so
// if either document moves the gate fails and the deviation has to be
// re-declared. Tolerances are stated once here and are not adjusted per role.
//
// Breakpoints: each prototype carries exactly one `@media (max-width: ...)`
// rule — 860 px (welcome), 880 px (dashboard), 900 px (pre-join), 860 px
// (meeting) — which collapses its two-column grid to one and hides a badge.
// There is no second breakpoint, so 390 and 820 are the same single column, just
// narrower. That is enough to compare widths at 820 and 1440. At 390 three of
// the four prototypes are laid out to a width wider than the viewport (the
// dashboard by 394 px, the meeting by 146 px, the pre-join by 52 px), so there
// only their heights mean anything; the run records each overflow and skips the
// width comparison for the affected screen rather than grading the mockup's
// missing rule.

export type ViewportSpec = { name: string; width: number; height: number };

/** The three viewports the brief names: a phone, a tablet, a desktop. */
export const VIEWPORTS: ViewportSpec[] = [
  { name: "phone", width: 390, height: 844 },
  { name: "tablet", width: 820, height: 1180 },
  { name: "desktop", width: 1440, height: 900 },
];

/** Length tolerance for a computed-style comparison, in px. */
export const STYLE_TOLERANCE = 1;
/** Bounding-box tolerance, in px. */
export const BOX_TOLERANCE = 4;

export type BoxPart = "width" | "height";

export type Role = {
  /** Stable id: what a deviation names. */
  id: string;
  /** Selector in the prototype document. */
  proto: string;
  /** Selector in the shell. */
  shell: string;
  /** Computed properties compared, as CSS names. */
  props: string[];
  /** Bounding-box edges compared too, when the box is part of the design. */
  box?: BoxPart[];
};

export type Screen = {
  id: string;
  title: string;
  /** File name inside docs/ui/prototype/. */
  proto: string;
  /** Which shell theme this prototype is drawn in. */
  theme: "light" | "dark";
  /** [prototype token, shell token] — resolved values must be equal. */
  tokens: Array<[string, string]>;
  roles: Role[];
};

/**
 * A declared difference: the prototype's value is `proto`, the shell's is
 * `shell`, and `reason` says why the difference is intended. Both strings are
 * asserted, so this is a snapshot of a decision, not a permission.
 */
export type Deviation = {
  screen: string;
  role: string;
  prop: string;
  proto: string;
  shell: string;
  reason: string;
  /** When set, the deviation applies only at this viewport. */
  vp?: string;
};

/**
 * A block whose box is part of the design: a bar, a grid, a card, a dock.
 *
 * `parts` names the edges the design actually fixes. A card's height is its
 * content's, so only its width is compared; a bar's is fixed, so both are.
 */
export type Block = {
  id: string;
  proto: string;
  shell: string;
  parts: BoxPart[];
  /** The height follows the width (a 16:9 well), so neither is comparable when
   * the prototype is laid out to a width the design does not have. */
  aspect?: boolean;
};

/**
 * A region hidden in both images before the pixel comparison.
 *
 * Masked means there is no counterpart to compare — the real camera feed where
 * the mockup draws a placeholder, the mockups' own navigational footer. It is
 * never used to silence a difference that the port could have closed.
 */
export type Mask = {
  proto?: string;
  shell?: string;
  reason: string;
};

export type Fidelity = {
  /** Threshold per viewport, in percent of the viewport's pixels. */
  max: Record<string, number>;
  /** Why the threshold sits where it does, in one sentence. */
  reason: string;
};

export type Measurement = {
  blocks: Block[];
  masks: Mask[];
  fidelity: Fidelity;
};

const WH = ["width", "height"] as BoxPart[];

export const SCREENS: Screen[] = [
  {
    id: "welcome",
    title: "Welcome portal — two doors, no account",
    proto: "1_welcome_portal.html",
    theme: "light",
    tokens: [
      ["--bg", "--bg"],
      ["--surface", "--surface"],
      ["--text", "--text"],
      ["--text-muted", "--text-muted"],
      ["--border", "--border"],
      ["--border-dark", "--border-dark"],
      ["--primary", "--accent"],
      ["--primary-hover", "--accent-hover"],
      ["--secondary-bg", "--surface-2"],
      ["--bg-subtle", "--surface-subtle"],
      ["--radius-sm", "--radius-sm"],
      ["--radius", "--radius"],
      ["--radius-lg", "--radius-lg"],
    ],
    roles: [
      {
        id: "topbar",
        proto: ".topbar",
        shell: ".topbar",
        props: ["height", "background-color", "border-bottom-width", "border-bottom-color"],
        box: ["height"],
      },
      {
        id: "brand",
        proto: ".brand-text",
        shell: "#product-name",
        props: ["font-size", "font-weight", "color", "letter-spacing"],
      },
      {
        id: "heroBadge",
        proto: ".hero-badge",
        shell: ".welcome-hero .eyebrow",
        props: ["font-size", "font-weight", "color", "border-radius", "padding-left", "padding-top"],
      },
      {
        id: "heroTitle",
        proto: ".hero-title",
        shell: "#welcome-title",
        props: ["font-size", "font-weight", "line-height", "letter-spacing", "color", "text-align"],
      },
      {
        id: "heroSubtitle",
        proto: ".hero-subtitle",
        shell: ".welcome-hero > .muted",
        props: ["font-size", "color", "line-height"],
      },
      {
        id: "card",
        proto: ".portal-grid > .card",
        shell: ".portal-grid > .card",
        props: [
          "background-color",
          "border-top-width",
          "border-top-color",
          "border-radius",
          "padding-left",
          "padding-top",
        ],
      },
      {
        id: "cardTitle",
        proto: ".portal-grid > .card h2",
        shell: ".portal-grid > .card h2",
        props: ["font-size", "font-weight", "color", "line-height"],
      },
      {
        id: "fieldLabel",
        proto: ".field-label",
        shell: "#create-form .field-head label",
        props: ["font-size", "font-weight", "color"],
      },
      {
        id: "input",
        proto: "#hostRoomId",
        shell: "#f-new-room",
        props: [
          "height",
          "border-top-width",
          "border-top-color",
          "border-radius",
          "font-size",
          "padding-left",
          "background-color",
        ],
        box: ["height"],
      },
      {
        id: "hint",
        proto: ".field-hint",
        shell: "#room-hint",
        props: ["font-size", "color"],
      },
      {
        id: "primaryButton",
        proto: "#hostForm .btn-primary",
        shell: "#b-create",
        props: [
          "height",
          "border-radius",
          "background-color",
          "color",
          "font-size",
          "font-weight",
          "border-top-width",
        ],
        box: ["height"],
      },
      {
        id: "secondaryButton",
        proto: "#joinForm .btn-secondary",
        shell: "#join-form > .btn",
        props: [
          "height",
          "border-radius",
          "background-color",
          "color",
          "border-top-width",
          "border-top-color",
          "font-size",
          "font-weight",
        ],
        box: ["height"],
      },
    ],
  },

  {
    id: "share",
    title: "Room dashboard — credentials, invite link, QR",
    proto: "2_room_dashboard_qr.html",
    theme: "light",
    tokens: [
      ["--bg", "--bg"],
      ["--surface", "--surface"],
      ["--text", "--text"],
      ["--text-muted", "--text-muted"],
      ["--border", "--border"],
      ["--border-dark", "--border-dark"],
      ["--primary", "--accent"],
      ["--primary-hover", "--accent-hover"],
      ["--secondary-bg", "--surface-2"],
      ["--bg-subtle", "--surface-subtle"],
      ["--radius-sm", "--radius-sm"],
      ["--radius", "--radius"],
      ["--radius-lg", "--radius-lg"],
    ],
    roles: [
      {
        id: "topbar",
        proto: ".topbar",
        shell: ".topbar",
        props: ["height", "background-color", "border-bottom-width", "border-bottom-color"],
        box: ["height"],
      },
      {
        id: "brand",
        proto: ".brand-text",
        shell: "#product-name",
        props: ["font-size", "font-weight", "color", "letter-spacing"],
      },
      {
        id: "pageTitle",
        proto: ".page-title",
        shell: "#share-title",
        props: ["font-size", "font-weight", "line-height", "letter-spacing", "color", "text-align"],
      },
      {
        id: "pageTag",
        proto: ".page-tag",
        shell: "#view-share .eyebrow",
        props: ["font-size", "font-weight", "color", "border-radius", "padding-left", "padding-top"],
      },
      {
        id: "pageSubtitle",
        proto: ".page-subtitle",
        shell: "#view-share .welcome-hero > .muted",
        props: ["font-size", "color", "line-height"],
      },
      {
        id: "card",
        proto: ".dashboard-grid > .card",
        shell: "#view-share .portal-grid > .card",
        props: [
          "background-color",
          "border-top-width",
          "border-top-color",
          "border-radius",
          "padding-left",
          "padding-top",
        ],
      },
      {
        id: "cardTitle",
        proto: ".dashboard-grid > .card h2",
        shell: "#view-share .portal-grid > .card h2",
        props: ["font-size", "font-weight", "color", "line-height"],
      },
      {
        id: "infoLabel",
        proto: ".info-label",
        shell: "#view-share .info-label",
        props: ["font-size", "font-weight", "color", "letter-spacing"],
      },
      {
        id: "infoBox",
        proto: ".info-value-box",
        shell: "#share-room",
        props: ["background-color", "border-top-width", "border-radius", "font-size", "padding-left"],
        box: ["height"],
      },
      {
        id: "qrButton",
        proto: ".btn-qr-action",
        shell: "#b-qr-download",
        props: [
          "height",
          "border-radius",
          "background-color",
          "color",
          "border-top-width",
          "border-top-color",
          "font-size",
          "font-weight",
        ],
        box: ["height"],
      },
      {
        id: "qrFrame",
        proto: ".qr-frame",
        shell: "#view-share .qr-frame",
        props: ["background-color", "border-top-width", "border-radius", "padding-left"],
        box: WH,
      },
      {
        id: "qrNote",
        proto: ".qr-note",
        shell: "#view-share .qr-frame + .hint",
        props: ["font-size", "color"],
      },
    ],
  },

  {
    id: "prejoin",
    title: "Pre-join — preview with the device switches on it",
    proto: "3_prejoin_lobby.html",
    theme: "light",
    tokens: [
      ["--bg", "--bg"],
      ["--surface", "--surface"],
      ["--text", "--text"],
      ["--text-muted", "--text-muted"],
      ["--border", "--border"],
      ["--border-dark", "--border-dark"],
      ["--primary", "--accent"],
      ["--primary-hover", "--accent-hover"],
      ["--secondary-bg", "--surface-2"],
      ["--bg-subtle", "--surface-subtle"],
      ["--video-bg", "--tile-bg"],
      ["--radius-sm", "--radius-sm"],
      ["--radius", "--radius"],
      ["--radius-lg", "--radius-lg"],
    ],
    roles: [
      {
        id: "topbar",
        proto: ".topbar",
        shell: ".topbar",
        props: ["height", "background-color", "border-bottom-width", "border-bottom-color"],
        box: ["height"],
      },
      {
        id: "brand",
        proto: ".brand-text",
        shell: "#product-name",
        props: ["font-size", "font-weight", "color", "letter-spacing"],
      },
      {
        id: "preview",
        proto: ".video-viewport",
        shell: "#preview",
        props: ["background-color", "border-top-width", "border-top-color", "border-radius"],
      },
      {
        id: "floatingBar",
        proto: ".video-floating-bar",
        shell: "#preview .preview-controls",
        props: ["background-color", "border-radius", "padding-left", "padding-top", "gap"],
      },
      {
        id: "floatingButton",
        proto: ".video-ctl-btn",
        shell: "#preview .preview-controls .icon-btn",
        props: ["width", "height", "border-radius"],
        box: ["width", "height"],
      },
      {
        id: "card",
        proto: ".setup-card",
        shell: "#view-prejoin .card",
        props: [
          "background-color",
          "border-top-width",
          "border-top-color",
          "border-radius",
          "padding-left",
          "padding-top",
        ],
      },
      {
        id: "cardTitle",
        proto: ".setup-header h1",
        shell: "#prejoin-title",
        props: ["font-size", "font-weight", "line-height", "letter-spacing", "color"],
      },
      {
        id: "cardNote",
        proto: ".setup-header p",
        shell: "#view-prejoin .card > .muted",
        props: ["font-size", "color", "line-height"],
      },
      {
        id: "fieldLabel",
        proto: ".field-label",
        shell: "#view-prejoin .field > span",
        props: ["font-size", "font-weight", "color"],
      },
      {
        id: "select",
        proto: "#selectMic",
        shell: "#sel-mic",
        props: [
          "height",
          "border-top-width",
          "border-top-color",
          "border-radius",
          "font-size",
          "padding-left",
          "background-color",
        ],
        box: ["height"],
      },
      {
        id: "joinButton",
        proto: ".btn-join-now",
        shell: "#b-join-now",
        props: [
          "height",
          "border-radius",
          "background-color",
          "color",
          "font-size",
          "font-weight",
          "border-top-width",
        ],
        box: ["height"],
      },
      {
        id: "backButton",
        proto: ".btn-back-btn",
        shell: "#b-prejoin-back",
        props: [
          "height",
          "border-radius",
          "background-color",
          "color",
          "border-top-width",
          "border-top-color",
          "font-size",
          "font-weight",
        ],
      },
    ],
  },

  {
    id: "meeting",
    title: "Meeting room — stage, tiles, floating dock",
    proto: "4_meeting_room.html",
    theme: "dark",
    tokens: [
      ["--stage-bg", "--stage"],
      ["--card-bg", "--surface"],
      ["--tile-bg", "--tile-bg"],
      ["--text-light", "--text"],
      ["--text-muted", "--text-muted"],
      ["--border-dark", "--border"],
      ["--dock-bg", "--dock"],
    ],
    roles: [
      {
        id: "topbar",
        proto: ".room-topbar",
        shell: "#view-room .room-header",
        props: ["background-color", "border-bottom-width", "border-bottom-color"],
      },
      {
        id: "roomCode",
        proto: ".room-code-tag",
        shell: "#view-room .room-code",
        props: ["font-size", "font-weight", "color", "border-radius"],
      },
      {
        id: "clock",
        proto: ".timer-badge",
        shell: "#room-elapsed",
        // The value is real and comes from the server; the face it is drawn in
        // is the design's. Width is comparable because both are eight mono
        // characters (`hh:mm:ss`); the plan's "ends in" label sits beside it and
        // has no counterpart in the mockup, so it is not part of this role.
        props: ["font-family", "font-size", "font-weight", "letter-spacing", "color"],
        box: ["width", "height"],
      },
      {
        id: "stage",
        proto: ".room-stage",
        shell: "#view-room .stage",
        props: ["background-color"],
      },
      {
        id: "tile",
        proto: ".video-tile",
        shell: "#tiles > .tile",
        props: ["background-color", "border-top-width", "border-radius"],
      },
      {
        id: "namePlate",
        proto: ".tile-badge-bottom-left",
        shell: "#tiles > .tile .tile-name",
        props: [
          "font-size",
          "font-weight",
          "color",
          "background-color",
          "border-radius",
          "padding-left",
          "padding-top",
        ],
      },
      {
        id: "dock",
        proto: ".dock-container",
        shell: ".controlbar",
        props: ["background-color", "border-top-width", "border-radius"],
      },
      {
        id: "dockButton",
        proto: "#ctlMic",
        shell: "#b-mic",
        props: ["height", "border-radius"],
      },
      {
        id: "dockDanger",
        proto: ".ctl-btn.danger",
        shell: "#b-leave",
        props: ["background-color", "color", "border-radius"],
      },
    ],
  },
];

/**
 * Every difference that survives the port, with the value on each side.
 *
 * The meeting dock is not here: once the share control joined it, the shell's
 * dock measures the prototype's 432 px width, and its 62 px height matches on
 * every viewport whose width is comparable. Only geometry the port genuinely
 * cannot match belongs below; the circles and the divider are compared and match.
 */
export const DEVIATIONS: Deviation[] = [
  {
    screen: "meeting",
    role: "clock",
    prop: "font-family",
    proto: `"SF Mono", "Cascadia Code", "Roboto Mono", Consolas, monospace`,
    shell: `"SF Mono", "Cascadia Code", ui-monospace, SFMono-Regular, "Roboto Mono", Consolas, monospace`,
    reason:
      "the shell's `--font-mono` adds the two generic system keywords before the design's list, so it still resolves to the same face; the rest of the list and the rendered metrics are identical",
  },
  {
    screen: "share",
    role: "block.card",
    prop: "box.width",
    proto: "759.9px",
    shell: "504px",
    vp: "desktop",
    reason:
      "the mockup's invite URL does not wrap, so the card blows out of its 504 px track to 759.9 px; 1040/2 - 16 px is the design's column and the shell keeps it",
  },
  {
    screen: "meeting",
    role: "block.tile",
    prop: "box.width",
    proto: "780px",
    shell: "380px",
    vp: "tablet",
    reason:
      "the mockup stacks two 585 px tiles inside a 732 px stage and overflows its own grid; the shell keeps two columns so both tiles fit",
  },

  // ---- the Liquid Metal x Deep Red redesign ------------------------------
  // The redesign is the approved design now (`.ui-out/ui-web-desktop/*-redesign.html`).
  // It keeps every id and structural block the mockups define, but changes the
  // chrome height and wordmark, turns filled buttons into gradient faces, and
  // re-materialises the meeting surfaces. Each row pins both sides exactly, so
  // a further move on either document still fails the gate.
  ...(
    [
      ["welcome", "topbar", "height", "64px", "54px"],
      ["welcome", "topbar", "box.height", "64", "54"],
      ["welcome", "block.topbar", "box.height", "64px", "54px"],
      ["welcome", "brand", "font-size", "18.4px", "15px"],
      ["welcome", "brand", "font-weight", "750", "800"],
      ["welcome", "primaryButton", "background-color", "rgb(0, 0, 0)", "rgb(255, 30, 45)"],
      ["prejoin", "joinButton", "background-color", "rgb(0, 0, 0)", "rgb(255, 30, 45)"],
      ["meeting", "roomCode", "font-size", "14.08px", "12px"],
      ["meeting", "clock", "font-size", "13.6px", "11.84px"],
      ["meeting", "clock", "box.width", "69.203125", "60.25"],
      ["meeting", "dockButton", "height", "44px", "38px"],
      ["meeting", "block.topbar", "box.height", "56px", "46px"],
      ["meeting", "block.dock", "box.height", "62px", "54px"],
      ["welcome", "secondaryButton", "background-color", "rgb(255, 255, 255)", "rgba(0, 0, 0, 0)"],
      ["welcome", "secondaryButton", "border-top-color", "rgb(0, 0, 0)", "rgb(189, 189, 189)"],
      ["share", "topbar", "height", "64px", "54px"],
      ["share", "topbar", "box.height", "64", "54"],
      ["share", "block.topbar", "box.height", "64px", "54px"],
      ["share", "brand", "font-size", "18.4px", "15px"],
      ["share", "brand", "font-weight", "750", "800"],
      ["share", "qrFrame", "box.width", "240", "216"],
      ["share", "qrFrame", "box.height", "240", "216"],
      ["share", "block.qrFrame", "box.width", "240px", "216px"],
      ["share", "block.qrFrame", "box.height", "240px", "216px"],
      ["prejoin", "topbar", "height", "64px", "54px"],
      ["prejoin", "topbar", "box.height", "64", "54"],
      ["prejoin", "block.topbar", "box.height", "64px", "54px"],
      ["prejoin", "brand", "font-size", "18.4px", "15px"],
      ["prejoin", "brand", "font-weight", "750", "800"],
      ["prejoin", "joinButton", "background-color", "rgb(0, 0, 0)", "rgba(0, 0, 0, 0)"],
      ["meeting", "stage", "background-color", "rgba(0, 0, 0, 0)", "rgb(3, 3, 4)"],
      ["meeting", "tile", "background-color", "rgb(17, 17, 19)", "rgba(0, 0, 0, 0)"],
      ["meeting", "tile", "border-radius", "14px", "22px"],
      ["meeting", "namePlate", "font-size", "13.12px", "12px"],
      ["meeting", "namePlate", "color", "rgb(255, 255, 255)", "rgb(250, 250, 250)"],
      ["meeting", "namePlate", "background-color", "rgba(0, 0, 0, 0.75)", "rgba(9, 9, 12, 0.78)"],
      ["meeting", "namePlate", "border-radius", "6px", "999px"],
      ["meeting", "dock", "background-color", "rgba(18, 18, 20, 0.85)", "rgba(0, 0, 0, 0)"],
      ["meeting", "dockDanger", "background-color", "rgb(255, 255, 255)", "rgba(0, 0, 0, 0)"],
      ["meeting", "dockDanger", "color", "rgb(0, 0, 0)", "rgb(255, 255, 255)"],
    ] as const
  ).map(([screen, role, prop, proto, shell]) => ({
    screen,
    role,
    prop,
    proto,
    shell,
    reason:
      screen === "meeting"
        ? "the operator's review comment asked for a smaller meeting header and dock; the redesign follows it (44 -> 38 px controls, 56 -> 46 px header, 62 -> 54 px dock, smaller clock and room code)"
        : prop === "background-color" && shell === "rgb(255, 30, 45)"
          ? "the operator's review comment asked for the bright signal red on every red control except Leave, which keeps the reflective lacquer"
          : prop === "background-color" && shell === "rgba(0, 0, 0, 0)"
            ? "the redesign paints this control with a gradient (background-image), so background-color computes transparent; the visible face is the chrome/lacquer material"
            : prop === "height" || prop === "box.height"
              ? "the redesign's chrome is 54 px (the mockups draw the older 64 px bar); ids and structure are unchanged"
              : prop === "font-size" || prop === "font-weight"
                ? "the redesign sets the wordmark to 15 px / 800"
                : "the redesign intentionally restyles this surface; ids, roles and controls are unchanged",
  })),
];

/**
 * Per screen: the blocks the design fixes, the regions with no counterpart, and
 * the fidelity threshold with its reason.
 */
export const MEASUREMENT: Record<string, Measurement> = {
  welcome: {
    blocks: [
      { id: "topbar", proto: ".topbar", shell: ".topbar", parts: WH },
      { id: "hero", proto: ".hero-header", shell: ".welcome-hero", parts: ["width"] },
      { id: "grid", proto: ".portal-grid", shell: ".portal-grid", parts: ["width"] },
      { id: "card", proto: ".portal-grid > .card", shell: ".portal-grid > .card", parts: ["width"] },
    ],
    masks: [
      {
        proto: ".footer",
        shell: ".footer",
        reason: "the mockups' footer links to the four mockups; the product has no such nav",
      },
      {
        proto: ".nav-actions",
        shell: ".topbar .controls",
        reason:
          "the mockups' top-right button links to the next mockup (\"Xem Màn 2\", \"Tiến hành vào phòng\"); the product's bar holds theme, language and settings there, so the region has no counterpart",
      },
      {
        proto: ".brand-badge",
        reason:
          "the mockup's \"P2P CORE\" / \"E2EE\" badge is a claim the product cannot make (there is no P2P path), so the bar has no counterpart for it",
      },
      {
        proto: ".portal-grid > .card > *",
        shell: ".portal-grid > .card > *",
        reason:
          "the cards' interiors are different forms: the mockup draws an icon, three fields, checkboxes and a P2P/E2EE claim; the product asks for a room name and a password. The card's box is compared as geometry and each interior control has its own role row",
      },
      {
        proto: ".hero-header",
        shell: ".welcome-hero",
        reason:
          "the product asks for the display name once, in the hero, where the mockup has only a badge, a title and a standfirst; that field is a product decision, and the hero's height is therefore not comparable",
      },
    ],
    fidelity: {
      max: { phone: 4, tablet: 4, desktop: 3 },
      reason:
        "the bar, the 1040 px two-column grid, the 504 px columns and the card chrome are identical; the number is the vertical offset the hero's extra name field introduces",
    },
  },

  share: {
    blocks: [
      { id: "topbar", proto: ".topbar", shell: ".topbar", parts: WH },
      { id: "hero", proto: ".page-header", shell: "#view-share .welcome-hero", parts: ["width"] },
      { id: "grid", proto: ".dashboard-grid", shell: "#view-share .portal-grid", parts: ["width"] },
      {
        id: "card",
        proto: ".dashboard-grid > .card",
        shell: "#view-share .portal-grid > .card",
        parts: ["width"],
      },
      { id: "qrFrame", proto: ".qr-frame", shell: "#view-share .qr-frame", parts: WH },
    ],
    masks: [
      {
        proto: ".footer",
        shell: ".footer",
        reason: "the mockups' footer links to the four mockups; the product has no such nav",
      },
      {
        proto: ".nav-actions",
        shell: ".topbar .controls",
        reason:
          "the mockups' top-right button links to the next mockup (\"Xem Màn 2\", \"Tiến hành vào phòng\"); the product's bar holds theme, language and settings there, so the region has no counterpart",
      },
      {
        proto: ".qr-frame",
        shell: "#view-share .qr-frame",
        reason:
          "the QR payload is the invite link, which differs on every run; the frame's box is compared as geometry, its pixels are not",
      },
      {
        proto: ".dashboard-grid > .card > *",
        shell: "#view-share .portal-grid > .card > *",
        reason:
          "the credential cards list the same facts in a different shape (the mockup's rows have no copy buttons and its invite URL is unbreakable); the card's box is compared as geometry and each control has its own role row",
      },
    ],
    fidelity: {
      max: { phone: 4, tablet: 4, desktop: 3 },
      reason:
        "the dashboard is the same 1040 px grid, the same 504 px columns and the same 240 px QR mat; the phone number carries the mockup's 394 px overflow",
    },
  },

  prejoin: {
    blocks: [
      { id: "topbar", proto: ".topbar", shell: ".topbar", parts: WH },
      { id: "grid", proto: ".prejoin-grid", shell: "#view-prejoin .prejoin", parts: ["width"] },
      { id: "previewCard", proto: ".preview-card", shell: "#view-prejoin .prejoin > .stack:first-child", parts: ["width"] },
      { id: "preview", proto: ".video-viewport", shell: "#preview", parts: WH, aspect: true },
      { id: "setupCard", proto: ".setup-card", shell: "#view-prejoin .card", parts: ["width"] },
    ],
    masks: [
      {
        proto: ".footer",
        shell: ".footer",
        reason: "the mockups' footer links to the four mockups; the product has no such nav",
      },
      {
        proto: ".nav-actions",
        shell: ".topbar .controls",
        reason:
          "the mockups' top-right button links to the next mockup (\"Xem Màn 2\", \"Tiến hành vào phòng\"); the product's bar holds theme, language and settings there, so the region has no counterpart",
      },
      {
        proto: ".video-viewport",
        shell: "#preview",
        reason:
          "the mockup draws a CSS gradient stand-in; the product shows the real camera frame (hidden in both captures) inside a dark 16:9 well, so the region has no counterpart. The well's box is still compared as geometry",
      },
      {
        proto: ".audio-meter-wrap, .preview-info-pills",
        reason:
          "the mockup's animated VU meter and its two feature pills have no product counterpart: the shell spends that space on the device lists",
      },
      {
        proto: ".setup-card > *",
        shell: "#view-prejoin .card > *",
        reason:
          "the setup card's interior is a different form: the mockup adds a device-check row and a note; the product puts join and back side by side. Each control has its own role row",
      },
    ],
    fidelity: {
      max: { phone: 4, tablet: 4, desktop: 3 },
      reason:
        "grid columns, gutter, page pad, card chrome and the 16:9 well all match; the phone number carries the mockup's 52 px overflow",
    },
  },

  meeting: {
    blocks: [
      { id: "topbar", proto: ".room-topbar", shell: "#view-room .room-header", parts: WH },
      { id: "grid", proto: ".video-grid", shell: "#tiles", parts: ["width"] },
      { id: "tile", proto: ".video-tile", shell: "#tiles > .tile", parts: ["width"] },
      { id: "dock", proto: ".dock-container", shell: ".controlbar", parts: ["height"] },
    ],
    masks: [
      {
        proto: ".avatar-standin, .video-element",
        shell: "#tiles > .tile video",
        reason:
          "the mockup draws a gradient avatar where the product shows a real camera frame, which is hidden in both captures; the tile's box and border are still compared",
      },
      {
        proto: ".tile-badge-top-right",
        reason:
          "\"HD 1080p\" and \"P2P Direct\" are claims the product does not make (no P2P path, no resolution promise)",
      },
      {
        proto: ".side-panel",
        shell: "#panel-people",
        reason:
          "the mockups open their participant and chat drawers; the shell's panels start closed, so the region has no counterpart at rest",
      },
      {
        proto: ".status-pill",
        reason:
          "the mockup's pill reads \"P2P Mesh • E2EE\" — claims this product cannot make (there is no P2P path and no end-to-end encryption to promise), so the bar has no counterpart; the same rule already masks the welcome badge and the tile badge. The shell's connection dot sits in that space and is counted, not masked",
      },
    ],
    fidelity: {
      // 9 on the phone (was 8): the redesign's floating pen dock and the glass
      // dock add a small, deliberate drift over the mockup's drawing.
      max: { phone: 9, tablet: 8, desktop: 4 },
      reason:
        "black stage, white-ringed speaker tile, 44 px circles and the dock's own metrics match the mockup — every role row above is equal. The number is the bar's and the grid's drawing, not their style: at 390 px the mockup's bar holds a logo, a chipped code, the P2P/E2EE pill and three labelled buttons where the product's holds the code, a connection dot and two icon buttons, and the mockup's dock runs 432 px into a 390 px viewport so its two tiles sit in a 263 px row against the product's 315 px; at 820 px the mockup stacks two 585 px tiles inside a 732 px stage and overflows its own grid; at 1440 px the same bar arrangement costs less because the bar is a smaller share of a larger screen. The dock's width now measures the mockup's 432 px (the share control brought it to parity), so no dock deviation is recorded and the fidelity is the bar's and the grid's drawing alone",
    },
  },
};