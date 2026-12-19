// Breakout rooms: the REST/wire types, the binary `or-rel` decoder, and the
// pure client-side transition barrier.
//
// No DOM and no fetch live here: `api.ts` owns the HTTP calls and
// `screens/room.ts` renders. This module mirrors the Rust contract
// (`openroom-proto::breakout` and `openroom-client-core::breakout`), including
// the exact validation order of the binary decoder, so a payload the Rust
// clients accept is accepted here and one they refuse is refused.

/** The binary protocol version the header carries (`PROTOCOL_VERSION`). */
export const PROTOCOL_VERSION = 1;

// -- bounds (shared client and server) ---------------------------------------

/** The fewest breakout rooms a session may open. */
export const MIN_BREAKOUT_ROOMS = 2;
/** The most breakout rooms a session may open. */
export const MAX_BREAKOUT_ROOMS = 10;
/** The shortest breakout duration a server accepts. */
export const MIN_BREAKOUT_DURATION_SECS = 10;
/** The longest breakout duration. */
export const MAX_BREAKOUT_DURATION_SECS = 108_000;
/** The longest close countdown. */
export const MAX_CLOSE_COUNTDOWN_SECS = 120;
/** The most bytes a breakout room title may occupy (UTF-8). */
export const MAX_ROOM_TITLE_BYTES = 64;
/** The most bytes a host announcement may occupy (UTF-8). */
export const MAX_ANNOUNCEMENT_BYTES = 300;
/** How long one room waits between help requests. */
export const HELP_REQUEST_COOLDOWN_MS = 30_000;
/** How long a transition token stays redeemable. */
export const TRANSITION_TOKEN_TTL_SECS = 30;
/** The anti-herd jitter ceiling before joining a target room. */
export const MAX_ANTI_HERD_JITTER_MS = 300;
/** How long a host broadcast toast stays on screen. */
export const BROADCAST_TOAST_MS = 8_000;
/** Most pending help alerts the host keeps at once. */
export const MAX_HELP_QUEUE = 10;

// -- opcodes -----------------------------------------------------------------

export const OP_BREAKOUT_STATE_NOTICE = 0x50;
export const OP_BREAKOUT_ANNOUNCEMENT = 0x51;
export const OP_BREAKOUT_HELP_REQUEST = 0x52;
export const OP_BREAKOUT_MOVE_NOTICE = 0x53;
export const OP_BREAKOUT_TIME_EXTENDED = 0x54;

// -- enums -------------------------------------------------------------------

/** Where a breakout session is in its life, in its REST spelling. */
export type BreakoutPhase = "inactive" | "open" | "closing";

const PHASES: readonly BreakoutPhase[] = ["inactive", "open", "closing"];

/** How participants are placed when a session opens. */
export type AssignmentMode = "auto" | "manual" | "self_select";

/** Why a peer was told to move. */
export type MoveReason =
  | "assigned"
  | "host_moved"
  | "self_selected"
  | "session_closing"
  | "returned_to_main"
  | "host_hop";

const MOVE_REASONS: readonly MoveReason[] = [
  "assigned",
  "host_moved",
  "self_selected",
  "session_closing",
  "returned_to_main",
  "host_hop",
];

// -- REST bodies and views (mirror openroom-proto::breakout) -------------------

/** One participant's initial assignment when a session opens. */
export type BreakoutAssignment = { participant_id: string; room_index: number };

/** `POST /api/rooms/{id}/breakout/open`. */
export type BreakoutOpenRequest = {
  room_count: number;
  mode?: AssignmentMode;
  duration_secs: number;
  countdown_secs?: number;
  /** Per-room titles in index order; a missing entry gets "Room k". */
  titles?: string[];
  /** Manual assignments; ignored by auto and self_select. */
  assignments?: BreakoutAssignment[];
};

/** `POST /api/rooms/{id}/breakout/move`. */
export type BreakoutMoveRequest = { participant_id: string; room_index: number };

/** `POST /api/rooms/{id}/breakout/join` (self-select, return, host hop). */
export type BreakoutJoinRequest = { room_index: number };

