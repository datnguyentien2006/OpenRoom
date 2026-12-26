// Media: capture, publish (simulcast), subscribe. The wire decisions â€” which
// rid, which codec order, who receives what â€” live server-side; this module
// only captures, exchanges SDP over HTTP, and reports what happened.
//
// One session at a time: the publisher and subscriber RTCPeerConnections and
// the local stream are module state, torn down together.

import { offer, type VideoKind } from "./api";
import {
  preferMotion,
  ScreenTierController,
  TIER_BITRATE,
  TIER_FPS,
  tierScale,
  type ScreenTier,
  type TierSample,
} from "./screen-tier";

export type Remote = { participant_id: string; name: string };

/** Which stream a remote video track is: the camera tile or the screen tile. */
export type RemoteVideoKind = "camera" | "screen";

export type MediaEvents = {
  /** A local stream exists and can be shown in a tile. */
  onLocal: (stream: MediaStream) => void;
  /**
   * A remote video track arrived. `index` is its participant's position in the
   * subscriber's `remotes` list, and `kind` says whether it is that
   * participant's camera or their screen share - both come from the offer's
   * explicit `video_kinds`, with a mid-position fallback only when the
   * transceiver key misses (an engine handing back a different wrapper object).
   */
  onRemoteVideo: (trackId: string, stream: MediaStream, index: number, kind: RemoteVideoKind) => void;
  /** A remote audio track arrived (needs an element of its own). */
  onRemoteAudio: (track: MediaStreamTrack) => void;
  /** The subscriber is about to be rebuilt: drop the old remote tiles. */
  onResubscribe: () => void;
  /** `play()` on the audio element was rejected. */
  onAudioBlocked: (error: string) => void;
  /**
   * The browser ended the display capture on its own (the user pressed the
   * native "Stop sharing", or the captured surface went away). The screen is
   * already gone locally; the room must tell the server.
   */
  onScreenEnded: () => void;
  /**
   * A reaction broadcast arrived on a data channel (already validated: version,
   * opcode, channel and exact length). The room attributes it to a participant
   * by `senderId` and draws it; malformed payloads never reach here.
   */
  onReaction: (event: ReactionEvent) => void;
  /**
   * A canvas message arrived on a data channel: raw bytes with the envelope
   * (version, opcode, channel) still in them. The room hands them to
   * `web/src/whiteboard.ts`, whose decoder validates before anything is
   * applied; malformed payloads never reach the scene.
   */
  onCanvas?: (label: string, data: ArrayBuffer) => void;
  /**
   * A file-transfer payload arrived on a data channel: raw bytes with the
   * envelope still in them. The room hands them to `web/src/files.ts`, whose
   * decoder validates before anything is applied; malformed payloads never
   * reach the catalog.
   */
  onFiles?: (label: string, data: ArrayBuffer) => void;
  /**
   * A data channel finished opening (`or-rt`, `or-rel` or `or-files`). The
   * room uses it to send one rate-limited resync request when its file
   * catalog is empty (a late joiner's offers are replayed on demand).
   */
  onChannelOpen?: (label: string) => void;
  /**
   * A breakout payload (opcodes `0x50`..=`0x54`) arrived on a data channel:
   * raw bytes with the envelope still in them. The room hands them to
   * `web/src/breakout.ts`, whose decoder validates before anything is applied;
   * malformed payloads never reach the breakout state.
   */
  onBreakout?: (label: string, data: ArrayBuffer) => void;
};

/**
 * One accepted reaction broadcast, as the proto lays it out: the gesture
 * (`1..=4`), the sender's FNV-1a-64 id of their participant id (a BigInt: the
 * wire field is the full u64) and the SFU's sequence.
 */
export type ReactionEvent = { kind: number; senderId: bigint; seq: number };

/** One data channel's live state, for the E2E hook. */
export type ChannelState = {
  label: string;
  readyState: RTCDataChannelState | "absent";
  bufferedAmount: number;
};

let events: MediaEvents | null = null;
let localStream: MediaStream | null = null;
let screenStream: MediaStream | null = null;
/** Bumped by every acquire/release: a late picker result cannot own the slot. */
let screenAcquireToken = 0;
let pubpc: RTCPeerConnection | null = null;
/** Bumped by every teardown: a queued/in-flight publisher build refuses to
 *  commit (and its /offer fetch is aborted) once the room it was for is gone. */
let pubGeneration = 0;
/** Abort handle for the publisher's in-flight /offer exchange. */
let pubAbort: AbortController | null = null;
let screenSender: RTCRtpSender | null = null;
/** The live share's tier, moved by `startScreenTierLoop`; reset on release. */
let screenTierController = new ScreenTierController();
/** The adaptive poll's interval id, or null when no share is sampling. */
let screenTierTimer: number | null = null;
/**
 * Bumped on every start/stop. A poll that is still awaiting `getStats()` when
 * the publisher is rebuilt must not act on the loop that replaced it: it checks
 * this token before observing and before stopping, so a late rejection cannot
 * kill the new share's poll or move the controller behind the new sender's back.
 */
let screenTierGeneration = 0;
/** Whether the screen sender is currently tuned to `balanced` (floor motion
 * fallback) rather than `maintain-resolution`; reset on rebuild/release. */
let screenDegradationMotion = false;
let subpc: RTCPeerConnection | null = null;
let captureError: string | null = null;
let subKey = "";
let roomId: string | null = null;
let remoteOrder: Remote[] = [];
/** Serialises publisher rebuilds: two `buildPublisher` calls never interleave. */
let rebuildQueue: Promise<void> = Promise.resolve();

/* -- data channels (Wave 4) -------------------------------------------------

The three channels the proto contract names - `or-rt` (unordered, at most
once), `or-rel` (ordered, reliable; reactions ride here) and `or-files` -
are created on the publisher connection before the SDP exchange, and wired
the moment they exist. The subscriber offers none: the application m-line is
the publisher's, so nothing receives data on the other connection. Labels,
ordering and the backpressure ceilings come from the same contract the Rust
clients use (`openroom_proto::datachannel`); only the labels appear here
because a browser channel is configured by dictionary, not by a shared type. */

const CHANNEL_LABELS = ["or-rt", "or-rel", "or-files"] as const;
type ChannelLabel = (typeof CHANNEL_LABELS)[number];

/** Outbound buffered-amount ceilings, per label, mirroring the Rust clients:
 * past one, a write is dropped rather than queued without bound. */
