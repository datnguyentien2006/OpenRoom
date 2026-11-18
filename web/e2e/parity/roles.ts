// What the parity gate compares, and what it deliberately does not.
//
// The four documents in `docs/ui/prototype/` are standalone mockups: Vietnamese
// copy, a different DOM, and controls the product does not have. A raw page
// diff would measure the language and the missing features, not the design. So
// the gate compares four things that *are* meant to be identical, and records
// everything else as a declared deviation with the observed values:
//
//   1. design tokens      the palette and the shape scale, by name
//   2. computed style     per role, at three viewports
//   3. geometry           the width/height of the roles whose box is the design
//   4. pixel diff         text and media suppressed, as a drift baseline
//
// A deviation is not a waiver. Each entry pins the exact value on both sides, so
// if either document moves the gate fails and the deviation has to be
// re-declared. Tolerances are stated once here and are not adjusted per role.
//
// Boxes: only heights that come from the design (a bar, an input, a button) are
// compared. Widths are not, and neither is any box the content sizes, because
// the prototypes have no responsive layout at all: a 390 px viewport still gets
// a 759.86 px dashboard column and 418 px pre-join tracks, so the prototype
// overflows horizontally where the shell reflows. Comparing those boxes would
// measure the mockups' missing breakpoints, not the design.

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
 * Only the meeting dock is declared: its buttons carry labels, which is why
 * they are rectangles at 52 px rather than the prototypes' 44 px circles. A
 * label is the only affordance a monochrome dock has, and it is what lets the
 * a11y sweep name every control.
 */
export const DEVIATIONS: Deviation[] = [
  {
    screen: "meeting",
    role: "dockButton",
    prop: "height",
    proto: "44px",
    shell: "52px",
    reason: "the dock's controls are labelled, so they are taller than the prototypes' icon-only circles",
  },
  {
    screen: "meeting",
    role: "dockButton",
    prop: "border-radius",
    proto: "50%",
    shell: "10px",
    reason: "a labelled button is a rounded rectangle; a circle cannot hold a label",
  },
  {
    screen: "meeting",
    role: "dockDanger",
    prop: "border-radius",
    proto: "50%",
    shell: "10px",
    reason: "a labelled button is a rounded rectangle; a circle cannot hold a label",
  },
];