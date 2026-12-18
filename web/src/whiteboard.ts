// Whiteboard wire codec (Wave 4): the TypeScript mirror of
// `openroom_proto::canvas` (crates/openroom-proto/src/canvas.rs).
//
// Envelope: [version=1, opcode, body], every multi-byte integer
// little-endian. Channel pairing is exact and checked before any body
// byte is trusted: 0x20-0x23 (laser move/broadcast, stroke
// delta/broadcast) ride `or-rt`; the 0x01 canvas resync form, 0x24-0x2D
// and 0x2E ride `or-rel`. Decoders validate length, version, opcode,
// channel, ranges and UTF-8 and NEVER throw on malformed input: they
// return { ok: false, error } (or null via tryDecodeCanvasMessage).
// Encoders validate the same ranges and throw RangeError on misuse -
// they are only ever fed locally constructed values the UI has already
// clamped/simplified, so a throw there is a programming error, not a
// wire event.
//
// This module also carries the pure geometry the room screen draws with:
// the 16:9 letterbox transform (the same fit_contain math as
// openroom-client-core's canvas::content), the live-sample filter and
// the commit-time RDP simplification (canvas::simplify), and the
// eraser hit-test over committed objects. No DOM lives here.

/* -- constants (pinned to the Rust contract) ------------------------------- */

export const PROTOCOL_VERSION = 1;
export const MAX_WHITEBOARD_PAGES = 10;
export const MAX_STROKE_POINTS = 512;
export const MAX_DELTA_POINTS = 64;
export const MAX_TEXT_BYTES = 500;
export const MAX_SNAPSHOT_CHUNK_BYTES = 32768;
export const MAX_SNAPSHOT_CHUNKS = 64;
export const MIN_STYLE_WIDTH_BP = 15;
export const MAX_STYLE_WIDTH_BP = 400;
export const MIN_TEXT_FONT_SIZE_BP = 8;
export const MAX_TEXT_FONT_SIZE_BP = 400;

/** Minimum distance (normalised units) between kept live samples. */
export const MIN_SAMPLE_DIST = 0.0015;
/** First Ramer-Douglas-Peucker epsilon tried at commit. */
export const INITIAL_EPSILON = 0.0012;
/** Laser trails older than this are fully faded (ms). */
export const LASER_FADE_MS = 700;

/** Cap on points held for one in-progress remote stroke (mirrors the Rust scene). */
export const MAX_LIVE_STROKE_POINTS = 8192;

/** Orphaned live strokes expire this long after their last delta. */
export const LIVE_STROKE_TTL_MS = 5000;
/** Points kept in one laser trail. */
export const LASER_TRAIL_POINTS = 16;

export const OP_RESYNC_REQUEST = 0x01;
export const OP_LASER_MOVE = 0x20;
export const OP_LASER_BROADCAST = 0x21;
export const OP_STROKE_DELTA = 0x22;
export const OP_STROKE_DELTA_BROADCAST = 0x23;
export const OP_BOARD_CONTROL = 0x24;
export const OP_BOARD_STATE_BROADCAST = 0x25;
export const OP_OBJECT_COMMIT = 0x26;
export const OP_OBJECT_COMMIT_BROADCAST = 0x27;
export const OP_OBJECT_ERASE = 0x28;
export const OP_OBJECT_ERASE_BROADCAST = 0x29;
export const OP_BOARD_CLEAR = 0x2a;
export const OP_BOARD_CLEAR_BROADCAST = 0x2b;
export const OP_ANNOTATION_CONTROL = 0x2c;
export const OP_ANNOTATION_STATE_BROADCAST = 0x2d;
export const OP_BOARD_SNAPSHOT_CHUNK = 0x2e;

/** The whiteboard domain byte of the canvas resync request. */
export const RESYNC_DOMAIN_WHITEBOARD = 1;
/** The screen-annotation domain byte of the canvas resync request. */
export const RESYNC_DOMAIN_SCREEN_ANNOTATION = 2;

export type CanvasChannel = "or-rt" | "or-rel";

/** The channel an opcode belongs to, or null when it is not a canvas opcode. */
export function channelForOpcode(opcode: number): CanvasChannel | null {
  switch (opcode) {
    case OP_LASER_MOVE:
    case OP_LASER_BROADCAST:
    case OP_STROKE_DELTA:
    case OP_STROKE_DELTA_BROADCAST:
      return "or-rt";
    case OP_RESYNC_REQUEST:
    case OP_BOARD_CONTROL:
    case OP_BOARD_STATE_BROADCAST:
    case OP_OBJECT_COMMIT:
    case OP_OBJECT_COMMIT_BROADCAST:
    case OP_OBJECT_ERASE:
    case OP_OBJECT_ERASE_BROADCAST:
    case OP_BOARD_CLEAR:
    case OP_BOARD_CLEAR_BROADCAST:
    case OP_ANNOTATION_CONTROL:
    case OP_ANNOTATION_STATE_BROADCAST:
    case OP_BOARD_SNAPSHOT_CHUNK:
      return "or-rel";
    default:
      return null;
  }
}

/* -- wire shapes ------------------------------------------------------------ */

/** A point in canvas-normalised coordinates, each axis quantised to u16. */
export interface NormPoint {
  x: number;
  y: number;
}

/** Tag 1 carries a whiteboard page (0..9); tag 2 a share-session id. */
export type CanvasScope =
  | { kind: "whiteboard"; page: number }
  | { kind: "screenAnnotation"; shareSession: number };

export function pageScope(page: number): CanvasScope {
  return { kind: "whiteboard", page };
}

/** The page of a whiteboard scope, or null for a screen-annotation scope. */
export function scopePage(scope: CanvasScope): number | null {
  return scope.kind === "whiteboard" ? scope.page : null;
}

/** Stroke colour (`0xRRGGBBAA`) and width in basis points of the longer side. */
export interface StrokeStyle {
  colorRgba: number;
  widthBp: number;
}