const CHANNEL_HIGH_WATER: Record<ChannelLabel, number> = {
  "or-rt": 128 * 1024,
  "or-rel": 2 * 1024 * 1024,
  "or-files": 512 * 1024,
};

/** The SCTP shape per label: unordered at-most-once for realtime state,
 * ordered and reliable otherwise (the proto's `ordered()`/`max_retransmits()`). */
const channelOptions = (label: ChannelLabel): RTCDataChannelInit =>
  label === "or-rt" ? { ordered: false, maxRetransmits: 0 } : { ordered: true };

/** The publisher's channels, by contract label: the only leg with a data section. */
let pubChannels = new Map<ChannelLabel, RTCDataChannel>();
/**
 * The subscriber's channels: empty by design, because the subscriber offers
 * no application m-line. Kept (and reported by `subChannelCount`) so the E2E
 * check of "no subscriber channels" is a real observation from both
 * directions: re-adding client-side wiring would fill this map, and a
 * server-opened channel would raise `subChannelEvents` below.
 */
let subChannels = new Map<ChannelLabel, RTCDataChannel>();
/** Server-created channels adopted on the subscriber; none by design. */
let subChannelEvents = 0;
/**
 * The broadcasts this page accepted, newest last, capped like the wire's own
 * burst allowance. The E2E hook reads it; nothing in the app does.
 */
let reactionsReceived: Array<{ kind: number; senderId: string; seq: number; at: number }> = [];

export function setMediaEvents(next: MediaEvents): void {
  events = next;
}

export const getLocalStream = (): MediaStream | null => localStream;
export const getScreenStream = (): MediaStream | null => screenStream;
export const getCaptureError = (): string | null => captureError;
export const subscriberConnection = (): RTCPeerConnection | null => subpc;
export const publisherConnection = (): RTCPeerConnection | null => pubpc;
export const currentRemotes = (): Remote[] => remoteOrder;

export function micTrack(): MediaStreamTrack | undefined {
  return localStream?.getAudioTracks()[0];
}

export function camTrack(): MediaStreamTrack | undefined {
  return localStream?.getVideoTracks()[0];
}

export type CaptureOptions = { video: boolean; audio: boolean; deviceId?: { video?: string; audio?: string } };

/** Acquire (or re-acquire) the local stream. Failure is recorded, not thrown:
 * a window with no camera must still be able to join as a receiver. */
export async function acquire(opts: CaptureOptions): Promise<MediaStream | null> {
  releaseStream();
  const video: MediaTrackConstraints | false = opts.video
    ? {
        width: { ideal: 1280 },
        height: { ideal: 720 },
        frameRate: { ideal: 30 },
        ...(opts.deviceId?.video ? { deviceId: { exact: opts.deviceId.video } } : {}),
      }
    : false;
  const audio: MediaTrackConstraints | false = opts.audio
    ? {
        echoCancellation: true,
        noiseSuppression: true,
        ...(opts.deviceId?.audio ? { deviceId: { exact: opts.deviceId.audio } } : {}),
      }
    : false;
  // Audio and video are requested independently: a busy/denied camera must not
  // take the microphone down with it (the participant would publish no audio
  // at all), and a failed microphone must not lose the camera either. Each
  // requested kind keeps whatever tracks it produced; `captureError` records
  // the last failure so the UI can still warn about the missing side.
  const tracks: MediaStreamTrack[] = [];
  let error: string | null = null;
  if (audio) {
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio });
      for (const track of stream.getTracks()) {
        if (track.kind === "audio") tracks.push(track);
        else track.stop();
      }
    } catch (e) {
      error = `${(e as Error).name}: ${(e as Error).message}`;
    }
  }
  if (video) {
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ video });
      for (const track of stream.getTracks()) {
        if (track.kind === "video") tracks.push(track);
        else track.stop();
      }
    } catch (e) {
      error = `${(e as Error).name}: ${(e as Error).message}`;
    }
  }
  captureError = error;
  localStream = tracks.length > 0 ? new MediaStream(tracks) : null;
  return localStream;
}

export function releaseStream(): void {
  if (!localStream) return;
  for (const track of localStream.getTracks()) track.stop();
  localStream = null;
}

/** Stop the display tracks and the adaptive tile poll after an in-app Stop or a
 * server-forced stop. The tier is reset here as well, so the next share starts
 * clean at 1080p30 regardless of how the previous one ended. */
export function releaseScreen(): void {
  // Any display picker still open belongs to the share being released: its
  // late resolution must stop its own capture instead of reviving this slot.
  screenAcquireToken += 1;
  stopScreenTierLoop();
  screenTierController = new ScreenTierController();
  screenDegradationMotion = false;
  if (!screenStream) return;
  for (const track of screenStream.getTracks()) track.stop();
  screenStream = null;
}

/**
 * Ask the browser for a display surface. This is the only place
 * `getDisplayMedia` is called, so the capture constraints live in one spot.
 *
 * Failure is recorded, not thrown: a cancelled picker (`NotAllowedError`) is a
 * normal outcome the room turns into "stop the share you just started", and a
 * "no screen to pick" failure is reported like any other capture failure.
 */
export async function acquireScreen(): Promise<MediaStream | null> {
  const token = ++screenAcquireToken;
  try {
    const stream = await navigator.mediaDevices.getDisplayMedia({
      video: {
        width: { ideal: 1920, max: 1920 },
        height: { ideal: 1080, max: 1080 },
        // A 1080p share captures at 30 fps: half the encoder/decoder load of the
        // old 60 fps target, and a 2:1 cadence at the source on a 60 Hz panel.
        // That is a capture-rate fact, not a claim about the present path - the
        // desktop probe's `frame_gaps` measures what actually reaches the screen.
        // The adaptive ladder below steps resolution (and, only at the floor,
        // 15 fps) on a weak path, never the capture rate itself.
        frameRate: { ideal: 30, max: 30 },
      },
      audio: false,
    });
    // A leave/transition/new request superseded this picker while it was open:
    // stop its capture and never overwrite a newer `screenStream`.
    if (token !== screenAcquireToken) {
      for (const track of stream.getTracks()) track.stop();
      return null;
    }
    screenStream = stream;
    const track = stream.getVideoTracks()[0];
    if (track) {
      // Typed as text, not "detail". Both keep the surface sharp under
      // `degradationPreference = "maintain-resolution"`. At 30 fps every hint
      // reaches the ceiling easily; the difference is cost, and on a
      // scrolling-text surface `"text"` holds the frames at the lowest encoder
      // target (the Step 6 A/B at 1080p, run at that step's 60 fps ceiling:
      // `"text"` ~3.2 Mbit/s against ~4.8 `""`, ~5.2 `"detail"`, ~5.9
      // `"motion"`). The quietest encoder is the one that leaves the most CPU
      // and bandwidth for the share. The adaptive ladder, not the capture hint,
      // is what trades resolution for a constrained path.
      track.contentHint = "text";
      track.addEventListener("ended", () => events?.onScreenEnded());
    }
    return stream;
  } catch (error) {
    // A stale picker's rejection is irrelevant to the current room.
    if (token !== screenAcquireToken) return null;
    captureError = `${(error as Error).name}: ${(error as Error).message}`;
    screenStream = null;
    return null;
  }
}