/** `POST /api/rooms/{id}/breakout/announce`. */
export type BreakoutAnnounceRequest = { text: string };

/** `POST /api/rooms/{id}/breakout/extend`. */
export type BreakoutExtendRequest = { added_secs: number };

/** `POST /api/rooms/{id}/breakout/close`. */
export type BreakoutCloseRequest = { countdown_secs?: number };

/** One member inside a breakout room, as the snapshot lists them. */
export type BreakoutMemberView = { participant_id: string; name: string };

/** One room as the snapshot reports it. */
export type BreakoutRoomView = {
  index: number;
  title: string;
  room_id: string;
  member_count: number;
  members: BreakoutMemberView[];
};

/** A short-lived credential to move one participant to one room. */
export type TransitionGrant = {
  session_id: number;
  target_room_index: number;
  target_room_id: string;
  transition_token: string;
  reason: MoveReason;
};

/** The caller's own position and, when it must move, its grant. */
export type BreakoutYou = { room_index: number; room_id: string; transition?: TransitionGrant };

/** One room's compact state in a tree-wide update. */
export type BreakoutRoomSummary = {
  index: number;
  title: string;
  room_id: string;
  member_count: number;
};

/** The tree-wide breakout state (WS `breakout_tree`). */
export type BreakoutTreeState = {
  active: boolean;
  session_id: number;
  revision: number;
  phase: BreakoutPhase;
  allow_self_select: boolean;
  remaining_secs: number;
  countdown_secs: number;
  rooms: BreakoutRoomSummary[];
};

/** The authoritative breakout state a client renders (WS `breakout_snapshot`). */
export type BreakoutSnapshot = {
  active: boolean;
  session_id: number;
  revision: number;
  phase: BreakoutPhase;
  allow_self_select: boolean;
  remaining_secs: number;
  countdown_secs: number;
  rooms: BreakoutRoomView[];
  is_host: boolean;
  you: BreakoutYou;
};

/** An individual move directive (WS `breakout_move`). */
export type BreakoutMoveDirective = {
  session_id: number;
  revision: number;
  target_room_index: number;
  target_room_id: string;
  transition_token: string;
  reason: MoveReason;
};

// -- decoded binary messages --------------------------------------------------

export type RoomSummary = { index: number; memberCount: number; title: string };

export type BreakoutStateNotice = {
  type: "stateNotice";
  sessionId: number;
  revision: bigint;
  phase: BreakoutPhase;
  allowSelfSelect: boolean;
  remainingSecs: number;
  countdownSecs: number;
  rooms: RoomSummary[];
};

export type BreakoutAnnouncement = {
  type: "announcement";
  sessionId: number;
  seq: number;
  senderId: bigint;
  text: string;
};

export type BreakoutHelpRequest = {
  type: "helpRequest";
  sessionId: number;
  roomIndex: number;
  requesterId: bigint;
  requesterName: string;
};

export type BreakoutMoveNotice = {
  type: "moveNotice";
  sessionId: number;
  revision: bigint;
  targetRoomIndex: number;
  reason: MoveReason;
};

export type BreakoutTimeExtended = {
  type: "timeExtended";
  sessionId: number;
  revision: bigint;
  addedSecs: number;
  newRemainingSecs: number;
};

/** A decoded `or-rel` breakout payload. */
export type BreakoutMsg =
  | BreakoutStateNotice
  | BreakoutAnnouncement
  | BreakoutHelpRequest
  | BreakoutMoveNotice
  | BreakoutTimeExtended;

export type BreakoutDecodeResult = { ok: true; msg: BreakoutMsg } | { ok: false; error: string };