export const TOOL = { pen: 1, highlighter: 2, arrow: 3, rect: 4, text: 5 } as const;
export type ToolKind = (typeof TOOL)[keyof typeof TOOL];
export type FreehandTool = typeof TOOL.pen | typeof TOOL.highlighter;

/** The drawable payload of one committed object (discriminator 1..5). */
export type CanvasObjectData =
  | { kind: "freehand"; tool: FreehandTool; style: StrokeStyle; points: NormPoint[] }
  | { kind: "arrow"; style: StrokeStyle; start: NormPoint; end: NormPoint }
  | { kind: "rect"; style: StrokeStyle; min: NormPoint; max: NormPoint }
  | { kind: "text"; colorRgba: number; fontSizeBp: number; pos: NormPoint; text: string };

/** A room-level board control action (`0x24`): 1-3 carry no arg, 4 a page, 5 an allow flag. */
export type BoardAction =
  | { kind: "open" }
  | { kind: "close" }
  | { kind: "addPage" }
  | { kind: "selectPage"; page: number }
  | { kind: "setAllowParticipantsDraw"; allow: boolean };

/** 1 = clear mine, 2 = clear the whole page, 3 = clear viewers (annotation). */
export type ClearMode = 1 | 2 | 3;
export const CLEAR_MINE: ClearMode = 1;
export const CLEAR_PAGE: ClearMode = 2;
export const CLEAR_VIEWERS: ClearMode = 3;

/** The annotation-layer control (`0x2C`): may viewers annotate the share. */
export interface AnnControl {
  allowViewersAnnotate: boolean;
}

/** The presenter's annotation state (`0x2D`) for one share session. */
export interface AnnState {
  active: boolean;
  shareSession: number;
  presenterId: bigint;
  allowViewersAnnotate: boolean;
  revision: bigint;
}

export type CanvasMsg =
  | { type: "laserMove"; scope: CanvasScope; x: number; y: number }
  | { type: "laserBroadcast"; scope: CanvasScope; senderId: bigint; seq: number; x: number; y: number }
  | {
      type: "strokeDelta";
      scope: CanvasScope;
      localSeq: number;
      tool: FreehandTool;
      style: StrokeStyle;
      isStart: boolean;
      points: NormPoint[];
    }
  | {
      type: "strokeDeltaBroadcast";
      scope: CanvasScope;
      author: bigint;
      localSeq: number;
      tool: FreehandTool;
      style: StrokeStyle;
      isStart: boolean;
      points: NormPoint[];
    }
  | { type: "resyncRequest"; domain: number }
  | { type: "boardControl"; action: BoardAction }
  | {
      type: "boardStateBroadcast";
      open: boolean;
      activePage: number;
      pageCount: number;
      ownerId: bigint;
      allowParticipantsDraw: boolean;
      revision: bigint;
    }
  | { type: "objectCommit"; scope: CanvasScope; localSeq: number; data: CanvasObjectData }
  | {
      type: "objectCommitBroadcast";
      scope: CanvasScope;
      author: bigint;
      localSeq: number;
      zOrder: bigint;
      revision: bigint;
      data: CanvasObjectData;
    }
  | { type: "objectErase"; scope: CanvasScope; targetAuthor: bigint; targetSeq: number }
  | {
      type: "objectEraseBroadcast";
      scope: CanvasScope;
      targetAuthor: bigint;
      targetSeq: number;
      revision: bigint;
    }
  | { type: "boardClear"; scope: CanvasScope; clearMode: ClearMode }
  | {
      type: "boardClearBroadcast";
      scope: CanvasScope;
      clearMode: ClearMode;
      actorId: bigint;
      revision: bigint;
    }
  | ({ type: "annotationControl" } & AnnControl)
  | ({ type: "annotationStateBroadcast" } & AnnState)
  | {
      type: "boardSnapshotChunk";
      snapshotId: number;
      revision: bigint;
      chunkIdx: number;
      totalChunks: number;
      payload: Uint8Array;
    };

/** One committed object as the room keeps it: identity plus payload. */
export interface CommittedObject {
  author: bigint;
  localSeq: number;
  zOrder: bigint;
  page: number;
  data: CanvasObjectData;
}

/** The durable identity key of one object: `${author}:${localSeq}`. */
export function objectKey(author: bigint, localSeq: number): string {
  return `${author.toString()}:${localSeq}`;
}

/* -- quantisation ------------------------------------------------------------ */

function quantizeCoordinate(value: number): number {
  if (Number.isNaN(value) || value <= 0) return 0;
  if (value >= 1) return 65535;
  return Math.round(value * 65535);
}

/** Build a quantised point from normalised floats (clamped; NaN maps to 0). */
export function quantizePoint(nx: number, ny: number): NormPoint {
  return { x: quantizeCoordinate(nx), y: quantizeCoordinate(ny) };
}

/** The normalised floats a quantised point stands for. */
export function normFloat(p: NormPoint): { x: number; y: number } {
  return { x: p.x / 65535, y: p.y / 65535 };
}

/** `0xRRGGBBAA` as a CSS colour. */
export function rgbaCss(colorRgba: number): string {
  const r = (colorRgba >>> 24) & 0xff;
  const g = (colorRgba >>> 16) & 0xff;
  const b = (colorRgba >>> 8) & 0xff;
  const a = colorRgba & 0xff;
  return `rgba(${r},${g},${b},${(a / 255).toFixed(3)})`;
}

/* -- letterbox transform (client-core canvas::content) ----------------------- */

export const WHITEBOARD_ASPECT = 16 / 9;

export interface ContentRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

/**
 * Fit the largest centred rectangle of ratio `aspect` inside a
 * `viewportW` x `viewportH` box. A non-positive/non-finite aspect falls
 * back to 16:9; a non-positive viewport yields a degenerate rect whose
 * conversions all refuse.
 */