/**
 * Queue a publisher rebuild behind every rebuild already in flight.
 *
 * A rebuild closes `pubpc` and builds a new one, so two overlapping builds can
 * close each other's connection — a fast stop followed by a re-share let the
 * camera-only rebuild close the screen publisher. The chain itself always
 * advances: a rejected build is swallowed on the queue and still reaches its
 * own caller through the returned promise.
 */
function queueRebuild<T>(task: () => Promise<T>): Promise<T> {
  const run = rebuildQueue.then(task);
  rebuildQueue = run.then(
    () => undefined,
    () => undefined,
  );
  return run;
}

/** Serialises subscriber rebuilds: two calls never close each other's pc. */
let subRebuildQueue: Promise<void> = Promise.resolve();
/**
 * Bumped by `teardown`. A rebuild captures it when it is queued and refuses to
 * commit if it changed: an exchange still in flight across a leave used to
 * resurrect a pc for a room that no longer exists.
 */
let subGeneration = 0;

function queueSubRebuild<T>(task: () => Promise<T>): Promise<T> {
  const run = subRebuildQueue.then(task);
  subRebuildQueue = run.then(
    () => undefined,
    () => undefined,
  );
  return run;
}

/** Create the three channels on the publisher connection and wire them at once. */
function wireDataChannels(
  pc: RTCPeerConnection,
  channels: Map<ChannelLabel, RTCDataChannel>,
): void {
  channels.clear();
  for (const label of CHANNEL_LABELS) {
    channels.set(label, wireChannel(pc.createDataChannel(label, channelOptions(label)), label, channels));
  }
  // We create the channels on both ends, so this normally never fires - but the
  // SFU creates its own channels too, and a server-opened channel must be
  // wired, not left deaf.
  pc.ondatachannel = (event) => {
    const label = event.channel.label;
    if (!isChannelLabel(label)) return;
    channels.set(label, wireChannel(event.channel, label, channels));
  };
}

function isChannelLabel(label: string): label is ChannelLabel {
  return (CHANNEL_LABELS as readonly string[]).includes(label);
}

/** Binary mode, the message handler and the close bookkeeping for one
 * channel: a closed channel leaves the map so the write path refuses it. */
function wireChannel(
  channel: RTCDataChannel,
  label: ChannelLabel,
  channels: Map<ChannelLabel, RTCDataChannel>,
): RTCDataChannel {
  channel.binaryType = "arraybuffer";
  channel.onmessage = (event: MessageEvent) => onChannelMessage(label, event.data);
  channel.onopen = () => events?.onChannelOpen?.(label);
  channel.onclose = () => {
    if (channels.get(label) === channel) channels.delete(label);
  };
  return channel;
}

/**
 * Strict, validate-then-decode handling of one inbound payload, the same order
 * the Rust clients use: version, opcode, channel, exact length, kind. Anything
 * malformed is dropped silently - a peer's bad bytes are not this page's error
 * to report.
 */
function onChannelMessage(label: ChannelLabel, data: unknown): void {
  if (!(data instanceof ArrayBuffer)) return;
  const bytes = new Uint8Array(data);
  const opcode = bytes[1];
  if (bytes[0] !== 1 || opcode === undefined) return;
  // Transport opcode: legal on every channel, no body. There is no resendable
  // room state on this side yet, so it is only validated.
  if (opcode === 0x01) return;
  // Canvas messages (0x20..=0x2E) ride both channels; the whiteboard codec
  // owns their validation, so they are handed on as raw bytes.
  if (opcode >= 0x20 && opcode <= 0x2e) {
    events?.onCanvas?.(label, data);
    return;
  }
  // File-transfer messages (0x40..=0x4F) ride both channels: the control
  // messages on `or-rel`, chunks on `or-files`. The files codec owns their
  // validation, so they are handed on as raw bytes.
  if (opcode >= 0x40 && opcode <= 0x4f) {
    events?.onFiles?.(label, data);
    return;
  }
  // Breakout verbs (0x50..=0x54) are reliable-channel-only; the breakout codec
  // owns their validation (including the channel check), so they are handed on
  // as raw bytes and a malformed frame is dropped there, never thrown here.
  if (opcode >= 0x50 && opcode <= 0x54) {
    events?.onBreakout?.(label, data);
    return;
  }
  // Reaction verbs are reliable-channel-only in both directions.
  if (label !== "or-rel") return;
  // A send is client-to-SFU only; a client never surfaces one.
  if (opcode === 0x10) return;
  if (opcode !== 0x11 || bytes.length !== 15) return;
  const kind = bytes[2];
  if (kind === undefined || kind < 1 || kind > 4) return;
  const view = new DataView(data);
  const senderId = view.getBigUint64(3, true);
  const seq = view.getUint32(11, true);
  reactionsReceived.push({ kind, senderId: senderId.toString(), seq, at: Date.now() });
  if (reactionsReceived.length > 64) reactionsReceived.shift();
  events?.onReaction?.({ kind, senderId, seq });
}

/** The open channel for `label` on the publisher leg: the only leg that
 * negotiates data channels (the subscriber offers none), so this client's
 * sends always go out on its publisher session. */
function openChannel(label: ChannelLabel): RTCDataChannel | null {
  const channel = pubChannels.get(label);
  return channel && channel.readyState === "open" ? channel : null;
}

/** Write `bytes` on `label`, honouring the backpressure ceiling. False when
 * the channel is not open or too much is already queued. */