// -- decoder ------------------------------------------------------------------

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
  private readonly bytes: Uint8Array;
  private readonly view: DataView;
  private pos = 0;

  constructor(bytes: Uint8Array) {
    this.bytes = bytes;
    this.view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  }

  private take(n: number): void {
    if (n < 0 || this.pos + n > this.bytes.length) fail("BadLength");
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

  bytesOf(n: number): Uint8Array {
    this.take(n);
    const start = this.pos - n;
    return this.bytes.slice(start, start + n);
  }

  remaining(): number {
    return this.bytes.length - this.pos;
  }

  finish(): void {
    if (this.remaining() !== 0) fail("BadLength");
  }

  /** A `u16`-length-prefixed UTF-8 field, validated exactly as the Rust
   *  `read_text`: length, UTF-8, cap, emptiness and control characters. */
  text(max: number, allowEmpty: boolean): string {
    const len = this.u16le();
    const raw = this.bytesOf(len);
    let text: string;
    try {
      text = new TextDecoder("utf-8", { fatal: true }).decode(raw);
    } catch {
      return fail("BadUtf8");
    }
    if (len > max || (!allowEmpty && text.length === 0) || hasControl(text)) fail("BadText");
    return text;
  }
}

/** A control character (Unicode category Cc), matching Rust's `char::is_control`. */
function hasControl(text: string): boolean {
  return /\p{Cc}/u.test(text);
}

function phaseOf(value: number): BreakoutPhase {
  const phase = PHASES[value];
  if (phase === undefined) fail("BadPhase");
  return phase;
}

function moveReasonOf(value: number): MoveReason {
  if (value < 1 || value > MOVE_REASONS.length) fail("BadMoveReason");
  const reason = MOVE_REASONS[value - 1];
  if (reason === undefined) fail("BadMoveReason");
  return reason;
}

/**
 * Validate, then decode, one breakout payload that arrived on `label`.
 *
 * The check order mirrors the Rust decoder: two header bytes, version, a known
 * opcode, the `or-rel` channel, then the exact layout and every field. A
 * malformed frame is a result, never a throw: the data-channel handler drops it.
 */