export function fitContain(viewportW: number, viewportH: number, aspect: number = WHITEBOARD_ASPECT): ContentRect {
  const ratio = Number.isFinite(aspect) && aspect > 0 ? aspect : WHITEBOARD_ASPECT;
  if (!(viewportW > 0) || !(viewportH > 0)) return { x: 0, y: 0, w: 0, h: 0 };
  let w: number;
  let h: number;
  if (viewportW / viewportH >= ratio) {
    w = viewportH * ratio;
    h = viewportH;
  } else {
    w = viewportW;
    h = viewportW / ratio;
  }
  return { x: (viewportW - w) / 2, y: (viewportH - h) / 2, w, h };
}

export function rectDegenerate(rect: ContentRect): boolean {
  return !(rect.w > 0) || !(rect.h > 0) || !Number.isFinite(rect.w) || !Number.isFinite(rect.h);
}

/**
 * Screen pixels to a quantised canvas point. Positions outside the rect
 * (the letterbox margins included) refuse with null - a click in the
 * margin must never draw at x = 0.
 */
export function screenToNorm(rect: ContentRect, px: number, py: number): NormPoint | null {
  if (rectDegenerate(rect) || !Number.isFinite(px) || !Number.isFinite(py)) return null;
  const nx = (px - rect.x) / rect.w;
  const ny = (py - rect.y) / rect.h;
  if (!(nx >= 0 && nx <= 1) || !(ny >= 0 && ny <= 1)) return null;
  return quantizePoint(nx, ny);
}

/** A quantised canvas point to screen pixels (degenerate rect: its origin). */
export function normToScreen(rect: ContentRect, p: NormPoint): { x: number; y: number } {
  const f = normFloat(p);
  return { x: rect.x + f.x * rect.w, y: rect.y + f.y * rect.h };
}

/* -- live filtering + commit simplification (canvas::simplify) --------------- */

function floatDistance(a: { x: number; y: number }, b: { x: number; y: number }): number {
  const dx = a.x - b.x;
  const dy = a.y - b.y;
  return Math.sqrt(dx * dx + dy * dy);
}

/** Whether `p` earns a place after `last` in the live stream. */
export function sampleKept(last: NormPoint | null, p: NormPoint): boolean {
  if (last === null) return true;
  return floatDistance(normFloat(p), normFloat(last)) >= MIN_SAMPLE_DIST;
}

/** Ramer-Douglas-Peucker over normalised points; endpoints always kept. */
export function rdp(points: readonly NormPoint[], epsilon: number): NormPoint[] {
  if (points.length <= 2) return [...points];
  const eps = Number.isNaN(epsilon) || epsilon < 0 ? 0 : epsilon;
  const floats = points.map(normFloat);
  const keep = new Array<boolean>(points.length).fill(false);
  keep[0] = true;
  keep[points.length - 1] = true;
  const stack: Array<[number, number]> = [[0, points.length - 1]];
  while (stack.length > 0) {
    const pair = stack.pop();
    if (!pair) break;
    const [first, last] = pair;
    if (last <= first + 1) continue;
    const a = floats[first] as { x: number; y: number };
    const b = floats[last] as { x: number; y: number };
    const dx = b.x - a.x;
    const dy = b.y - a.y;
    const segLen2 = dx * dx + dy * dy;
    let maxD = -1;
    let maxI = first;
    for (let i = first + 1; i < last; i++) {
      const p = floats[i] as { x: number; y: number };
      const d =
        segLen2 <= Number.EPSILON
          ? floatDistance(p, a)
          : Math.abs(dx * (p.y - a.y) - dy * (p.x - a.x)) / Math.sqrt(segLen2);
      if (d > maxD) {
        maxD = d;
        maxI = i;
      }
    }
    if (maxD > eps) {
      keep[maxI] = true;
      stack.push([first, maxI]);
      stack.push([maxI, last]);
    }
  }
  return points.filter((_, i) => keep[i] as boolean);
}

/**
 * Simplify a finished stroke for commit: RDP from INITIAL_EPSILON,
 * epsilon x1.5 per pass until it fits MAX_STROKE_POINTS.
 */
export function simplifyCommit(points: readonly NormPoint[]): NormPoint[] {
  if (points.length <= 1) return [...points];
  let eps = INITIAL_EPSILON;
  let out = rdp(points, eps);
  let steps = 0;
  while (out.length > MAX_STROKE_POINTS && steps < 80) {
    eps *= 1.5;
    out = rdp(points, eps);
    steps += 1;
  }
  if (out.length > MAX_STROKE_POINTS) {
    const first = points[0] as NormPoint;
    const last = points[points.length - 1] as NormPoint;
    out = [first, last];
  }
  return out;
}

/* -- eraser hit-test ---------------------------------------------------------- */

// Distances are measured in aspect space (x stretched by 16/9) so the
// eraser disc and the stroke widths stay isotropic on a 16:9 sheet.
function aspectPt(p: NormPoint): { x: number; y: number } {
  const f = normFloat(p);
  return { x: f.x * WHITEBOARD_ASPECT, y: f.y };
}

function pointSegmentDistance(p: { x: number; y: number }, a: { x: number; y: number }, b: { x: number; y: number }): number {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const len2 = dx * dx + dy * dy;
  if (len2 <= Number.EPSILON) return floatDistance(p, a);
  let t = ((p.x - a.x) * dx + (p.y - a.y) * dy) / len2;
  t = Math.max(0, Math.min(1, t));
  return floatDistance(p, { x: a.x + t * dx, y: a.y + t * dy });
}

type Pt = { x: number; y: number };

/** A stroke width in normalised units: `width_bp / 10_000`, never aspect-scaled. */
function strokeWidthNorm(style: StrokeStyle): number {
  return style.widthBp / 10000;
}

/** The hit threshold, mirroring the Rust core: `max(radius, width / 2)`. */
function hitThreshold(radius: number, style: StrokeStyle): number {
  return Math.max(radius, strokeWidthNorm(style) / 2);
}

/** Arrowhead wing tips, the exact geometry of the Rust core's hit tester
 * (wings 30 degrees back from the tip direction, ~18% of the shaft,
 * clamped to [1.5 widths, 45%]). */