function writeChannel(label: ChannelLabel, bytes: Uint8Array<ArrayBuffer>): boolean {
  const channel = openChannel(label);
  if (!channel || channel.bufferedAmount > CHANNEL_HIGH_WATER[label]) return false;
  channel.send(bytes);
  return true;
}

/**
 * Send this participant's reaction (`1|2|3|4`, the proto's send payload).
 * Returns whether it reached an open channel. The SFU's broadcast - not this
 * call - is what draws the badge, so `false` is a dropped gesture, never a
 * half-drawn one.
 */
export function sendReaction(kind: 1 | 2 | 3 | 4): boolean {
  return writeChannel("or-rel", new Uint8Array([1, 0x10, kind]));
}

/**
 * Write one encoded canvas message on `label` (`or-rt` for laser/stroke
 * deltas, `or-rel` for the reliable verbs). The caller owns the bytes
 * (`web/src/whiteboard.ts` encodes them); false when the channel is not open
 * or is past its backpressure ceiling.
 */
export function sendCanvas(label: "or-rt" | "or-rel", bytes: Uint8Array): boolean {
  const copy = new Uint8Array(bytes.length);
  copy.set(bytes);
  return writeChannel(label, copy);
}

/**
 * Write one encoded file-transfer payload on `or-files` (chunks). The caller
 * owns the bytes (`web/src/files.ts` encodes them); false when the channel is
 * not open or is past its backpressure ceiling. The browser copies the bytes
 * synchronously, so the caller may reuse its buffer.
 */
export function sendFiles(bytes: Uint8Array): boolean {
  const copy = new Uint8Array(bytes.length);
  copy.set(bytes);
  return writeChannel("or-files", copy);
}

/** Write one encoded file-transfer control payload on `or-rel` (offer,
 *  withdraw, pull start, ack, abort, complete, resync request). */
export function sendControlFiles(bytes: Uint8Array): boolean {
  const copy = new Uint8Array(bytes.length);
  copy.set(bytes);
  return writeChannel("or-rel", copy);
}

/**
 * How many data channels the subscriber connection negotiated.
 *
 * Zero by design: the subscriber offers no application m-line, so the SFU has
 * nothing to open a channel on. Read from the (never populated) subscriber map
 * rather than hard-coded, so re-adding subscriber wiring trips this instead of
 * passing silently.
 */
export function subChannelCount(): number {
  return subChannels.size + subChannelEvents;
}

/** The data channels' live state, for the E2E hook: the publisher's channels
 * by label, and the subscriber's count (always 0, see `subChannelCount`). */
export function dataChannelStates(): { pub: ChannelState[]; sub: number } {
  const states = (channels: Map<ChannelLabel, RTCDataChannel>): ChannelState[] =>
    CHANNEL_LABELS.map((label) => {
      const channel = channels.get(label);
      return channel
        ? { label, readyState: channel.readyState, bufferedAmount: channel.bufferedAmount }
        : { label, readyState: "absent", bufferedAmount: 0 };
    });
  return { pub: states(pubChannels), sub: subChannelCount() };
}

/** The reaction broadcasts this page accepted, for the E2E hook. */
export function receivedReactions(): Array<{
  kind: number;
  senderId: string;
  seq: number;
  at: number;
}> {
  return [...reactionsReceived];
}
/** Create the simulcast publisher.
 *
 *  Returns `true` only when this build actually committed its publisher: a
 *  teardown/transition that bumped `pubGeneration` (or aborted the in-flight
 *  exchange) leaves `false` so a caller never treats an aborted share as live.
 */
export async function publish(room: string): Promise<boolean> {
  // No local stream is still a publisher: the data channels (reactions) want
  // a session even when capture was denied, and a trackless media section is
  // the ordinary camera-off/muted shape. `buildPublisher` skips the media
  // m-lines entirely when there is nothing at all to send.
  const generation = pubGeneration;
  return queueRebuild(() => buildPublisher(room, null, generation));
}

/**
 * Rebuild the publisher around the camera *and* the display track.
 *
 * The wire contract for a screen share is a publisher offer with two `m=video`
 * sections, their `video_kinds` in offer order: `camera` then `screen`, with the
 * audio m-line after them (the shape `openroom-media/tests/screen.rs` accepts). The
 * SFU treats each offer as a fresh transport — the browser reuses one
 * RTCPeerConnection's ICE/DTLS for a renegotiation, which the stateless-SFU
 * model cannot re-handshake — so "clean renegotiation" here means a new
 * connection that carries all three m-lines at once, exactly as the subscriber
 * rebuild (`syncSubscriber`) has always done.
 */
export async function publishScreen(room: string): Promise<boolean> {
  // The track is read inside the queue, not before it: a rebuild queued ahead
  // of this one (a stop's camera-only rebuild) can be overtaken by the screen
  // ending, and reading early would hand `buildPublisher` a track that is
  // already stopped — the "share with nothing behind it" case this closes.
  const generation = pubGeneration;
  return queueRebuild(async () => {
    const track = screenStream?.getVideoTracks()[0];
    // No `localStream` term: a seat whose camera/mic capture was denied still
    // shares its display, and the display is a separate permission.
    if (!track || track.readyState !== "live") return false;
    // `false` when a teardown/transition invalidated this build or aborted its
    // exchange: the caller must not announce a share that never went out.
    return buildPublisher(room, track, generation);
  });
}

/** Drop the screen m-line by rebuilding the publisher camera-only. */
export async function stopScreenPublish(room: string): Promise<void> {
  // The "is there a publisher?" test runs inside the queue: a rebuild queued
  // ahead of this one owns `pubpc`, so reading it now would test a connection
  // that is about to be replaced.
  const generation = pubGeneration;
  await queueRebuild(async () => {
    // Only "is there a publisher?" matters here; with no camera the rebuild
    // closes the screen publisher and leaves none, which is the point.
    if (!pubpc) return;
    await buildPublisher(room, null, generation);
  });
}

function isAbortError(error: unknown): boolean {
  return (
    (error instanceof DOMException && error.name === "AbortError") ||
    (typeof error === "object" &&
      error !== null &&
      (error as { name?: unknown }).name === "AbortError")
  );
}