export function decodeBreakoutMessage(
  label: string,
  data: ArrayBuffer | Uint8Array,
): BreakoutDecodeResult {
  try {
    const bytes = data instanceof Uint8Array ? data : new Uint8Array(data);
    if (bytes.length < 2) fail("TooShort");
    if (bytes[0] !== PROTOCOL_VERSION) fail("BadVersion");
    const opcode = bytes[1];
    if (opcode === undefined) fail("TooShort");
    if (opcode < OP_BREAKOUT_STATE_NOTICE || opcode > OP_BREAKOUT_TIME_EXTENDED) {
      fail("UnknownOpcode");
    }
    if (label !== "or-rel") fail("WrongChannel");
    const r = new Reader(bytes.subarray(2));
    switch (opcode) {
      case OP_BREAKOUT_STATE_NOTICE: {
        const sessionId = r.u32le();
        const revision = r.u64le();
        const phase = phaseOf(r.byte());
        const flags = r.byte();
        const remainingSecs = r.u32le();
        const countdownSecs = r.u16le();
        const roomCount = r.byte();
        if (roomCount < MIN_BREAKOUT_ROOMS || roomCount > MAX_BREAKOUT_ROOMS) {
          fail("BadRoomCount");
        }
        if (remainingSecs > MAX_BREAKOUT_DURATION_SECS) fail("BadLength");
        if (countdownSecs > MAX_CLOSE_COUNTDOWN_SECS) fail("BadLength");
        const rooms: RoomSummary[] = [];
        for (let expected = 1; expected <= roomCount; expected++) {
          const index = r.byte();
          if (index !== expected) fail("BadRoomIndex");
          const memberCount = r.byte();
          const title = r.text(MAX_ROOM_TITLE_BYTES, true);
          rooms.push({ index, memberCount, title });
        }
        r.finish();
        return {
          ok: true,
          msg: {
            type: "stateNotice",
            sessionId,
            revision,
            phase,
            allowSelfSelect: (flags & 1) !== 0,
            remainingSecs,
            countdownSecs,
            rooms,
          },
        };
      }
      case OP_BREAKOUT_ANNOUNCEMENT: {
        const sessionId = r.u32le();
        const seq = r.u32le();
        const senderId = r.u64le();
        const text = r.text(MAX_ANNOUNCEMENT_BYTES, false);
        r.finish();
        return { ok: true, msg: { type: "announcement", sessionId, seq, senderId, text } };
      }
      case OP_BREAKOUT_HELP_REQUEST: {
        const sessionId = r.u32le();
        const roomIndex = r.byte();
        if (roomIndex < 1 || roomIndex > MAX_BREAKOUT_ROOMS) fail("BadRoomIndex");
        const requesterId = r.u64le();
        const requesterName = r.text(MAX_ROOM_TITLE_BYTES, false);
        r.finish();
        return {
          ok: true,
          msg: { type: "helpRequest", sessionId, roomIndex, requesterId, requesterName },
        };
      }
      case OP_BREAKOUT_MOVE_NOTICE: {
        const sessionId = r.u32le();
        const revision = r.u64le();
        const targetRoomIndex = r.byte();
        if (targetRoomIndex > MAX_BREAKOUT_ROOMS) fail("BadRoomIndex");
        const reason = moveReasonOf(r.byte());
        r.finish();
        return {
          ok: true,
          msg: { type: "moveNotice", sessionId, revision, targetRoomIndex, reason },
        };
      }
      case OP_BREAKOUT_TIME_EXTENDED: {
        const sessionId = r.u32le();
        const revision = r.u64le();
        const addedSecs = r.u32le();
        const newRemainingSecs = r.u32le();
        if (
          addedSecs === 0 ||
          addedSecs > MAX_BREAKOUT_DURATION_SECS ||
          newRemainingSecs > MAX_BREAKOUT_DURATION_SECS
        ) {
          fail("BadLength");
        }
        r.finish();
        return {
          ok: true,
          msg: { type: "timeExtended", sessionId, revision, addedSecs, newRemainingSecs },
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
export function tryDecodeBreakoutMessage(
  label: string,
  data: ArrayBuffer | Uint8Array,
): BreakoutMsg | null {
  const decoded = decodeBreakoutMessage(label, data);
  return decoded.ok ? decoded.msg : null;
}

// -- light validation (the server assigns; the UI only guards the form) -------

export function isValidRoomCount(count: number): boolean {
  return Number.isInteger(count) && count >= MIN_BREAKOUT_ROOMS && count <= MAX_BREAKOUT_ROOMS;
}

export function clampRoomCount(count: number): number {
  if (!Number.isFinite(count)) return MIN_BREAKOUT_ROOMS;
  return Math.min(MAX_BREAKOUT_ROOMS, Math.max(MIN_BREAKOUT_ROOMS, Math.trunc(count)));
}

/** A title is one line, at most 64 UTF-8 bytes (empty means the default). */
export function isValidTitle(text: string): boolean {
  return new TextEncoder().encode(text).length <= MAX_ROOM_TITLE_BYTES && !hasControl(text);
}

/** An announcement is one paragraph, 1..=300 UTF-8 bytes. */
export function isValidAnnouncement(text: string): boolean {
  const bytes = new TextEncoder().encode(text).length;
  return bytes > 0 && bytes <= MAX_ANNOUNCEMENT_BYTES && !hasControl(text);
}

/**
 * The parent (Main) room id of a breakout child, from the server's naming
 * scheme (`{parent}--b{session}-{index}`). A fallback for when the tab has no
 * remembered tree; null when the id does not carry the suffix.
 */
export function parentRoomIdOf(roomId: string): string | null {
  const match = /^(.*)--b\d+-\d+$/.exec(roomId);
  return match?.[1] ?? null;
}

// -- transition barrier (port of openroom-client-core::breakout::transition) --

/** A concrete destination for one transition. */
export type TransitionTarget = {
  sessionId: number;
  revision: number | bigint;
  /** 0 = Main, 1..=10 = a breakout room. */
  roomIndex: number;
  roomId: string;
  /** Parent (Main) room id; used for fallback when the target is gone. */
  parentRoomId: string;
  transitionToken: string;
  reason: MoveReason;
};

export function transitionTargetFromDirective(
  directive: BreakoutMoveDirective,
  parentRoomId: string,
): TransitionTarget {
  return {
    sessionId: directive.session_id,
    revision: directive.revision,
    roomIndex: directive.target_room_index,
    roomId: directive.target_room_id,
    parentRoomId,
    transitionToken: directive.transition_token,
    reason: directive.reason,
  };
}

export function transitionTargetFromGrant(
  grant: TransitionGrant,
  revision: number,
  parentRoomId: string,
): TransitionTarget {
  return {
    sessionId: grant.session_id,
    revision,
    roomIndex: grant.target_room_index,
    roomId: grant.target_room_id,
    parentRoomId,
    transitionToken: grant.transition_token,
    reason: grant.reason,
  };
}

/** The strict sequential phases of one room switch. */
export type TransitionPhase =
  | { name: "idle" }
  | {
      name: "drainingOldRoom";
      target: TransitionTarget;
      mediaStopped: boolean;
      filesCleaned: boolean;
      overlayClosed: boolean;
    }
  | { name: "waitingJitter"; target: TransitionTarget; connectAtMs: number }
  | { name: "joiningTarget"; target: TransitionTarget };

export function isTransitionPhase(phase: TransitionPhase): boolean {
  return phase.name !== "idle";
}

export function transitionTargetOf(phase: TransitionPhase): TransitionTarget | null {
  return phase.name === "idle" ? null : phase.target;
}

/** What the caller must do next after ticking or failing. */
export type TransitionAction =
  | { kind: "connectTarget"; target: TransitionTarget }
  | { kind: "fallbackToMain"; roomId: string; error: string };

/**
 * Monotonic `(session_id, revision)` guard shared by WS and `or-rel`
 * notifications. A duplicate or stale notification is ignored.
 */
export class TransitionDeduplicator {
  private last: { sessionId: number; revision: bigint } | null = null;

  shouldAccept(sessionId: number, revision: number | bigint): boolean {
    const rev = typeof revision === "bigint" ? revision : BigInt(Math.trunc(revision));
    const last = this.last;
    if (last !== null) {
      if (sessionId < last.sessionId) return false;
      if (sessionId === last.sessionId && rev <= last.revision) return false;
    }
    this.last = { sessionId, revision: rev };
    return true;
  }

  lastAccepted(): { sessionId: number; revision: bigint } | null {
    return this.last;
  }

  reset(): void {
    this.last = null;
  }
}

/**
 * The client-side barrier. Pure: no clock, socket or UI is touched here; the
 * caller passes `nowMs` and performs the teardown it acknowledges.
 *
 * A move never joins the next room's media while the previous room's capture,
 * playback, file worker or overlay is still live: `connectTarget` is only
 * produced after all three teardown facts plus the jitter window.
 */
export class TransitionBarrier {
  private currentPhase: TransitionPhase = { name: "idle" };
  private readonly dedup = new TransitionDeduplicator();
  private jitterMs = 0;

  phase(): TransitionPhase {
    return this.currentPhase;
  }

  deduplicator(): TransitionDeduplicator {
    return this.dedup;
  }

  /** Begin a transition. False when one is in flight or the revision is stale. */
  beginTransition(target: TransitionTarget, jitterMs: number): boolean {
    if (this.currentPhase.name !== "idle") return false;
    if (!this.dedup.shouldAccept(target.sessionId, target.revision)) return false;
    this.jitterMs = Math.min(Math.max(0, Math.trunc(jitterMs)), MAX_ANTI_HERD_JITTER_MS);
    this.currentPhase = {
      name: "drainingOldRoom",
      target,
      mediaStopped: false,
      filesCleaned: false,
      overlayClosed: false,
    };
    return true;
  }

  markMediaStopped(): void {
    const phase = this.currentPhase;
    if (phase.name === "drainingOldRoom") {
      this.currentPhase = { ...phase, mediaStopped: true };
    }
  }

  markFilesCleaned(): void {
    const phase = this.currentPhase;
    if (phase.name === "drainingOldRoom") {
      this.currentPhase = { ...phase, filesCleaned: true };
    }
  }

  markOverlayClosed(): void {
    const phase = this.currentPhase;
    if (phase.name === "drainingOldRoom") {
      this.currentPhase = { ...phase, overlayClosed: true };
    }
  }

  /** Advance. Never emits `connectTarget` before the drain and the jitter. */
  tick(nowMs: number): TransitionAction | null {
    const phase = this.currentPhase;
    if (
      phase.name === "drainingOldRoom" &&
      phase.mediaStopped &&
      phase.filesCleaned &&
      phase.overlayClosed
    ) {
      const connectAtMs = nowMs + this.jitterMs;
      if (this.jitterMs === 0) {
        this.currentPhase = { name: "joiningTarget", target: phase.target };
        return { kind: "connectTarget", target: phase.target };
      }
      this.currentPhase = { name: "waitingJitter", target: phase.target, connectAtMs };
      return null;
    }
    if (phase.name === "waitingJitter" && nowMs >= phase.connectAtMs) {
      this.currentPhase = { name: "joiningTarget", target: phase.target };
      return { kind: "connectTarget", target: phase.target };
    }
    return null;
  }

  /** The target join succeeded: back to idle. */
  onTargetJoined(): boolean {
    if (this.currentPhase.name !== "joiningTarget") return false;
    this.currentPhase = { name: "idle" };
    return true;
  }

  /** The target join failed: fall back to Main instead of stranding the user. */
  onTargetFailed(error: string): TransitionAction | null {
    const phase = this.currentPhase;
    if (phase.name === "idle") return null;
    this.currentPhase = { name: "idle" };
    return { kind: "fallbackToMain", roomId: phase.target.parentRoomId, error };
  }

  /** Cancel without connecting anywhere (user left / call ended). */
  reset(): void {
    this.currentPhase = { name: "idle" };
  }
}

// -- clocks, toast and help queue ---------------------------------------------

/** Warn/alert tone for a breakout countdown. */
export type TimerTone = "normal" | "amber" | "danger";

/** Format seconds as `MM:SS` (minutes may exceed two digits for long calls). */
export function formatMmSs(totalSecs: number): string {
  const safe = Math.max(0, Math.trunc(totalSecs));
  const mins = Math.floor(safe / 60);
  const secs = safe % 60;
  return `${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
}

/** Whether a closing countdown has entered its warning state. */
export function isCountdownWarning(closing: boolean, remainingSecs: number): boolean {
  return closing && remainingSecs <= 10;
}

/** Red under 5 s, amber up to 10 s while closing, normal otherwise. */
export function countdownTone(closing: boolean, remainingSecs: number): TimerTone {
  if (!closing) return "normal";
  if (remainingSecs <= 5) return "danger";
  if (remainingSecs <= 10) return "amber";
  return "normal";
}

/** Whether a host broadcast toast is still visible at `nowMs`. */
export function toastAlive(startedAtMs: number, nowMs: number): boolean {
  return nowMs - startedAtMs < BROADCAST_TOAST_MS;
}

/** One help request in the host's queue. */
export type HelpAlert = {
  sessionId: number;
  roomIndex: number;
  requesterId: number;
  requesterName: string;
  receivedAtMs: number;
};

/** Host-side help alert queue: at most 10 entries, deduplicated per room. */
export class HelpQueue {
  private entries: HelpAlert[] = [];

  len(): number {
    return this.entries.length;
  }

  isEmpty(): boolean {
    return this.entries.length === 0;
  }

  all(): readonly HelpAlert[] {
    return this.entries;
  }

  /** A second alert from the same room replaces the earlier one. */
  push(alert: HelpAlert): void {
    this.entries = this.entries.filter(
      (held) => !(held.sessionId === alert.sessionId && held.roomIndex === alert.roomIndex),
    );
    if (this.entries.length >= MAX_HELP_QUEUE) this.entries.shift();
    this.entries.push(alert);
  }

  /** Remove the alert for `roomIndex` (after the host joins or replies). */
  dismissRoom(roomIndex: number): void {
    this.entries = this.entries.filter((held) => held.roomIndex !== roomIndex);
  }

  clear(): void {
    this.entries = [];
  }
}