function arrowheadWings(start: Pt, end: Pt, widthNorm: number): [Pt, Pt] {
  const dx = end.x - start.x;
  const dy = end.y - start.y;
  const len = Math.sqrt(dx * dx + dy * dy);
  if (len <= Number.EPSILON) return [end, end];
  const ux = dx / len;
  const uy = dy / len;
  const nx = -uy;
  const ny = ux;
  const wingLen =
    len < widthNorm * 2 ? len * 0.45 : Math.min(Math.max(len * 0.18, widthNorm * 1.5), len * 0.45);
  const cos30 = 0.8660254;
  const sin30 = 0.5;
  const bx = -cos30 * ux;
  const by = -cos30 * uy;
  return [
    { x: end.x + wingLen * (bx + sin30 * nx), y: end.y + wingLen * (by + sin30 * ny) },
    { x: end.x + wingLen * (bx - sin30 * nx), y: end.y + wingLen * (by - sin30 * ny) },
  ];
}

/** The conservative AABB reject, mirroring the Rust core. */
function outsideExpandedAabb(p: Pt, pts: readonly Pt[], expand: number): boolean {
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const q of pts) {
    minX = Math.min(minX, q.x);
    minY = Math.min(minY, q.y);
    maxX = Math.max(maxX, q.x);
    maxY = Math.max(maxY, q.y);
  }
  return p.x < minX - expand || p.x > maxX + expand || p.y < minY - expand || p.y > maxY + expand;
}

function objectHit(data: CanvasObjectData, p: NormPoint, radius: number): boolean {
  const pa = aspectPt(p);
  switch (data.kind) {
    case "freehand": {
      const limit = hitThreshold(radius, data.style);
      const pts = data.points.map(aspectPt);
      if (pts.length === 1) return floatDistance(pa, pts[0] as { x: number; y: number }) <= limit;
      for (let i = 0; i + 1 < pts.length; i++) {
        if (pointSegmentDistance(pa, pts[i] as { x: number; y: number }, pts[i + 1] as { x: number; y: number }) <= limit) {
          return true;
        }
      }
      return false;
    }
    case "arrow": {
      const limit = hitThreshold(radius, data.style);
      const s = aspectPt(data.start);
      const e = aspectPt(data.end);
      const [w1, w2] = arrowheadWings(s, e, strokeWidthNorm(data.style));
      if (outsideExpandedAabb(pa, [s, e, w1, w2], limit)) return false;
      if (floatDistance(s, e) <= Number.EPSILON) return floatDistance(pa, e) <= limit;
      return (
        pointSegmentDistance(pa, s, e) <= limit ||
        pointSegmentDistance(pa, e, w1) <= limit ||
        pointSegmentDistance(pa, e, w2) <= limit
      );
    }
    case "rect": {
      // Edges only: the interior of a rectangle is not a hit.
      const limit = hitThreshold(radius, data.style);
      const c1 = aspectPt(data.min);
      const c2 = aspectPt(data.max);
      const x1 = Math.min(c1.x, c2.x);
      const x2 = Math.max(c1.x, c2.x);
      const y1 = Math.min(c1.y, c2.y);
      const y2 = Math.max(c1.y, c2.y);
      const corners: Array<{ x: number; y: number }> = [
        { x: x1, y: y1 },
        { x: x2, y: y1 },
        { x: x2, y: y2 },
        { x: x1, y: y2 },
      ];
      for (let i = 0; i < 4; i++) {
        const a = corners[i] as { x: number; y: number };
        const b = corners[(i + 1) % 4] as { x: number; y: number };
        if (pointSegmentDistance(pa, a, b) <= limit) return true;
      }
      return false;
    }
    case "text": {
      // Exactly the Rust core's estimate: pos is the top-left, each line is
      // font_norm tall, the widest line is chars x font x 0.6 in normalised x
      // (aspect-corrected), expanded by the eraser radius.
      if (data.text.length === 0) return false;
      const font = data.fontSizeBp / 10000;
      const lines = data.text.split("\n");
      const maxChars = Math.max(0, ...lines.map((line) => [...line].length));
      const pos = aspectPt(data.pos);
      const widthCorr = maxChars * font * 0.6 * WHITEBOARD_ASPECT;
      const heightCorr = lines.length * font;
      return (
        pa.x >= pos.x - radius &&
        pa.x <= pos.x + widthCorr + radius &&
        pa.y >= pos.y - radius &&
        pa.y <= pos.y + heightCorr + radius
      );
    }
  }
}

/**
 * The topmost object under `p`, scanning `objectsDesc` in reverse z order
 * (callers pass objects sorted by descending zOrder). `radius` is the
 * eraser radius in normalised (y) units.
 */
export function hitTestObject<T extends { data: CanvasObjectData }>(
  objectsDesc: readonly T[],
  p: NormPoint,
  radius = 0.01,
): T | null {
  for (const obj of objectsDesc) {
    if (objectHit(obj.data, p, radius)) return obj;
  }
  return null;
}

/* -- snapshot payload stream --------------------------------------------------- */

/** Pack whole canvas messages as u16-LE length-prefixed stream bytes. */
export function encodeSnapshotPayload(messages: readonly Uint8Array[]): Uint8Array {
  const scratch = new DataView(new ArrayBuffer(2));
  const out: number[] = [];
  for (const msg of messages) {
    if (msg.length > 0xffff) throw new RangeError(`snapshot message too long: ${msg.length}`);
    scratch.setUint16(0, msg.length, true);
    out.push(scratch.getUint8(0), scratch.getUint8(1));
    for (const byte of msg) out.push(byte);
  }
  return Uint8Array.from(out);
}

/**
 * Unpack a snapshot payload stream. Stops at the first malformed entry
 * (truncated length, overrun, or a message that fails canvas decode)
 * and returns what decoded cleanly before it. Never throws.
 */