async function buildPublisher(
  room: string,
  screen: MediaStreamTrack | null,
  generation = pubGeneration,
): Promise<boolean> {
  // Queued before a teardown/transition: the room is gone, do not negotiate.
  if (generation !== pubGeneration) return false;
  roomId = room;
  // The tier poll belongs to one publisher: stop it before this rebuild owns
  // `pubpc`/`screenSender`, and restart it below only if a screen is part of the
  // rebuild. A camera-only rebuild therefore leaves no poll pointing at a sender
  // that no longer exists.
  stopScreenTierLoop();
  pubAbort?.abort();
  pubAbort = null;
  pubpc?.close();
  pubpc = null;
  screenSender = null;
  screenDegradationMotion = false;

  // The camera and audio m-lines belong to the shape whenever anything is
  // published, but each carries a track only when the capture produced one: a
  // browser whose `getUserMedia` was denied still publishes a display, and a
  // trackless camera/audio section is the ordinary "camera off / muted" state
  // on the wire (the SFU accepts it and simply forwards no RTP). With nothing
  // at all to send the connection is still built - the data channels ride it -
  // but it offers no media m-lines, only the application section.
  const vtrack = localStream?.getVideoTracks()[0] ?? null;
  const atrack = localStream?.getAudioTracks()[0] ?? null;

  const pc = new RTCPeerConnection({ iceServers: [] });
  pubpc = pc;
  // Channels before the offer: their application m-line is negotiated in it.
  wireDataChannels(pc, pubChannels);
  let screenTx: RTCRtpTransceiver | null = null;
  if (screen || vtrack || atrack) {
    const encodings: RTCRtpEncodingParameters[] = [
      // The quarter-res thumbnail layer never needs more than 15 fps: it is
      // drawn in a small cell, and capping it halves the decode work the Stage
      // viewer does beside the full-resolution share.
      { rid: "q", maxBitrate: 250_000, scaleResolutionDownBy: 4, maxFramerate: 15, active: true },
      { rid: "h", maxBitrate: 700_000, scaleResolutionDownBy: 1, active: true },
    ];

    // m-line order is the contract with the SFU: camera, then screen, then
    // audio.
    const video = pc.addTransceiver("video", { direction: "sendrecv", sendEncodings: encodings });
    preferH264(video);
    if (vtrack) await video.sender.replaceTrack(vtrack);

    if (screen) {
      // Set the 6 Mbit/s / 30 fps ceiling at creation, not after the first
      // offer: a transceiver that starts at the browser default and is only
      // raised in `tuneScreenSender` ramps from a lower bitrate, the "brief
      // dip" a healthy path still showed. The camera has always set its
      // encodings this way.
      screenTx = pc.addTransceiver("video", {
        direction: "sendrecv",
        sendEncodings: [
          {
            maxBitrate: TIER_BITRATE["1080p30"],
            maxFramerate: TIER_FPS["1080p30"],
            active: true,
          },
        ],
      });
      preferH264(screenTx);
      await screenTx.sender.replaceTrack(screen);
    }

    const audio = pc.addTransceiver("audio", { direction: "sendrecv" });
    if (atrack) await audio.sender.replaceTrack(atrack);
  }
  // Only a screen share needs the tags; the camera-only shape omits the field.
  const abort = new AbortController();
  pubAbort = abort;
  if (generation !== pubGeneration) {
    pubAbort = null;
    pc.close();
    if (pubpc === pc) pubpc = null;
    return false;
  }
  try {
    await exchange(pc, "pub", screen ? { videoKinds: ["camera", "screen"] } : {}, abort.signal);
  } catch (error) {
    // A teardown/transition aborted this exchange (or bumped the generation):
    // drop the half-built pc quietly - it must never surface as a 403 toast.
    if (generation !== pubGeneration || isAbortError(error)) {
      if (pubAbort === abort) pubAbort = null;
      pc.close();
      if (pubpc === pc) pubpc = null;
      screenSender = null;
      return false;
    }
    if (pubAbort === abort) pubAbort = null;
    throw error;
  }
  if (pubAbort === abort) pubAbort = null;
  if (generation !== pubGeneration) {
    // The room went away while the answer was in flight: close without
    // touching the next room's state.
    pc.close();
    if (pubpc === pc) pubpc = null;
    screenSender = null;
    return false;
  }
  if (screenTx) {
    await tuneScreenSender(screenTx.sender, screenTierController.tier);
    if (generation !== pubGeneration) {
      // A teardown landed while tuning: never start a poll or claim the sender
      // of a publisher this build no longer owns.
      screenSender = null;
      return false;
    }
    startScreenTierLoop(screenTx.sender);
  }
  screenSender = screenTx ? screenTx.sender : null;
  return true;
}

/**
 * Apply the current tier's sender parameters to a live screen share.
 *
 * `maintain-resolution` is the setting that stops the encoder trading
 * resolution away for frame rate (with `balanced` the share stair-stepped
 * 1280x720 -> 960x540 -> 640x360 under load). The tier supplies both the
 * bitrate and frame-rate ceiling — 6 Mbit/s / 30 fps at the smooth default,
 * stepping to 2.5 Mbit/s / 30 fps and then 1.2 Mbit/s / 15 fps — and its scale
 * holds the capture at 1080p or 720p; the adaptive loop below moves that tier.
 *
 * `preferMotionFlag` is the floor-rung last resort: when `preferMotion` reports
 * that the share is at 720p15, bandwidth-limited and below the floor's
 * frame-rate ceiling, `balanced` lets the encoder trade resolution for frame
 * rate instead of collapsing to a slideshow. Everywhere else it stays
 * `maintain-resolution`.
 */
export async function tuneScreenSender(
  sender: RTCRtpSender,
  tier: ScreenTier,
  preferMotionFlag = false,
): Promise<void> {
  try {
    const params = sender.getParameters();
    params.degradationPreference = preferMotionFlag ? "balanced" : "maintain-resolution";
    const [first, ...rest] = params.encodings ?? [];
    params.encodings = [
      {
        ...(first ?? {}),
        maxBitrate: TIER_BITRATE[tier],
        maxFramerate: TIER_FPS[tier],
        scaleResolutionDownBy: screenScale(tier, sender.track),
      },
      ...rest,
    ];
    await sender.setParameters(params);
    screenDegradationMotion = preferMotionFlag;
  } catch (error) {
    console.warn("screen sender tuning unavailable", error);
  }
}

