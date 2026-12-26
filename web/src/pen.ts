// The pen: a floating, foldable dock and a local ink layer over the meeting
// Stage.
//
// This is not the whiteboard or the screen-annotation layer: those are shared,
// wire-backed scenes (`web/src/whiteboard.ts`, the ann section of
// `web/src/screens/room.ts`). The pen is local quick ink that stays available
// in the meeting, with one layer per surface (Stage, share session, whiteboard
// page) so strokes never leak between contexts and undo means the same thing
// wherever the user is. Nothing here goes on the network.
//
// Coordinates are normalised to the Stage (`0..1`) - or, over a share, to the
// video's rendered content rectangle - so a stroke survives a resize and stays
// locked to the picture; widths are CSS pixels and do not scale, like the
// prototype's.

import { icon, type IconName } from "./icons";
import { t } from "./i18n";

type PenTool = "pen" | "hi" | "arr" | "rect" | "txt" | "las" | "era";
type PenColor = "ink" | "silver" | "red" | "blue" | "green" | "amber";
type PenSize = 1 | 2 | 3;

interface PenPoint {
  x: number;
  y: number;
}

interface PenItem {
  tool: PenTool;
  color: PenColor;
  size: number;
  pts: PenPoint[];
  text?: string;
}

interface LaserPoint extends PenPoint {
  t: number;
}

interface PenLayer {
  items: PenItem[];
  past: PenItem[][];
  future: PenItem[][];
  laser: LaserPoint[];
}

const WIDTHS: Record<PenSize, number> = { 1: 2, 2: 3.5, 3: 6 };
const COLORS: Record<PenColor, string | null> = {
  ink: null,
  silver: "#8e8e98",
  red: "#b3121f",
  blue: "#2563eb",
  green: "#16a34a",
  amber: "#ea580c",
};
const COLOR_LABELS: Record<PenColor, string> = {
  ink: "pen.colour.ink",
  silver: "pen.colour.silver",
  red: "pen.colour.red",
  blue: "pen.colour.blue",
  green: "pen.colour.green",
  amber: "pen.colour.amber",
};
const TOOLS: { tool: PenTool; icon: IconName }[] = [
  { tool: "pen", icon: "pen" },
  { tool: "hi", icon: "highlighter" },
  { tool: "arr", icon: "arrowTool" },
  { tool: "rect", icon: "rectTool" },
  { tool: "txt", icon: "textTool" },
  { tool: "las", icon: "laser" },
  { tool: "era", icon: "eraser" },
];
const TOOL_LABELS: Record<PenTool, string> = {
  pen: "wb.pen",
  hi: "wb.highlighter",
  arr: "wb.arrow",
  rect: "wb.rect",
  txt: "wb.text",
  las: "wb.laser",
  era: "wb.eraser",
};
const LASER_TTL = 700;
const ERASER_RADIUS = 0.02;
const MAX_HISTORY = 50;

export interface PenContentRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface PenHost {
  /** The element the ink canvas covers and the dock floats inside. */
  stage: HTMLElement;
  /** Which local layer the current screen draws on. */
  surfaceKey: () => string;
  /**
   * The shared video's rendered content rectangle, in CSS px relative to the
   * Stage's padding box (the ink canvas origin), or null when nothing is
   * shared. The room derives it from the annotation layer's own geometry, so
   * the video aspect, `object-fit: contain` letterboxing, the zoom mode and
   * every resize are answered there, never re-derived here.
   */
  contentRect?: () => PenContentRect | null;
}

/**
 * The live dock's arm/disarm switch, bound by `initPen`. The dock button
 * (#b-pen) and the P shortcut both call `togglePen`, so they cannot disagree.
 */
let toggleDock: (() => void) | null = null;

/** The initialized pen's reset hook; bound by `initPen`, invoked by room. */
let resetRuntime: (() => void) | null = null;

/** Arm and show the pen dock, or disarm and hide it. Strokes stay on screen. */
export function togglePen(): void {
  toggleDock?.();
}

/**
 * Forget the pen's meeting state (AU-P3-04): disarm, close any active text
 * editor, drop the in-progress stroke, cancel the laser loop, clear every
 * surface's items and history, invalidate the static cache and repaint empty,
 * syncing `#b-pen` / the dock pressed state. The dock's position and folded
 * state are user preferences (localStorage), so they are preserved.
 */
export function resetPen(): void {
  resetRuntime?.();
}

function clamp01(v: number): number {
  return Math.max(0, Math.min(1, v));
}

function readJson<T>(key: string, fallback: T): T {
  try {
    const raw = localStorage.getItem(key);
    return raw ? (JSON.parse(raw) as T) : fallback;
  } catch {
    return fallback;
  }
}