export function parseSnapshotPayload(payload: Uint8Array): CanvasMsg[] | null {
  const out: CanvasMsg[] = [];
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  let offset = 0;
  while (offset + 2 <= payload.length) {
    const len = view.getUint16(offset, true);
    offset += 2;
    if (len === 0 || offset + len > payload.length) return null;
    const decoded = decodeCanvasMessage("or-rel", payload.subarray(offset, offset + len));
    // Any malformed frame refuses the whole stream: a partially applied
    // snapshot would be a silently truncated board.
    if (!decoded.ok) return null;
    out.push(decoded.msg);
    offset += len;
  }
  // A trailing fragment is a truncated stream, not a short one.
  if (offset !== payload.length) return null;
  return out;
}

/* -- decoder ------------------------------------------------------------------- */

export type DecodeResult = { ok: true; msg: CanvasMsg } | { ok: false; error: string };

class DecodeFailure extends Error {
  constructor(code: string) {
    super(code);
  }
}

function fail(code: string): never {
  throw new DecodeFailure(code);
}

/** Bounds-checked cursor over one message body (offset past the 2-byte header). */
class Reader {
  private readonly view: DataView;
  private pos: number;

  constructor(bytes: Uint8Array) {
    this.view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    this.pos = 0;
  }

  private take(n: number): void {
    if (n < 0 || this.pos + n > this.view.byteLength) fail("BadLength");
    this.pos += n;
  }

  byte(): number {
    this.take(1);
    return this.view.getUint8(this.pos - 1);
  }

  u16le(): number {
    this.take(2);
    return this.view.getUint16(this.pos - 2, true);
  }

  u32le(): number {
    this.take(4);
    return this.view.getUint32(this.pos - 4, true);
  }

  u64le(): bigint {
    this.take(8);
    return this.view.getBigUint64(this.pos - 8, true);
  }

  bytes(n: number): Uint8Array {
    this.take(n);
    const start = this.pos - n;
    return new Uint8Array(this.view.buffer, this.view.byteOffset + start, n).slice();
  }

  finish(): void {
    if (this.pos !== this.view.byteLength) fail("TrailingBytes");
  }
}

function readScope(r: Reader): CanvasScope {
  const tag = r.byte();
  if (tag === 1) return { kind: "whiteboard", page: r.byte() };
  if (tag === 2) return { kind: "screenAnnotation", shareSession: r.u32le() };
  return fail("BadScope");
}

function checkWhiteboardPage(scope: CanvasScope): void {
  if (scope.kind === "whiteboard" && scope.page >= MAX_WHITEBOARD_PAGES) fail("BadPage");
}

function readStyle(r: Reader): StrokeStyle {
  const colorRgba = r.u32le();
  const widthBp = r.u16le();
  if (widthBp < MIN_STYLE_WIDTH_BP || widthBp > MAX_STYLE_WIDTH_BP) fail("BadStyle");
  return { colorRgba, widthBp };
}

function readPoint(r: Reader): NormPoint {
  return { x: r.u16le(), y: r.u16le() };
}

function readPoints(r: Reader, max: number): NormPoint[] {
  const count = r.u16le();
  if (count === 0 || count > max) fail("BadPointCount");
  const points: NormPoint[] = [];
  for (let i = 0; i < count; i++) points.push(readPoint(r));
  return points;
}

function readFlag(r: Reader): boolean {
  const v = r.byte();
  if (v === 0) return false;
  if (v === 1) return true;
  return fail("BadFlag");
}

function readFreehandTool(r: Reader): FreehandTool {
  const v = r.byte();
  if (v === TOOL.pen) return TOOL.pen;
  if (v === TOOL.highlighter) return TOOL.highlighter;
  return fail("BadTool");
}

function readObjectData(r: Reader): CanvasObjectData {
  const disc = r.byte();
  switch (disc) {
    case TOOL.pen:
    case TOOL.highlighter: {
      const style = readStyle(r);
      const points = readPoints(r, MAX_STROKE_POINTS);
      return { kind: "freehand", tool: disc as FreehandTool, style, points };
    }
    case TOOL.arrow: {
      const style = readStyle(r);
      const start = readPoint(r);
      const end = readPoint(r);
      return { kind: "arrow", style, start, end };
    }
    case TOOL.rect: {
      const style = readStyle(r);
      const min = readPoint(r);
      const max = readPoint(r);
      return { kind: "rect", style, min, max };
    }
    case TOOL.text: {
      const colorRgba = r.u32le();
      const fontSizeBp = r.u16le();
      if (fontSizeBp < MIN_TEXT_FONT_SIZE_BP || fontSizeBp > MAX_TEXT_FONT_SIZE_BP) fail("BadStyle");
      const pos = readPoint(r);
      const textLen = r.u16le();
      if (textLen === 0 || textLen > MAX_TEXT_BYTES) fail("BadText");
      const raw = r.bytes(textLen);
      let text: string;
      try {
        text = new TextDecoder("utf-8", { fatal: true }).decode(raw);
      } catch {
        return fail("BadText");
      }
      for (const ch of text) {
        const cp = ch.codePointAt(0) as number;
        const control = cp < 0x20 || (cp >= 0x7f && cp <= 0x9f);
        if (control && cp !== 0x0a) fail("BadText");
      }
      return { kind: "text", colorRgba, fontSizeBp, pos, text };
    }
    default:
      return fail("BadTool");
  }
}

function readClearMode(r: Reader): ClearMode {
  const v = r.byte();
  if (v === CLEAR_MINE) return CLEAR_MINE;
  if (v === CLEAR_PAGE) return CLEAR_PAGE;
  if (v === CLEAR_VIEWERS) return CLEAR_VIEWERS;
  return fail("BadFlag");
}

/**
 * Validate, then decode, one canvas payload that arrived on `channel`.
 * The check order mirrors the Rust decoder: length, version, opcode,
 * channel, then the body field by field with exact-length and
 * trailing-byte refusals. Malformed input is a result, never a throw.
 */