/**
 * The factor that holds a share at `tier` without shrinking a source already at
 * or below it. A fixed factor would be wrong in both directions: 1.5 turns a
 * 1280x720 window share into 853x480, and would leave a 4K desktop at
 * 2560x1440. An unknown capture size (missing settings) leaves the source
 * untouched, which `tierScale` expresses as 1.
 */
function screenScale(tier: ScreenTier, track: MediaStreamTrack | null): number {
  const settings = track?.getSettings();
  return tierScale(tier, settings?.width ?? 0, settings?.height ?? 0);
}

/** Stop the adaptive tier poll if one is running. */
function stopScreenTierLoop(): void {
  screenTierGeneration += 1;
  if (screenTierTimer !== null) {
    window.clearInterval(screenTierTimer);
    screenTierTimer = null;
  }
}

/**
 * Sample the live share's transport once a second and let the tier controller
 * decide whether to change tier. `availableOutgoingBitrate` is a transport stat
 * (the nominated candidate pair on `pubpc`), not a sender stat; the encoder's
 * `qualityLimitationReason`/`framesPerSecond` are on its own outbound video
 * report. Anything absent stays absent (never coerced to 0). A closed sender
 * (the share ended or the publisher rebuilt) makes `getStats()` reject: the
 * loop then stops quietly.
 */
function startScreenTierLoop(sender: RTCRtpSender): void {
  stopScreenTierLoop();
  const generation = screenTierGeneration;
  screenTierTimer = window.setInterval(() => {
    void pollScreenTier(sender, generation);
  }, 1000);
}

async function pollScreenTier(sender: RTCRtpSender, generation: number): Promise<void> {
  try {
    const sample: TierSample = {};
    const stats = await sender.getStats();
    stats.forEach((report) => {
      if (
        report.type === "outbound-rtp" &&
        report.kind === "video" &&
        (report.frameWidth != null || report.mid != null)
      ) {
        sample.qualityLimitationReason = report.qualityLimitationReason ?? null;
        sample.framesPerSecond = report.framesPerSecond ?? null;
      }
    });
    const transport = await pubpc?.getStats();
    transport?.forEach((report) => {
      if (
        report.type === "candidate-pair" &&
        report.state === "succeeded" &&
        report.nominated === true &&
        report.availableOutgoingBitrate != null
      ) {
        sample.availableOutgoingBitrate = report.availableOutgoingBitrate;
      }
    });
    // This loop was stopped or replaced while the stats were in flight: the
    // sender and controller now belong to a newer generation, so touch neither.
    if (generation !== screenTierGeneration) return;
    const before = screenTierController.tier;
    const after = screenTierController.observe(sample, Date.now());
    const motion = preferMotion(after, sample);
    if (after !== before || motion !== screenDegradationMotion) {
      await tuneScreenSender(sender, after, motion);
    }
  } catch {
    if (generation === screenTierGeneration) stopScreenTierLoop();
  }
}

/**
 * What the screen share actually applied: the live track's `contentHint`, the
 * screen sender's current `getParameters()`, and the tier the adaptive loop is
 * holding. Read from the sender rather than a cached constant, so a test
 * observes what the UA accepted. `null` when there is no screen share.
 */
export function screenSendInfo(): {
  contentHint: string | null;
  degradationPreference: string | null;
  maxBitrate: number | null;
  maxFramerate: number | null;
  scaleResolutionDownBy: number | null;
  tier: ScreenTier;
} | null {
  const track = screenStream?.getVideoTracks()[0];
  if (!track || !screenSender) return null;
  const params = screenSender.getParameters();
  const first = params.encodings?.[0];
  return {
    contentHint: track.contentHint || null,
    degradationPreference: params.degradationPreference ?? null,
    maxBitrate: first?.maxBitrate ?? null,
    maxFramerate: first?.maxFramerate ?? null,
    scaleResolutionDownBy: first?.scaleResolutionDownBy ?? null,
    tier: screenTierController.tier,
  };
}

/**
 * The tier the share is holding and the scale currently applied to it, or
 * `null` when there is no share. `scale` reads the live sender's parameters (so
 * it is what the UA accepted), defaulting to 1 if the encoding has no scale yet.
 * `running` reports whether the adaptive poll is armed for this share, so the
 * loop's start/stop wiring is observable from a gate.
 */
export function screenTierInfo(): { tier: ScreenTier; scale: number; running: boolean } | null {
  if (!screenStream || !screenSender) return null;
  const scale = screenSender.getParameters().encodings?.[0]?.scaleResolutionDownBy ?? null;
  return { tier: screenTierController.tier, scale: scale ?? 1, running: screenTierTimer !== null };
}

/**
 * Diagnostic entry point (the bundle exposes `window.__or`): feed one synthetic
 * `TierSample` to the tier controller as if a poll had produced it, and apply a
 * new tier to the live sender if the sample moved it. Returns the resulting
 * tier. It exists so a drill can drive the step-down/step-up policy against a
 * real sender without waiting on real congestion; it changes nothing unless the
 * caller supplies a sample.
 */
export function injectScreenSample(sample: TierSample): ScreenTier {
  const before = screenTierController.tier;
  const tier = screenTierController.observe(sample, Date.now());
  if (tier !== before && screenSender) void tuneScreenSender(screenSender, tier);
  return tier;
}

/**
 * Diagnostic entry point (the bundle exposes `window.__or`): stop the adaptive
 * tier poll so a drill can feed samples through `injectScreenSample` without the
 * real 1 s poll racing them. Idempotent and a no-op when no share is sampling;
 * it does not touch the tier state or the live sender.
 */
export function pauseScreenTierLoop(): void {
  stopScreenTierLoop();
}

/**
 * Diagnostic entry point (the bundle exposes `window.__or`): restart the adaptive
 * tier poll for the live share. A no-op when there is no screen sender or the
 * poll is already running.
 */
export function resumeScreenTierLoop(): void {
  if (screenSender && screenTierTimer === null) startScreenTierLoop(screenSender);
}

/**
 * Rebuild the subscriber when the set of remote members changes.
 *
 * A roster message that only updates a display name or a mute flag must not
 * rebuild: a rebuild is a new ICE session and a new SFU client, which costs a
 * media gap and leaves a lingering session behind.
 *
 * `withScreen` selects the offer's shape and MUST agree with the server's:
 * camera-only (one `Camera` m-line per wanted participant) or the screen shape
 * (a `Camera` then a `Screen` m-line per participant, `video_kinds` in that
 * order). The SFU refuses any other shape rather than bind a stream to the
 * wrong m-line.
 */