function save(key: string, value: string): void {
  try {
    localStorage.setItem(key, value);
  } catch {
    // A locked-down profile may refuse storage; the pen still works.
  }
}

/** Mount the dock, the ink canvas and the text field inside `host.stage`. */
export function initPen(host: PenHost): void {
  const stage = host.stage;
  const canvas = document.createElement("canvas");
  canvas.id = "pen-canvas";
  canvas.className = "pen-canvas";
  canvas.setAttribute("aria-hidden", "true");
  const context = canvas.getContext("2d");
  if (!context) return;
  // A narrowed alias: the guard's narrowing does not survive into closures.
  const ctx = context;

  const layers = new Map<string, PenLayer>();
  const layerFor = (key: string): PenLayer => {
    let found = layers.get(key);
    if (!found) {
      found = { items: [], past: [], future: [], laser: [] };
      layers.set(key, found);
    }
    return found;
  };
  const layer = (): PenLayer => layerFor(host.surfaceKey());

  let tool: PenTool = "pen";
  let color: PenColor = "ink";
  let size: PenSize = 2;
  // Off until the user asks for it: the dock button (#b-pen) or the P
  // shortcut arms the layer and shows the dock; either one again puts it away.
  // The canvas sits under the stage head, the dock, the pen dock and every
  // modal, so an armed pen never takes their clicks.
  let armed = false;
  let folded = localStorage.getItem("or.pen.fold") === "1";
  const savedPos = readJson<PenPoint | null>("or.pen.pos", null);
  let pos: PenPoint =
    savedPos && Number.isFinite(savedPos.x) && Number.isFinite(savedPos.y)
      ? savedPos
      : { x: 14, y: 96 };
  let cur: PenItem | null = null;
  // The active inline text editor's cancel callback (reset closes it without
  // committing partial text).
  let cancelActiveText: (() => void) | null = null;
  // The surface the in-progress stroke started on: a share that ends
  // mid-drag must not commit the stroke into the next surface's layer.
  let curKey: string | null = null;
  // The picture rect the last pointer event mapped through (for CSS-px
  // decimation without reading layout again).
  let lastPointerRect: PenContentRect | null = null;
  let W = 1;
  let H = 1;
  // Cached theme ink (read once per theme, never per drawn item) and the
  // committed-layer static cache rebuilt only when the layer/theme/geometry
  // changes, never on pointermove.
  let inkColorCache: string | null = null;
  let staticCanvas: HTMLCanvasElement | null = null;
  let staticDirty = true;
  let lastSurface: string | null = null;
  let paintDirty = false;
  let paintRaf = 0;
  const dprNow = (): number => Math.min(window.devicePixelRatio || 1, 2);

  /** The one arm/disarm path: #b-pen, the P shortcut and Escape all use it. */
  const toggle = (): void => {
    armed = !armed;
    if (!armed) closeText();
    paint();
    // Showing the dock is the first moment its real size exists; clamp now.
    applyPos();
  };
  toggleDock = toggle;

  // -- the content rect ------------------------------------------------------
  //
  // Over a share the ink is normalised to the video's rendered picture, not
  // the Stage: the same rect the annotation layer derives in the room screen
  // (fit/contain letterboxing, the 1:1 zoom, scroll and resize included). The
  // host answers it; this module only maps through it.

  const contentRect = (): PenContentRect | null => {
    const rect = host.contentRect?.();
    if (!rect || !(rect.w > 0) || !(rect.h > 0)) return null;
    return rect;
  };

  /** Normalised ink point -> canvas CSS px, through the picture rect. */
  const toCanvas = (p: PenPoint, rect: PenContentRect | null): PenPoint =>
    rect
      ? { x: rect.x + p.x * rect.w, y: rect.y + p.y * rect.h }
      : { x: p.x * W, y: p.y * H };

  // -- the dock --------------------------------------------------------------

  const dock = document.createElement("div");
  dock.id = "pen-dock";
  dock.className = "pen-dock";
  dock.setAttribute("role", "toolbar");
  dock.setAttribute("aria-label", t("pen.title"));
  dock.setAttribute("aria-orientation", "vertical");

  const grip = document.createElement("div");
  grip.className = "pd-grip";
  grip.tabIndex = 0;
  // A named `group`, not a bare generic: ARIA 1.2 prohibits naming a generic,
  // and the grip is a keyboard-operable region rather than a button.
  grip.setAttribute("role", "group");
  grip.setAttribute("aria-label", t("pen.drag"));
  grip.title = t("pen.drag");
  grip.append(icon("grip", { size: 16 }));

  const fold = document.createElement("button");
  fold.type = "button";
  fold.className = "pd-fold";
  fold.dataset.penFold = "";
  fold.setAttribute("aria-label", t("pen.fold"));
  fold.setAttribute("aria-expanded", String(!folded));
  fold.append(icon("chevronDown", { size: 14 }));
  grip.append(fold);
  dock.append(grip);

  const body = document.createElement("div");
  body.className = "pd-body";

  const button = (
    data: Record<string, string>,
    iconName: IconName,
    label: string,
    cls = "pd-btn",
  ): HTMLButtonElement => {
    const b = document.createElement("button");
    b.type = "button";
    b.className = cls;
    for (const [key, value] of Object.entries(data)) b.dataset[key] = value;
    b.setAttribute("aria-label", label);
    b.title = label;
    b.append(icon(iconName, { size: 15 }));
    return b;
  };

  const tools = document.createElement("div");
  tools.className = "pd-grid";
  for (const entry of TOOLS) {
    tools.append(button({ penTool: entry.tool }, entry.icon, t(TOOL_LABELS[entry.tool])));
  }
  body.append(tools);

  const sizes = document.createElement("div");
  sizes.className = "pd-row";
  for (const n of [1, 2, 3] as const) {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "pd-size";
    b.dataset.penSize = String(n);
    const label = t(n === 1 ? "wb.thin" : n === 2 ? "wb.medium" : "wb.thick");
    b.setAttribute("aria-label", label);
    b.title = label;
    const dot = document.createElement("i");
    const px = 2 + n * 2;
    dot.style.width = `${px}px`;
    dot.style.height = `${px}px`;
    b.append(dot);
    sizes.append(b);
  }
  body.append(sizes);

  const swatches = document.createElement("div");
  swatches.className = "pd-grid sw";
  for (const key of Object.keys(COLORS) as PenColor[]) {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "pd-swatch";
    b.dataset.penColor = key;
    const label = t(COLOR_LABELS[key]);
    b.setAttribute("aria-label", label);
    b.title = label;
    const dot = document.createElement("i");
    dot.style.background = COLORS[key] ?? "var(--text)";
    b.append(dot);
    swatches.append(b);
  }
  body.append(swatches);

  const actions = document.createElement("div");
  actions.className = "pd-grid";
  actions.append(
    button({ penAction: "undo" }, "undo", t("wb.undo")),
    button({ penAction: "redo" }, "redo", t("wb.redo")),
    button({ penAction: "clear" }, "trash", t("wb.clearMine")),
  );
  body.append(actions);
  dock.append(body);

  const textHost = document.createElement("div");
  textHost.className = "pen-text-host";

  stage.append(canvas, dock, textHost);
  dock.classList.toggle("fold", folded);

  // In fullscreen the ink layer lives inside `#tiles` (the fullscreen element)
  // so pen/annotation stay usable there; windowed it lives on the Stage.
  const fullscreenTiles = (): HTMLElement | null => {
    const fs = document.fullscreenElement;
    return fs instanceof HTMLElement && fs.id === "tiles" ? fs : null;
  };
  const layerHost = (): HTMLElement => fullscreenTiles() ?? stage;
  const syncMount = (): void => {
    const target = layerHost();
    if (canvas.parentElement !== target || dock.parentElement !== target || textHost.parentElement !== target) {
      target.append(canvas, dock, textHost);
    }
  };

  // -- sizing and placement --------------------------------------------------

  const applyPos = (): void => {
    // Clamp for *display only*: initPen runs at boot while #view-room is
    // hidden (W=H=1, dock 0x0), and writing the clamped value back would
    // permanently rewrite a saved position to the origin before the room is
    // ever shown. The stored pos is only ever changed by the drag itself.
    if (W <= 1 || H <= 1 || dock.offsetWidth === 0 || dock.offsetHeight === 0) {
      dock.style.left = `${pos.x}px`;
      dock.style.top = `${pos.y}px`;
      return;
    }
    const left = Math.max(0, Math.min(pos.x, W - dock.offsetWidth));
    const top = Math.max(0, Math.min(pos.y, H - dock.offsetHeight));
    dock.style.left = `${left}px`;
    dock.style.top = `${top}px`;
  };

  const resize = (): void => {
    const host = canvas.parentElement instanceof HTMLElement ? canvas.parentElement : stage;
    const rect = host.getBoundingClientRect();
    const nextW = Math.max(1, rect.width);
    const nextH = Math.max(1, rect.height);
    // AU-P3-04: after reset the backing store is intentionally 0x0 until the
    // pen is armed (or the room re-opens); do not reallocate it here.
    if (!armed && canvas.width === 0) {
      W = nextW;
      H = nextH;
      applyPos();
      return;
    }
    const dpr = dprNow();
    const pw = Math.max(1, Math.round(nextW * dpr));
    const ph = Math.max(1, Math.round(nextH * dpr));
    let changed = W !== nextW || H !== nextH;
    W = nextW;
    H = nextH;
    if (canvas.width !== pw) {
      canvas.width = pw;
      changed = true;
    }
    if (canvas.height !== ph) {
      canvas.height = ph;
      changed = true;
    }
    if (changed) staticDirty = true;
    applyPos();
    redraw();
  };
  let resizeRaf = 0;
  const scheduleResize = (): void => {
    if (resizeRaf) return;
    resizeRaf = requestAnimationFrame(() => {
      resizeRaf = 0;
      resize();
    });
  };
  new ResizeObserver(scheduleResize).observe(stage);
  const tilesEl = document.getElementById("tiles");
  if (tilesEl) new ResizeObserver(scheduleResize).observe(tilesEl);
  window.addEventListener("resize", scheduleResize);
  document.addEventListener("fullscreenchange", () => {
    syncMount();
    staticDirty = true;
    scheduleResize();
  });

  // -- drag ------------------------------------------------------------------

  let drag: {
    px: number;
    py: number;
    x: number;
    y: number;
    w: number;
    h: number;
    vw: number;
    vh: number;
    visX: number;
    visY: number;
    live: PenPoint | null;
  } | null = null;
  const clampDock = (
    d: { w: number; h: number; vw: number; vh: number },
    rawX: number,
    rawY: number,
  ): PenPoint => {
    if (d.vw <= 1 || d.vh <= 1 || d.w === 0 || d.h === 0) return { x: rawX, y: rawY };
    return {
      x: Math.max(0, Math.min(rawX, d.vw - d.w)),
      y: Math.max(0, Math.min(rawY, d.vh - d.h)),
    };
  };
  grip.addEventListener("pointerdown", (e) => {
    if ((e.target as HTMLElement).closest("[data-pen-fold]")) return;
    if (e.button !== 0) return;
    grip.setPointerCapture(e.pointerId);
    // Snapshot everything the drag needs once: pointermove never reads layout.
    drag = {
      px: e.clientX,
      py: e.clientY,
      x: pos.x,
      y: pos.y,
      w: dock.offsetWidth,
      h: dock.offsetHeight,
      vw: W,
      vh: H,
      visX: dock.offsetLeft,
      visY: dock.offsetTop,
      live: null,
    };
    grip.classList.add("dragging");
  });
  grip.addEventListener("pointermove", (e) => {
    if (!drag) return;
    const rawX = drag.x + (e.clientX - drag.px);
    const rawY = drag.y + (e.clientY - drag.py);
    const shown = clampDock(drag, rawX, rawY);
    drag.live = shown;
    dock.style.transform = `translate3d(${shown.x - drag.visX}px, ${shown.y - drag.visY}px, 0)`;
  });
  const endDrag = (): void => {
    if (!drag) return;
    const d = drag;
    drag = null;
    grip.classList.remove("dragging");
    dock.style.transform = "";
    if (d.live !== null) {
      pos = d.live;
      dock.style.left = `${pos.x}px`;
      dock.style.top = `${pos.y}px`;
    }
    save("or.pen.pos", JSON.stringify(pos));
  };
  grip.addEventListener("pointerup", endDrag);
  grip.addEventListener("pointercancel", endDrag);
  grip.addEventListener("keydown", (e) => {
    const step = e.shiftKey ? 24 : 8;
    const moves: Record<string, PenPoint> = {
      ArrowLeft: { x: -step, y: 0 },
      ArrowRight: { x: step, y: 0 },
      ArrowUp: { x: 0, y: -step },
      ArrowDown: { x: 0, y: step },
    };
    const move = moves[e.key];
    if (!move) return;
    e.preventDefault();
    pos = { x: pos.x + move.x, y: pos.y + move.y };
    applyPos();
    save("or.pen.pos", JSON.stringify(pos));
  });

  fold.addEventListener("click", () => {
    folded = !folded;
    dock.classList.toggle("fold", folded);
    fold.setAttribute("aria-expanded", String(!folded));
    save("or.pen.fold", folded ? "1" : "0");
    applyPos();
  });

  // -- state painting --------------------------------------------------------

  const paint = (): void => {
    if (armed && canvas.width === 0) resize();
    canvas.classList.toggle("armed", armed);
    dock.classList.toggle("pen-open", armed);
    document.getElementById("b-pen")?.setAttribute("aria-pressed", String(armed));
    dock.querySelectorAll<HTMLElement>("[data-pen-tool]").forEach((el) => {
      el.setAttribute("aria-pressed", String(armed && el.dataset.penTool === tool));
    });
    dock.querySelectorAll<HTMLElement>("[data-pen-size]").forEach((el) => {
      el.setAttribute("aria-pressed", String(Number(el.dataset.penSize) === size));
    });
    dock.querySelectorAll<HTMLElement>("[data-pen-color]").forEach((el) => {
      el.setAttribute("aria-pressed", String(el.dataset.penColor === color));
    });
    dock.dataset.tool = tool;
    dock.dataset.armed = String(armed);
  };

  const setTool = (next: PenTool): void => {
    if (armed && tool === next) {
      armed = false;
    } else {
      tool = next;
      armed = true;
    }
    if (tool !== "txt") closeText();
    paint();
  };

  // -- history ---------------------------------------------------------------

  const pushHistory = (l: PenLayer): void => {
    l.past.push([...l.items]);
    if (l.past.length > MAX_HISTORY) l.past.shift();
    l.future.length = 0;
  };
  const undo = (): void => {
    const l = layer();
    const prev = l.past.pop();
    if (!prev) return;
    l.future.push([...l.items]);
    l.items = prev;
    staticDirty = true;
    redraw();
  };
  const redo = (): void => {
    const l = layer();
    const next = l.future.pop();
    if (!next) return;
    l.past.push([...l.items]);
    l.items = next;
    staticDirty = true;
    redraw();
  };
  const clear = (): void => {
    const l = layer();
    if (l.items.length === 0) return;
    pushHistory(l);
    l.items = [];
    staticDirty = true;
    redraw();
  };

  // -- eraser ----------------------------------------------------------------

  const itemHits = (item: PenItem, p: PenPoint): boolean => {
    if (item.tool === "txt") {
      const at = item.pts[0];
      return at ? Math.hypot(at.x - p.x, at.y - p.y) <= ERASER_RADIUS * 2 : false;
    }
    for (let i = 1; i < item.pts.length; i++) {
      const a = item.pts[i - 1];
      const b = item.pts[i];
      if (a && b && segDist(a, b, p) <= ERASER_RADIUS) return true;
    }
    const only = item.pts[0];
    return only ? Math.hypot(only.x - p.x, only.y - p.y) <= ERASER_RADIUS : false;
  };

  const segDist = (a: PenPoint, b: PenPoint, p: PenPoint): number => {
    const abx = b.x - a.x;
    const aby = b.y - a.y;
    const len = abx * abx + aby * aby;
    if (len <= 1e-9) return Math.hypot(a.x - p.x, a.y - p.y);
    const t = Math.max(0, Math.min(1, ((p.x - a.x) * abx + (p.y - a.y) * aby) / len));
    return Math.hypot(a.x + abx * t - p.x, a.y + aby * t - p.y);
  };

  const erase = (p: PenPoint, deferred = false): void => {
    const l = layer();
    for (let i = l.items.length - 1; i >= 0; i--) {
      const item = l.items[i];
      if (item && itemHits(item, p)) {
        pushHistory(l);
        l.items.splice(i, 1);
        staticDirty = true;
        if (deferred) requestPaint();
        else redraw();
        return;
      }
    }
  };

  // -- text ------------------------------------------------------------------

  const closeText = (): void => {
    textHost.replaceChildren();
  };

  const openText = (p: PenPoint): void => {
    closeText();
    const input = document.createElement("input");
    input.className = "pen-text";
    input.placeholder = t("wb.textPlaceholder");
    const at = toCanvas(p, contentRect());
    input.style.left = `${at.x}px`;
    input.style.top = `${at.y}px`;
    textHost.append(input);
    input.focus();
    let finished = false;
    const finish = (commit: boolean): void => {
      if (finished) return;
      finished = true;
      cancelActiveText = null;
      const value = input.value.trim();
      if (commit && value) {
        const l = layer();
        pushHistory(l);
        l.items.push({
          tool: "txt",
          color,
          size: WIDTHS[size],
          pts: [{ x: p.x, y: p.y }],
          text: value.slice(0, 500),
        });
        staticDirty = true;
      }
      closeText();
      redraw();
    };
    cancelActiveText = () => finish(false);
    input.addEventListener("keydown", (e) => {
      e.stopPropagation();
      if (e.key === "Enter") finish(true);
      else if (e.key === "Escape") finish(false);
    });
    input.addEventListener("blur", () => finish(true));
  };

  // -- drawing ---------------------------------------------------------------

  const inkColor = (): string => {
    if (inkColorCache === null) {
      inkColorCache =
        getComputedStyle(document.documentElement).getPropertyValue("--text").trim() || "#09090b";
    }
    return inkColorCache;
  };

  const drawItem = (c: CanvasRenderingContext2D, item: PenItem, rect: PenContentRect | null): void => {
    const pts = item.pts.map((p) => toCanvas(p, rect));
    const first = pts[0];
    if (!first) return;
    const isHi = item.tool === "hi";
    const base = COLORS[item.color] ?? inkColor();
    c.save();
    c.strokeStyle = base;
    c.fillStyle = base;
    c.lineWidth = isHi ? item.size * 4 : item.size;
    c.lineCap = isHi ? "butt" : "round";
    c.lineJoin = "round";
    c.globalAlpha = isHi ? 0.32 : 1;
    switch (item.tool) {
      case "pen":
      case "hi": {
        if (pts.length === 1) {
          c.beginPath();
          c.arc(first.x, first.y, Math.max(1, c.lineWidth / 2), 0, Math.PI * 2);
          c.fill();
          break;
        }
        c.beginPath();
        c.moveTo(first.x, first.y);
        for (const p of pts.slice(1)) c.lineTo(p.x, p.y);
        c.stroke();
        break;
      }
      case "arr": {
        const last = pts.at(-1) ?? first;
        c.beginPath();
        c.moveTo(first.x, first.y);
        c.lineTo(last.x, last.y);
        c.stroke();
        const dx = last.x - first.x;
        const dy = last.y - first.y;
        const len = Math.hypot(dx, dy);
        if (len > 1) {
          const ux = dx / len;
          const uy = dy / len;
          const wing = Math.min(len * 0.18, 18) + 4;
          const bx = last.x - ux * wing;
          const by = last.y - uy * wing;
          c.beginPath();
          c.moveTo(bx - uy * wing * 0.5, by + ux * wing * 0.5);
          c.lineTo(last.x, last.y);
          c.lineTo(bx + uy * wing * 0.5, by - ux * wing * 0.5);
          c.stroke();
        }
        break;
      }
      case "rect": {
        const last = pts.at(-1) ?? first;
        c.strokeRect(
          Math.min(first.x, last.x),
          Math.min(first.y, last.y),
          Math.abs(last.x - first.x),
          Math.abs(last.y - first.y),
        );
        break;
      }
      case "txt": {
        c.globalAlpha = 1;
        c.font = '600 18px "Inter", system-ui, sans-serif';
        c.fillText(item.text ?? "", first.x, first.y);
        break;
      }
      case "las":
      case "era":
        break;
    }
    c.restore();
  };

  const drawLaser = (rect: PenContentRect | null): void => {
    const now = performance.now();
    const pts = layer().laser;
    ctx.save();
    ctx.strokeStyle = "#dc2626";
    ctx.lineWidth = 3;
    ctx.lineCap = "round";
    for (let i = 1; i < pts.length; i++) {
      const a = pts[i - 1];
      const b = pts[i];
      if (!a || !b) continue;
      const age = now - b.t;
      if (age >= LASER_TTL) continue;
      const pa = toCanvas(a, rect);
      const pb = toCanvas(b, rect);
      ctx.globalAlpha = 1 - age / LASER_TTL;
      ctx.beginPath();
      ctx.moveTo(pa.x, pa.y);
      ctx.lineTo(pb.x, pb.y);
      ctx.stroke();
    }
    ctx.restore();
  };

  function redraw(): void {
    paintDirty = false;
    if (paintRaf) {
      cancelAnimationFrame(paintRaf);
      paintRaf = 0;
    }
    // AU-P3-04: a released 0x0 backing store is never repainted/reallocated
    // until the next resize/arm brings the canvas back.
    if (canvas.width === 0 || canvas.height === 0) return;
    const rect = contentRect();
    const key = host.surfaceKey();
    if (!staticCanvas) staticCanvas = document.createElement("canvas");
    if (staticCanvas.width !== canvas.width || staticCanvas.height !== canvas.height) {
      staticCanvas.width = canvas.width;
      staticCanvas.height = canvas.height;
      staticDirty = true;
    }
    if (lastSurface !== key) {
      lastSurface = key;
      staticDirty = true;
    }
    if (staticDirty) {
      const sctx = staticCanvas.getContext("2d");
      if (sctx) {
        sctx.setTransform(1, 0, 0, 1, 0, 0);
        sctx.clearRect(0, 0, staticCanvas.width, staticCanvas.height);
        const dpr = dprNow();
        sctx.setTransform(dpr, 0, 0, dpr, 0, 0);
        for (const item of layer().items) drawItem(sctx, item, rect);
        sctx.setTransform(1, 0, 0, 1, 0, 0);
      }
      staticDirty = false;
    }
    // Committed ink: blit the static cache 1:1 in device pixels, then paint
    // only the live stroke and fading laser on top.
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.clearRect(0, 0, canvas.width, canvas.height);
    ctx.drawImage(staticCanvas, 0, 0);
    const dpr = dprNow();
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    if (cur) drawItem(ctx, cur, rect);
    drawLaser(rect);
    ctx.setTransform(1, 0, 0, 1, 0, 0);
  }

  /** One coalesced live repaint per frame for pointermove. */
  function requestPaint(): void {
    paintDirty = true;
    if (!paintRaf) {
      paintRaf = requestAnimationFrame(() => {
        paintRaf = 0;
        if (paintDirty) redraw();
      });
    }
  }

  let laserRaf = 0;
  const laserFrame = (): void => {
    laserRaf = 0;
    const now = performance.now();
    // Prune every layer, not just the current one: a surface visited and left
    // would otherwise keep its stale trails forever.
    let alive = false;
    for (const l of layers.values()) {
      l.laser = l.laser.filter((p) => now - p.t < LASER_TTL);
      alive ||= l.laser.length > 0;
    }
    redraw();
    if (alive) laserRaf = requestAnimationFrame(laserFrame);
  };
  const addLaser = (p: PenPoint): void => {
    layer().laser.push({ ...p, t: performance.now() });
    if (!laserRaf) laserRaf = requestAnimationFrame(laserFrame);
  };

  // -- pointer ---------------------------------------------------------------

  const pointOf = (e: PointerEvent): PenPoint | null => {
    const r = canvas.getBoundingClientRect();
    const cx = e.clientX - r.left;
    const cy = e.clientY - r.top;
    const rect = contentRect();
    lastPointerRect = rect;
    if (!rect) {
      return {
        x: clamp01(cx / Math.max(1, r.width)),
        y: clamp01(cy / Math.max(1, r.height)),
      };
    }
    const x = (cx - rect.x) / rect.w;
    const y = (cy - rect.y) / rect.h;
    // The letterbox is not part of the shared picture. Mapping a point there
    // would clamp it onto the picture's edge and pile ink on that edge, so it
    // is rejected instead.
    if (x < 0 || x > 1 || y < 0 || y > 1) return null;
    return { x, y };
  };

  /** Distance in canvas CSS pixels, using the rect from the same event. */
  const cssDist = (a: PenPoint, b: PenPoint): number => {
    const rect = lastPointerRect;
    if (rect) return Math.hypot((b.x - a.x) * rect.w, (b.y - a.y) * rect.h);
    return Math.hypot((b.x - a.x) * W, (b.y - a.y) * H);
  };

  canvas.addEventListener("pointerdown", (e) => {
    if (!armed || e.button !== 0) return;
    const p = pointOf(e);
    if (!p) return;
    e.preventDefault();
    canvas.setPointerCapture(e.pointerId);
    if (tool === "era") {
      erase(p);
    } else if (tool === "txt") {
      openText(p);
    } else if (tool === "las") {
      addLaser(p);
    } else {
      curKey = host.surfaceKey();
      cur = { tool, color, size: WIDTHS[size], pts: [p] };
      redraw();
    }
  });

  canvas.addEventListener("pointermove", (e) => {
    if (!armed) return;
    const p = pointOf(e);
    if (!p) return;
    if (e.buttons === 1 && tool === "era") {
      erase(p, true);
      return;
    }
    if (e.buttons === 1 && tool === "las") {
      addLaser(p);
      return;
    }
    if (!cur) return;
    if (cur.tool === "pen" || cur.tool === "hi") {
      const last = cur.pts.at(-1);
      // 2 CSS px distance decimation; live repaint is rAF-coalesced.
      if (!last || cssDist(last, p) >= 2) cur.pts.push(p);
    } else {
      const start = cur.pts[0];
      if (start) cur.pts = [start, p];
    }
    requestPaint();
  });

  const finishStroke = (e?: PointerEvent): void => {
    if (!cur) return;
    // The final moved point is committed synchronously, even when the whole
    // down -> move -> up sequence landed inside one frame.
    if (e) {
      const p = pointOf(e);
      if (p) {
        const last = cur.pts.at(-1);
        if (cur.tool === "pen" || cur.tool === "hi") {
          if (!last || cssDist(last, p) > 0.01) cur.pts.push(p);
        } else {
          const start = cur.pts[0];
          if (start) cur.pts = [start, p];
        }
      }
    }
    const item = cur;
    cur = null;
    const start = item.pts[0];
    const end = item.pts.at(-1);
    const degenerate =
      (item.tool === "arr" || item.tool === "rect") &&
      (!start || !end || Math.hypot(end.x - start.x, end.y - start.y) < 0.002);
    if (!degenerate) {
      const l = layerFor(curKey ?? host.surfaceKey());
      pushHistory(l);
      l.items.push(item);
      staticDirty = true;
    }
    curKey = null;
    redraw();
  };
  canvas.addEventListener("pointerup", (e) => finishStroke(e));
  canvas.addEventListener("pointercancel", (e) => finishStroke(e));

  // -- dock clicks -----------------------------------------------------------

  dock.addEventListener("click", (e) => {
    const el = (e.target as HTMLElement).closest<HTMLElement>(
      "[data-pen-tool],[data-pen-size],[data-pen-color],[data-pen-action]",
    );
    if (!el) return;
    const data = el.dataset;
    if (data.penTool) {
      setTool(data.penTool as PenTool);
    } else if (data.penSize) {
      size = Number(data.penSize) as PenSize;
      paint();
    } else if (data.penColor) {
      color = data.penColor as PenColor;
      paint();
    } else if (data.penAction === "undo") {
      undo();
    } else if (data.penAction === "redo") {
      redo();
    } else if (data.penAction === "clear") {
      clear();
    }
  });

  // -- keyboard --------------------------------------------------------------

  window.addEventListener("keydown", (e) => {
    const target = e.target as HTMLElement | null;
    if (target && /INPUT|SELECT|TEXTAREA/.test(target.tagName)) return;
    if (document.body.dataset.view !== "view-room") return;
    const key = e.key.toLowerCase();
    if (e.ctrlKey || e.metaKey) {
      if (key === "z") {
        e.preventDefault();
        if (e.shiftKey) redo();
        else undo();
      } else if (key === "y") {
        e.preventDefault();
        redo();
      }
      return;
    }
    if (e.altKey) return;
    const byKey: Record<string, PenTool> = { h: "hi", e: "era", t: "txt" };
    if (key === "p") {
      // The same switch as the dock button: on shows the dock, off hides it.
      e.preventDefault();
      toggle();
      return;
    }
    const next = byKey[key];
    if (next) setTool(next);
    else if (e.key === "Escape" && armed) toggle();
  });

  // The picture rect moves under the ink on a resize, a Fit/1:1 switch or a
  // scroll of the share tile; the strokes are normalised, so the committed
  // static cache is invalidated and repainted to keep them locked to the
  // video content.
  const invalidateAndRedraw = (): void => {
    staticDirty = true;
    redraw();
  };
  document.addEventListener("or:stagerect", invalidateAndRedraw);
  stage.addEventListener("scroll", invalidateAndRedraw, { capture: true, passive: true });

  // A light/dark switch recolours existing ink: the strokes store a symbolic
  // colour, and `redraw` resolves it against the new tokens.
  document.addEventListener("or:theme", () => {
    inkColorCache = null;
    staticDirty = true;
    redraw();
  });

  // Re-label on a language switch: the dock's text is all in labels/tooltips.
  document.addEventListener("or:lang", () => {
    dock.querySelectorAll<HTMLElement>("[data-pen-size]").forEach((el) => {
      const n = Number(el.dataset.penSize);
      const label = t(n === 1 ? "wb.thin" : n === 2 ? "wb.medium" : "wb.thick");
      el.setAttribute("aria-label", label);
      el.title = label;
    });
    dock.querySelectorAll<HTMLElement>("[data-pen-color]").forEach((el) => {
      const key = el.dataset.penColor as PenColor | undefined;
      if (!key) return;
      const label = t(COLOR_LABELS[key]);
      el.setAttribute("aria-label", label);
      el.title = label;
    });
    dock.setAttribute("aria-label", t("pen.title"));
    grip.setAttribute("aria-label", t("pen.drag"));
    grip.title = t("pen.drag");
    fold.setAttribute("aria-label", t("pen.fold"));
    dock.querySelectorAll<HTMLElement>("[data-pen-tool]").forEach((el) => {
      const key = el.dataset.penTool as PenTool | undefined;
      if (!key) return;
      const label = t(TOOL_LABELS[key]);
      el.setAttribute("aria-label", label);
      el.title = label;
    });
    const actionKeys: Record<string, string> = {
      undo: "wb.undo",
      redo: "wb.redo",
      clear: "wb.clearMine",
    };
    dock.querySelectorAll<HTMLElement>("[data-pen-action]").forEach((el) => {
      const action = el.dataset.penAction;
      if (!action) return;
      const label = t(actionKeys[action] ?? action);
      el.setAttribute("aria-label", label);
      el.title = label;
    });
  });

  /** AU-P3-04: wipe every surface's ink/history; keep dock position + fold. */
  const reset = (): void => {
    armed = false;
    cancelActiveText?.();
    cancelActiveText = null;
    closeText();
    cur = null;
    curKey = null;
    if (laserRaf) {
      cancelAnimationFrame(laserRaf);
      laserRaf = 0;
    }
    if (paintRaf) {
      cancelAnimationFrame(paintRaf);
      paintRaf = 0;
    }
    paintDirty = false;
    drag = null;
    grip.classList.remove("dragging");
    dock.style.transform = "";
    layers.clear();
    staticDirty = true;
    lastSurface = null;
    // AU-P3-04: release the backing stores (leaving the room must not keep
    // them warm for the next meeting). The canvas is re-sized on arm.
    if (staticCanvas) {
      staticCanvas.width = 0;
      staticCanvas.height = 0;
      staticCanvas = null;
    }
    canvas.width = 0;
    canvas.height = 0;
    W = 1;
    H = 1;
    paint();
    applyPos();
  };
  resetRuntime = reset;

  resize();
  paint();
}