export function decodeCanvasMessage(channel: CanvasChannel, data: Uint8Array | ArrayBuffer): DecodeResult {
  try {
    const bytes = data instanceof Uint8Array ? data : new Uint8Array(data);
    if (bytes.length < 2) fail("TooShort");
    if (bytes[0] !== PROTOCOL_VERSION) fail("BadVersion");
    const opcode = bytes[1] as number;
    const expected = channelForOpcode(opcode);
    if (expected === null) fail("UnknownOpcode");
    if (channel !== expected) fail("WrongChannel");
    const r = new Reader(bytes.subarray(2));
    switch (opcode) {
      case OP_LASER_MOVE: {
        const scope = readScope(r);
        checkWhiteboardPage(scope);
        const x = r.u16le();
        const y = r.u16le();
        r.finish();
        return { ok: true, msg: { type: "laserMove", scope, x, y } };
      }
      case OP_LASER_BROADCAST: {
        const scope = readScope(r);
        checkWhiteboardPage(scope);
        const senderId = r.u64le();
        const seq = r.u32le();
        const x = r.u16le();
        const y = r.u16le();
        r.finish();
        return { ok: true, msg: { type: "laserBroadcast", scope, senderId, seq, x, y } };
      }
      case OP_STROKE_DELTA: {
        const scope = readScope(r);
        checkWhiteboardPage(scope);
        const localSeq = r.u32le();
        const tool = readFreehandTool(r);
        const style = readStyle(r);
        const isStart = readFlag(r);
        const points = readPoints(r, MAX_DELTA_POINTS);
        r.finish();
        return { ok: true, msg: { type: "strokeDelta", scope, localSeq, tool, style, isStart, points } };
      }
      case OP_STROKE_DELTA_BROADCAST: {
        const scope = readScope(r);
        checkWhiteboardPage(scope);
        const author = r.u64le();
        const localSeq = r.u32le();
        const tool = readFreehandTool(r);
        const style = readStyle(r);
        const isStart = readFlag(r);
        const points = readPoints(r, MAX_DELTA_POINTS);
        r.finish();
        return {
          ok: true,
          msg: { type: "strokeDeltaBroadcast", scope, author, localSeq, tool, style, isStart, points },
        };
      }
      case OP_RESYNC_REQUEST: {
        const domain = r.byte();
        // Domain 2 is the screen-annotation layer; the whiteboard (domain 1)
        // is the only other domain decode accepts.
        if (domain !== RESYNC_DOMAIN_WHITEBOARD && domain !== RESYNC_DOMAIN_SCREEN_ANNOTATION) fail("BadFlag");
        r.finish();
        return { ok: true, msg: { type: "resyncRequest", domain } };
      }
      case OP_BOARD_CONTROL: {
        const actionByte = r.byte();
        let action: BoardAction;
        if (actionByte === 1) action = { kind: "open" };
        else if (actionByte === 2) action = { kind: "close" };
        else if (actionByte === 3) action = { kind: "addPage" };
        else if (actionByte === 4) {
          const page = r.byte();
          if (page >= MAX_WHITEBOARD_PAGES) fail("BadPage");
          action = { kind: "selectPage", page };
        } else if (actionByte === 5) {
          action = { kind: "setAllowParticipantsDraw", allow: readFlag(r) };
        } else {
          return fail("BadFlag");
        }
        r.finish();
        return { ok: true, msg: { type: "boardControl", action } };
      }
      case OP_BOARD_STATE_BROADCAST: {
        const open = readFlag(r);
        const activePage = r.byte();
        const pageCount = r.byte();
        const ownerId = r.u64le();
        const allowParticipantsDraw = readFlag(r);
        const revision = r.u64le();
        if (pageCount === 0 || pageCount > MAX_WHITEBOARD_PAGES) fail("BadPage");
        if (activePage >= pageCount) fail("BadPage");
        r.finish();
        return {
          ok: true,
          msg: { type: "boardStateBroadcast", open, activePage, pageCount, ownerId, allowParticipantsDraw, revision },
        };
      }
      case OP_OBJECT_COMMIT: {
        const scope = readScope(r);
        checkWhiteboardPage(scope);
        const localSeq = r.u32le();
        const data = readObjectData(r);
        r.finish();
        return { ok: true, msg: { type: "objectCommit", scope, localSeq, data } };
      }
      case OP_OBJECT_COMMIT_BROADCAST: {
        const scope = readScope(r);
        checkWhiteboardPage(scope);
        const author = r.u64le();
        const localSeq = r.u32le();
        const zOrder = r.u64le();
        const revision = r.u64le();
        const data = readObjectData(r);
        r.finish();
        return {
          ok: true,
          msg: { type: "objectCommitBroadcast", scope, author, localSeq, zOrder, revision, data },
        };
      }
      case OP_OBJECT_ERASE: {
        const scope = readScope(r);
        checkWhiteboardPage(scope);
        const targetAuthor = r.u64le();
        const targetSeq = r.u32le();
        r.finish();
        return { ok: true, msg: { type: "objectErase", scope, targetAuthor, targetSeq } };
      }
      case OP_OBJECT_ERASE_BROADCAST: {
        const scope = readScope(r);
        checkWhiteboardPage(scope);
        const targetAuthor = r.u64le();
        const targetSeq = r.u32le();
        const revision = r.u64le();
        r.finish();
        return { ok: true, msg: { type: "objectEraseBroadcast", scope, targetAuthor, targetSeq, revision } };
      }
      case OP_BOARD_CLEAR: {
        const scope = readScope(r);
        checkWhiteboardPage(scope);
        const clearMode = readClearMode(r);
        r.finish();
        return { ok: true, msg: { type: "boardClear", scope, clearMode } };
      }
      case OP_BOARD_CLEAR_BROADCAST: {
        const scope = readScope(r);
        checkWhiteboardPage(scope);
        const clearMode = readClearMode(r);
        const actorId = r.u64le();
        const revision = r.u64le();
        r.finish();
        return { ok: true, msg: { type: "boardClearBroadcast", scope, clearMode, actorId, revision } };
      }
      case OP_BOARD_SNAPSHOT_CHUNK: {
        const snapshotId = r.u32le();
        const revision = r.u64le();
        const chunkIdx = r.u16le();
        const totalChunks = r.u16le();
        const payloadLen = r.u16le();
        if (totalChunks === 0 || totalChunks > MAX_SNAPSHOT_CHUNKS) fail("BadChunks");
        if (chunkIdx >= totalChunks) fail("BadChunks");
        if (payloadLen > MAX_SNAPSHOT_CHUNK_BYTES) fail("BadChunks");
        const payload = r.bytes(payloadLen);
        r.finish();
        return {
          ok: true,
          msg: { type: "boardSnapshotChunk", snapshotId, revision, chunkIdx, totalChunks, payload },
        };
      }
      case OP_ANNOTATION_CONTROL: {
        const allowViewersAnnotate = readFlag(r);
        r.finish();
        return { ok: true, msg: { type: "annotationControl", allowViewersAnnotate } };
      }
      case OP_ANNOTATION_STATE_BROADCAST: {
        const active = readFlag(r);
        const shareSession = r.u32le();
        const presenterId = r.u64le();
        const allowViewersAnnotate = readFlag(r);
        const revision = r.u64le();
        // An active annotation layer must name the share it belongs to.
        if (active && shareSession === 0) fail("BadFlag");
        r.finish();
        return {
          ok: true,
          msg: { type: "annotationStateBroadcast", active, shareSession, presenterId, allowViewersAnnotate, revision },
        };
      }
      default:
        return fail("UnknownOpcode");
    }
  } catch (error) {
    if (error instanceof DecodeFailure) return { ok: false, error: error.message };
    return { ok: false, error: "BadLength" };
  }
}