export function syncSubscriber(room: string, remotes: Remote[], withScreen: boolean): Promise<void> {
  // The publisher has been queued since the screen-publish fix; the subscriber
  // needs the same guarantee. A participant joining while this seat is
  // mid-rebuild (the late-join + stop/re-share order the operator reported) let
  // one rebuild close the other's pc mid-exchange, and a failed exchange left
  // `subKey`/`subpc` committed so every later rebuild was suppressed — the
  // shared screen stayed blank for good.
  const generation = subGeneration;
  return queueSubRebuild(() => buildSubscriber(room, remotes, withScreen, generation));
}

async function buildSubscriber(
  room: string,
  remotes: Remote[],
  withScreen: boolean,
  generation: number,
): Promise<void> {
  // Queued before a teardown: the room is gone, so there is nothing to build.
  if (generation !== subGeneration) return;
  roomId = room;
  const key = `${withScreen ? "s" : "c"}:${remotes.map((r) => r.participant_id).join(",")}`;
  if (key === subKey && subpc) return;

  // Nobody left: drop the old subscription and its tiles outright, nothing to
  // build.
  if (remotes.length === 0) {
    subpc?.close();
    subpc = null;
    subChannels.clear();
    subKey = key;
    remoteOrder = [];
    events?.onResubscribe();
    return;
  }

  const pc = new RTCPeerConnection({ iceServers: [] });
  // No data channels here: the application m-line belongs to the publisher
  // (see the data-channel block above), so this offer carries none. If a
  // server-opened channel ever arrived on this leg it is counted (never
  // wired), so the E2E "subscriber has none" check would fail instead of
  // silently passing.
  pc.ondatachannel = () => {
    subChannelEvents += 1;
  };
  // The transceiver object is the mapping key: `ontrack` hands back the very
  // transceiver `addTransceiver` returned, so a table from it to
  // {participant index, camera|screen} replaces the old `floor(mid/2)`
  // arithmetic — which silently drifted the moment a second video m-line
  // existed. Build the video m-lines first, in [camera, screen] pairs, then the
  // audio m-lines, exactly the order `video_kinds` describes.
  const slots = new Map<RTCRtpTransceiver, { index: number; kind: RemoteVideoKind }>();
  const videoKinds: VideoKind[] = [];
  for (let i = 0; i < remotes.length; i++) {
    const camera = pc.addTransceiver("video", { direction: "recvonly" });
    slots.set(camera, { index: i, kind: "camera" });
    videoKinds.push("camera");
    if (withScreen) {
      const screen = pc.addTransceiver("video", { direction: "recvonly" });
      slots.set(screen, { index: i, kind: "screen" });
      videoKinds.push("screen");
    }
  }
  for (let i = 0; i < remotes.length; i++) {
    pc.addTransceiver("audio", { direction: "recvonly" });
  }
  // `ontrack` can fire before *or* after the answer resolves, so the swap is
  // committed only once the server has accepted it: until then every delivery
  // is buffered, and a rejected exchange discards them (the working
  // subscription and its tiles are never touched).
  let committed = false;
  const buffered: Array<() => void> = [];
  const deliver = (fn: () => void): void => {
    if (committed) fn();
    else buffered.push(fn);
  };
  pc.ontrack = (event) => {
    if (event.track.kind === "audio") {
      const track = event.track;
      deliver(() => events?.onRemoteAudio(track));
      return;
    }
    const candidate = slots.get(event.transceiver);
    // The transceiver is the key, but fall back to the mid's position so an
    // engine that hands back a different wrapper object still lands the stream
    // on the right participant instead of dropping the tile: the video m-lines
    // were added first, in the order `video_kinds` describes.
    const slot =
      candidate ??
      (() => {
        const mid = event.transceiver.mid;
        const n = mid === null ? NaN : Number(mid);
        if (!Number.isInteger(n) || n < 0) return undefined;
        const index = withScreen ? Math.floor(n / 2) : n;
        if (index >= remotes.length) return undefined;
        return { index, kind: withScreen && n % 2 === 1 ? ("screen" as const) : ("camera" as const) };
      })();
    if (!slot) return;
    // The answer carries no msid, so `event.streams` is empty: build a stream
    // from the track itself.
    const trackId = event.track.id;
    const stream = event.streams[0] ?? new MediaStream([event.track]);
    deliver(() => events?.onRemoteVideo(trackId, stream, slot.index, slot.kind));
  };
  try {
    await exchange(pc, "sub", {
      wanted: remotes.map((r) => r.participant_id),
      videoKinds,
    });
  } catch (error) {
    // A teardown/transition bumped the generation while this offer was in
    // flight (its old room credential may already be gone): drop only the new
    // pc without surfacing a stale 401 into the new room.
    if (generation !== subGeneration) {
      pc.close();
      return;
    }
    // The offer was refused or the exchange was closed: abandon only the new
    // pc. `subKey`/`subpc` still name the working subscription, so the next
    // roster change rebuilds instead of the guard suppressing it.
    pc.close();
    throw error;
  }
  // A leave landed while this exchange was in flight: abandon the new pc rather
  // than resurrect a subscription for a room that no longer exists.
  if (generation !== subGeneration) {
    pc.close();
    return;
  }
  // Accepted: swap atomically. Closing the old pc and clearing its tiles before
  // the new tracks are delivered would leave a hole if anything threw in
  // between, so the commit is a single synchronous block.
  const old = subpc;
  subpc = pc;
  subKey = key;
  remoteOrder = remotes;
  old?.close();
  events?.onResubscribe();
  committed = true;
  for (const put of buffered) put();
  buffered.length = 0;
}

async function exchange(
  pc: RTCPeerConnection,
  kind: "pub" | "sub",
  opts: { wanted?: string[]; videoKinds?: VideoKind[] } = {},
  signal?: AbortSignal,
): Promise<void> {
  const local = await pc.createOffer();
  await pc.setLocalDescription(local);
  await gatherIce(pc);
  if (signal?.aborted) throw new DOMException("aborted", "AbortError");
  const answer = await offer(roomId ?? "", kind, pc.localDescription?.sdp ?? "", opts, signal);
  await pc.setRemoteDescription(answer);
}