/** The decoded message, or null on any malformed input. Never throws. */
export function tryDecodeCanvasMessage(channel: CanvasChannel, data: Uint8Array | ArrayBuffer): CanvasMsg | null {
  const decoded = decodeCanvasMessage(channel, data);
  return decoded.ok ? decoded.msg : null;
}

/* -- encoder ------------------------------------------------------------------- */

class Writer {
  private readonly bytes: number[] = [];
  private readonly scratch = new DataView(new ArrayBuffer(8));

  get length(): number {
    return this.bytes.length;
  }

  byte(v: number): void {
    this.bytes.push(v & 0xff);
  }

  u16le(v: number): void {
    this.scratch.setUint16(0, v & 0xffff, true);
    this.bytes.push(this.scratch.getUint8(0), this.scratch.getUint8(1));
  }

  u32le(v: number): void {
    this.scratch.setUint32(0, v >>> 0, true);
    for (let i = 0; i < 4; i++) this.bytes.push(this.scratch.getUint8(i));
  }

  u64le(v: bigint): void {
    this.scratch.setBigUint64(0, v & 0xffffffffffffffffn, true);
    for (let i = 0; i < 8; i++) this.bytes.push(this.scratch.getUint8(i));
  }

  raw(data: Uint8Array): void {
    for (const b of data) this.bytes.push(b);
  }

  finish(): Uint8Array {
    return Uint8Array.from(this.bytes);
  }
}

function begin(w: Writer, opcode: number): void {
  w.byte(PROTOCOL_VERSION);
  w.byte(opcode);
}

function checkPage(page: number): void {
  if (!Number.isInteger(page) || page < 0 || page >= MAX_WHITEBOARD_PAGES) {
    throw new RangeError(`whiteboard page out of range: ${page}`);
  }
}

function pushScope(w: Writer, scope: CanvasScope): void {
  if (scope.kind === "whiteboard") {
    checkPage(scope.page);
    w.byte(1);
    w.byte(scope.page);
  } else {
    w.byte(2);
    w.u32le(scope.shareSession);
  }
}

function checkStyle(style: StrokeStyle): void {
  if (style.widthBp < MIN_STYLE_WIDTH_BP || style.widthBp > MAX_STYLE_WIDTH_BP) {
    throw new RangeError(`style width out of range: ${style.widthBp}`);
  }
}

function pushStyle(w: Writer, style: StrokeStyle): void {
  checkStyle(style);
  w.u32le(style.colorRgba);
  w.u16le(style.widthBp);
}

function pushPoint(w: Writer, p: NormPoint): void {
  w.u16le(p.x);
  w.u16le(p.y);
}

function pushPoints(w: Writer, points: readonly NormPoint[], max: number): void {
  if (points.length === 0 || points.length > max) {
    throw new RangeError(`point count out of range: ${points.length} (max ${max})`);
  }
  w.u16le(points.length);
  for (const p of points) pushPoint(w, p);
}

function pushObjectData(w: Writer, data: CanvasObjectData): void {
  switch (data.kind) {
    case "freehand":
      w.byte(data.tool);
      pushStyle(w, data.style);
      pushPoints(w, data.points, MAX_STROKE_POINTS);
      return;
    case "arrow":
      w.byte(TOOL.arrow);
      pushStyle(w, data.style);
      pushPoint(w, data.start);
      pushPoint(w, data.end);
      return;
    case "rect":
      w.byte(TOOL.rect);
      pushStyle(w, data.style);
      pushPoint(w, data.min);
      pushPoint(w, data.max);
      return;
    case "text": {
      const encoded = new TextEncoder().encode(data.text);
      if (encoded.length === 0 || encoded.length > MAX_TEXT_BYTES) {
        throw new RangeError(`text byte length out of range: ${encoded.length}`);
      }
      if (data.fontSizeBp < MIN_TEXT_FONT_SIZE_BP || data.fontSizeBp > MAX_TEXT_FONT_SIZE_BP) {
        throw new RangeError(`text font size out of range: ${data.fontSizeBp}`);
      }
      w.byte(TOOL.text);
      w.u32le(data.colorRgba);
      w.u16le(data.fontSizeBp);
      pushPoint(w, data.pos);
      w.u16le(encoded.length);
      w.raw(encoded);
      return;
    }
  }
}

/**
 * Encode one canvas message to its exact wire bytes ([ver, opcode, body],
 * little-endian). Throws RangeError on out-of-range fields; callers feed
 * it only values they have already clamped (page, counts, style, text).
 */
export function encodeCanvasMessage(msg: CanvasMsg): Uint8Array {
  const w = new Writer();
  switch (msg.type) {
    case "laserMove":
      begin(w, OP_LASER_MOVE);
      pushScope(w, msg.scope);
      w.u16le(msg.x);
      w.u16le(msg.y);
      break;
    case "laserBroadcast":
      begin(w, OP_LASER_BROADCAST);
      pushScope(w, msg.scope);
      w.u64le(msg.senderId);
      w.u32le(msg.seq);
      w.u16le(msg.x);
      w.u16le(msg.y);
      break;
    case "strokeDelta":
      begin(w, OP_STROKE_DELTA);
      pushScope(w, msg.scope);
      w.u32le(msg.localSeq);
      w.byte(msg.tool);
      pushStyle(w, msg.style);
      w.byte(msg.isStart ? 1 : 0);
      pushPoints(w, msg.points, MAX_DELTA_POINTS);
      break;
    case "strokeDeltaBroadcast":
      begin(w, OP_STROKE_DELTA_BROADCAST);
      pushScope(w, msg.scope);
      w.u64le(msg.author);
      w.u32le(msg.localSeq);
      w.byte(msg.tool);
      pushStyle(w, msg.style);
      w.byte(msg.isStart ? 1 : 0);
      pushPoints(w, msg.points, MAX_DELTA_POINTS);
      break;
    case "resyncRequest":
      begin(w, OP_RESYNC_REQUEST);
      w.byte(msg.domain);
      break;
    case "boardControl": {
      begin(w, OP_BOARD_CONTROL);
      const a = msg.action;
      if (a.kind === "open") w.byte(1);
      else if (a.kind === "close") w.byte(2);
      else if (a.kind === "addPage") w.byte(3);
      else if (a.kind === "selectPage") {
        checkPage(a.page);
        w.byte(4);
        w.byte(a.page);
      } else {
        w.byte(5);
        w.byte(a.allow ? 1 : 0);
      }
      break;
    }
    case "boardStateBroadcast":
      begin(w, OP_BOARD_STATE_BROADCAST);
      w.byte(msg.open ? 1 : 0);
      w.byte(msg.activePage);
      w.byte(msg.pageCount);
      w.u64le(msg.ownerId);
      w.byte(msg.allowParticipantsDraw ? 1 : 0);
      w.u64le(msg.revision);
      break;
    case "objectCommit":
      begin(w, OP_OBJECT_COMMIT);
      pushScope(w, msg.scope);
      w.u32le(msg.localSeq);
      pushObjectData(w, msg.data);
      break;
    case "objectCommitBroadcast":
      begin(w, OP_OBJECT_COMMIT_BROADCAST);
      pushScope(w, msg.scope);
      w.u64le(msg.author);
      w.u32le(msg.localSeq);
      w.u64le(msg.zOrder);
      w.u64le(msg.revision);
      pushObjectData(w, msg.data);
      break;
    case "objectErase":
      begin(w, OP_OBJECT_ERASE);
      pushScope(w, msg.scope);
      w.u64le(msg.targetAuthor);
      w.u32le(msg.targetSeq);
      break;
    case "objectEraseBroadcast":
      begin(w, OP_OBJECT_ERASE_BROADCAST);
      pushScope(w, msg.scope);
      w.u64le(msg.targetAuthor);
      w.u32le(msg.targetSeq);
      w.u64le(msg.revision);
      break;
    case "boardClear":
      begin(w, OP_BOARD_CLEAR);
      pushScope(w, msg.scope);
      w.byte(msg.clearMode);
      break;
    case "boardClearBroadcast":
      begin(w, OP_BOARD_CLEAR_BROADCAST);
      pushScope(w, msg.scope);
      w.byte(msg.clearMode);
      w.u64le(msg.actorId);
      w.u64le(msg.revision);
      break;
    case "annotationControl":
      begin(w, OP_ANNOTATION_CONTROL);
      w.byte(msg.allowViewersAnnotate ? 1 : 0);
      break;
    case "annotationStateBroadcast":
      // An active layer must name its share: the decoder refuses the same
      // shape, so a caller-built message can never be un-decodable.
      if (msg.active && msg.shareSession === 0) {
        throw new RangeError("annotation state active without a share session");
      }
      begin(w, OP_ANNOTATION_STATE_BROADCAST);
      w.byte(msg.active ? 1 : 0);
      w.u32le(msg.shareSession);
      w.u64le(msg.presenterId);
      w.byte(msg.allowViewersAnnotate ? 1 : 0);
      w.u64le(msg.revision);
      break;
    case "boardSnapshotChunk": {
      if (msg.totalChunks === 0 || msg.totalChunks > MAX_SNAPSHOT_CHUNKS) {
        throw new RangeError(`snapshot chunks out of range: ${msg.totalChunks}`);
      }
      if (msg.chunkIdx >= msg.totalChunks) {
        throw new RangeError(`snapshot chunk index out of range: ${msg.chunkIdx}/${msg.totalChunks}`);
      }
      if (msg.payload.length > MAX_SNAPSHOT_CHUNK_BYTES) {
        throw new RangeError(`snapshot payload too long: ${msg.payload.length}`);
      }
      begin(w, OP_BOARD_SNAPSHOT_CHUNK);
      w.u32le(msg.snapshotId);
      w.u64le(msg.revision);
      w.u16le(msg.chunkIdx);
      w.u16le(msg.totalChunks);
      w.u16le(msg.payload.length);
      w.raw(msg.payload);
      break;
    }
  }
  return w.finish();
}