function gatherIce(pc: RTCPeerConnection): Promise<void> {
  if (pc.iceGatheringState === "complete") return Promise.resolve();
  return new Promise((resolve) => {
    const done = (): void => {
      pc.removeEventListener("icegatheringstatechange", check);
      resolve();
    };
    const check = (): void => {
      if (pc.iceGatheringState === "complete") done();
    };
    pc.addEventListener("icegatheringstatechange", check);
    window.setTimeout(done, 3000);
  });
}

/** D4: H.264 preferred before the offer, so the answer's payload order follows. */
function preferH264(transceiver: RTCRtpTransceiver): void {
  try {
    const caps = RTCRtpSender.getCapabilities("video");
    if (!caps) return;
    const h264 = caps.codecs.filter((c) => c.mimeType.toLowerCase() === "video/h264");
    if (h264.length) transceiver.setCodecPreferences([...h264, ...caps.codecs]);
  } catch (error) {
    console.warn("codec preferences unavailable", error);
  }
}

/* -- local speaking (the active-speaker signal) ----------------------------- */

/**
 * RMS above which speech starts. Chrome's noise suppression and gain control run
 * before this point, so the scale is the capture scale; the value sits above
 * room tone and below normal speech.
 */
const SPEAKING_ONSET = 0.04;
/** How long the signal stays "speaking" after the last loud sample (ms). */
const SPEAKING_HOLD_MS = 900;
/** How often the analyser is sampled (ms). */
const SPEAKING_POLL_MS = 250;

let speakingTimer: number | null = null;
/** The AudioContext that owns the analyser; closed on stop. */
let speakingContext: AudioContext | null = null;
let speakingAnalyser: AnalyserNode | null = null;
let speakingBuffer: Float32Array<ArrayBuffer> | null = null;
/** The last state handed to the room, so only a transition is emitted. */
let speakingState = false;
/** `performance.now()` of the last sample above the onset threshold. */
let speakingLastLoud = 0;
let speakingHandler: ((speaking: boolean) => void) | null = null;

/**
 * Derive this participant's speaking state from the live microphone.
 *
 * One `AnalyserNode` on the mic track, sampled four times a second: RMS above
 * {@link SPEAKING_ONSET} starts speech, and it holds for {@link SPEAKING_HOLD_MS}
 * after the last loud sample so the gaps between words do not flicker. Only a
 * transition reaches `onChange` — and, from the room, the wire — so a room of
 * quiet people is silent. A disabled track, a dead track, or a hidden tab forces
 * the signal down at once: the tab is not capturable and the client must not
 * claim speech it is not producing.
 */
export function startSpeakingLoop(onChange: (speaking: boolean) => void): void {
  stopSpeakingLoop();
  speakingHandler = onChange;
  const track = micTrack();
  if (!track || typeof AudioContext === "undefined") return;
  const ctx = new AudioContext();
  const analyser = ctx.createAnalyser();
  analyser.fftSize = 1024;
  // The source is connected to the analyser only, never to `ctx.destination`:
  // this must not play the microphone back into the room.
  ctx.createMediaStreamSource(new MediaStream([track])).connect(analyser);
  void ctx.resume().catch(() => undefined);
  speakingContext = ctx;
  speakingAnalyser = analyser;
  speakingBuffer = new Float32Array(analyser.fftSize);
  speakingState = false;
  speakingLastLoud = 0;
  speakingTimer = window.setInterval(() => sampleSpeaking(track), SPEAKING_POLL_MS);
}

function sampleSpeaking(track: MediaStreamTrack): void {
  const analyser = speakingAnalyser;
  const buffer = speakingBuffer;
  const handler = speakingHandler;
  if (!analyser || !buffer || !handler) return;
  const live =
    track.enabled && track.readyState === "live" && document.visibilityState === "visible";
  let next = false;
  if (live) {
    analyser.getFloatTimeDomainData(buffer);
    // `for..of` yields `number` even under `noUncheckedIndexedAccess`;
    // `buffer[i]` would be `number | undefined` and needs a guard.
    let sum = 0;
    for (const sample of buffer) sum += sample * sample;
    const rms = Math.sqrt(sum / buffer.length);
    const now = performance.now();
    if (rms >= SPEAKING_ONSET) speakingLastLoud = now;
    next = rms >= SPEAKING_ONSET || now - speakingLastLoud < SPEAKING_HOLD_MS;
  } else {
    speakingLastLoud = 0;
  }
  if (next !== speakingState) {
    speakingState = next;
    handler(next);
  }
}

/** Stop the speaking poll and close its audio context. Idempotent. */
export function stopSpeakingLoop(): void {
  if (speakingTimer !== null) {
    window.clearInterval(speakingTimer);
    speakingTimer = null;
  }
  const ctx = speakingContext;
  speakingContext = null;
  speakingAnalyser = null;
  speakingBuffer = null;
  speakingHandler = null;
  speakingState = false;
  speakingLastLoud = 0;
  if (ctx) void ctx.close().catch(() => undefined);
}

/** Close everything and release the camera/microphone and any display capture. */
export function teardown(): void {
  stopSpeakingLoop();
  pubGeneration += 1;
  pubAbort?.abort();
  pubAbort = null;
  pubpc?.close();
  pubpc = null;
  screenSender = null;
  pubChannels.clear();
  subpc?.close();
  subpc = null;
  subChannels.clear();
  reactionsReceived = [];
  subKey = "";
  subGeneration += 1;
  roomId = null;
  remoteOrder = [];
  releaseStream();
  releaseScreen();
  captureError = null;
}

/**
 * Close the old room's transport but keep the camera/microphone capture.
 *
 * A breakout transition is the same person moving to another room, not
 * leaving the call: the publisher/subscriber connections, their data channels
 * and any screen share belong to the room being left and are torn down, while
 * the local camera/mic tracks stay live for the publisher the target room
 * builds. (The next `publish()` reuses them; nothing re-prompts.)
 */
export function teardownForTransition(): void {
  stopSpeakingLoop();
  pubGeneration += 1;
  pubAbort?.abort();
  pubAbort = null;
  pubpc?.close();
  pubpc = null;
  screenSender = null;
  pubChannels.clear();
  subpc?.close();
  subpc = null;
  subChannels.clear();
  reactionsReceived = [];
  subKey = "";
  subGeneration += 1;
  roomId = null;
  remoteOrder = [];
  // The display surface is per-room (the presenter slot does not follow a
  // move), so the share ends here; only the camera/mic capture survives.
  releaseScreen();
}

