// Media: capture, publish (simulcast), subscribe. The wire decisions â€” which
// rid, which codec order, who receives what â€” live server-side; this module
// only captures, exchanges SDP over HTTP, and reports what happened.
//
// One session at a time: the publisher and subscriber RTCPeerConnections and
// the local stream are module state, torn down together.

import { offer, type VideoKind } from "./api";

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
};

let events: MediaEvents | null = null;
let localStream: MediaStream | null = null;
let screenStream: MediaStream | null = null;
let pubpc: RTCPeerConnection | null = null;
let screenSender: RTCRtpSender | null = null;
let subpc: RTCPeerConnection | null = null;
let captureError: string | null = null;
let subKey = "";
let roomId: string | null = null;
let remoteOrder: Remote[] = [];
/** Serialises publisher rebuilds: two `buildPublisher` calls never interleave. */
let rebuildQueue: Promise<void> = Promise.resolve();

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
  try {
    localStream = await navigator.mediaDevices.getUserMedia({ video, audio });
    captureError = null;
    return localStream;
  } catch (error) {
    captureError = `${(error as Error).name}: ${(error as Error).message}`;
    localStream = null;
    return null;
  }
}

export function releaseStream(): void {
  if (!localStream) return;
  for (const track of localStream.getTracks()) track.stop();
  localStream = null;
}

/** Stop the display tracks after an in-app Stop or a server-forced stop. */
export function releaseScreen(): void {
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
  try {
    const stream = await navigator.mediaDevices.getDisplayMedia({
      video: {
        width: { ideal: 1920, max: 1920 },
        height: { ideal: 1080, max: 1080 },
        frameRate: { ideal: 24, max: 30 },
      },
      audio: false,
    });
    screenStream = stream;
    const track = stream.getVideoTracks()[0];
    if (track) {
      // A live screen share needs a smooth frame rate: `"detail"` tells the UA
      // to favour resolution at the expense of frame rate, which starved a
      // measured 1080p share to ~2 fps.
      track.contentHint = "motion";
      track.addEventListener("ended", () => events?.onScreenEnded());
    }
    return stream;
  } catch (error) {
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

/** Create the simulcast publisher. Returns false when there is nothing to send. */
export async function publish(room: string): Promise<boolean> {
  if (!localStream) return false;
  await queueRebuild(() => buildPublisher(room, null));
  return true;
}

/**
 * Rebuild the publisher around the camera *and* the display track.
 *
 * The wire contract for a screen share is a publisher offer with two `m=video`
 * sections, their `video_kinds` in offer order: `camera` then `screen`, with the
 * audio m-line after them (the shape `zoom-media/tests/screen.rs` accepts). The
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
  return queueRebuild(async () => {
    const track = screenStream?.getVideoTracks()[0];
    if (!track || track.readyState !== "live" || !localStream) return false;
    await buildPublisher(room, track);
    return true;
  });
}

/** Drop the screen m-line by rebuilding the publisher camera-only. */
export async function stopScreenPublish(room: string): Promise<void> {
  // The "is there a publisher?" test runs inside the queue: a rebuild queued
  // ahead of this one owns `pubpc`, so reading it now would test a connection
  // that is about to be replaced.
  await queueRebuild(async () => {
    if (!pubpc || !localStream) return;
    await buildPublisher(room, null);
  });
}

async function buildPublisher(room: string, screen: MediaStreamTrack | null): Promise<void> {
  roomId = room;
  pubpc?.close();
  pubpc = null;
  screenSender = null;
  if (!localStream) return;

  const pc = new RTCPeerConnection({ iceServers: [] });
  pubpc = pc;
  const encodings: RTCRtpEncodingParameters[] = [
    { rid: "q", maxBitrate: 250_000, scaleResolutionDownBy: 4, active: true },
    { rid: "h", maxBitrate: 700_000, scaleResolutionDownBy: 1, active: true },
  ];
  const vtrack = localStream.getVideoTracks()[0];
  const atrack = localStream.getAudioTracks()[0];
  if (!vtrack || !atrack) throw new Error("capture produced no tracks");

  // m-line order is the contract with the SFU: camera, then screen, then audio.
  const video = pc.addTransceiver("video", { direction: "sendrecv", sendEncodings: encodings });
  preferH264(video);
  await video.sender.replaceTrack(vtrack);

  let screenTx: RTCRtpTransceiver | null = null;
  if (screen) {
    // Set the ceiling at creation, not after the first offer: a transceiver
    // that starts at the browser default and is only raised in
    // `tuneScreenSender` ramps from a lower bitrate, the "brief dip" a healthy
    // path still showed. The camera has always set its encodings this way.
    screenTx = pc.addTransceiver("video", {
      direction: "sendrecv",
      sendEncodings: [{ maxBitrate: 3_000_000, maxFramerate: 30, active: true }],
    });
    preferH264(screenTx);
    await screenTx.sender.replaceTrack(screen);
  }

  const audio = pc.addTransceiver("audio", { direction: "sendrecv" });
  await audio.sender.replaceTrack(atrack);

  // Only a screen share needs the tags; the camera-only shape omits the field.
  await exchange(pc, "pub", screen ? { videoKinds: ["camera", "screen"] } : {});
  if (screenTx) await tuneScreenSender(screenTx.sender);
  screenSender = screenTx ? screenTx.sender : null;
}

/**
 * A live screen share is capped at **1280x720** and held there: the scale
 * factor takes a 1920x1080 desktop to 1280x720, a 2560x1440 one to 1280x720,
 * and a source already at or below 720p keeps its own size.
 * `maintain-resolution` stops the encoder trading that resolution away for
 * frame rate.
 *
 * Why 720p and not the source 1080p: measured on the native `zoomd` path
 * (`zr-cua-loop/step2-hd/stageview-probe-*.json`, 40 s windows), the same
 * topology decoded 1920x1080 at 6.4 fps with 78% of screen access units
 * skipped, and 1280x720 at 29.1 fps with 0.4% skipped and none frozen. 720p is
 * the tier the software decoder sustains on that host; the media gate asks for
 * `>= 15 fps`.
 *
 * Why `maintain-resolution` now (iter-11 withdrew it): with `balanced`, the
 * share stair-stepped 1280x720 -> 960x540 -> 640x360 once the native joined,
 * even after the SFU stopped promoting the cameras (`step2-hd` `after` run:
 * floor 640x360, 45% of units skipped). Holding resolution at a 720p ceiling
 * keeps the share sharp and degrades to fewer frames rather than a 1 fps
 * freeze at full 1080p under a constrained path. The cap leaves 44% of the
 * 1080p pixel count to encode, inside the media plan's share budget at the
 * same 3 Mbit/s ceiling.
 */
async function tuneScreenSender(sender: RTCRtpSender): Promise<void> {
  try {
    const params = sender.getParameters();
    params.degradationPreference = "maintain-resolution";
    const [first, ...rest] = params.encodings ?? [];
    params.encodings = [
      {
        ...(first ?? {}),
        maxBitrate: 3_000_000,
        maxFramerate: 30,
        scaleResolutionDownBy: screenScale(sender.track),
      },
      ...rest,
    ];
    await sender.setParameters(params);
  } catch (error) {
    console.warn("screen sender tuning unavailable", error);
  }
}

/**
 * The factor that caps a share at 1280x720 without shrinking one that is
 * already smaller. A fixed factor would be wrong in both directions: 1.5 turns
 * a 1280x720 window share into 853x480, and would leave a 4K desktop at
 * 2560x1440. An unknown capture size leaves the source untouched.
 */
function screenScale(track: MediaStreamTrack | null): number {
  const settings = track?.getSettings();
  const width = settings?.width ?? 0;
  const height = settings?.height ?? 0;
  if (width <= 0 || height <= 0) return 1;
  return Math.max(1, width / 1280, height / 720);
}

/**
 * What the screen share actually applied: the live track's `contentHint` and
 * the screen sender's current `getParameters()`. Read from the sender rather
 * than a cached constant, so a test observes what the UA accepted. `null` when
 * there is no screen share.
 */
export function screenSendInfo(): {
  contentHint: string | null;
  degradationPreference: string | null;
  maxBitrate: number | null;
  maxFramerate: number | null;
  scaleResolutionDownBy: number | null;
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
  };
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
    subKey = key;
    remoteOrder = [];
    events?.onResubscribe();
    return;
  }

  const pc = new RTCPeerConnection({ iceServers: [] });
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
): Promise<void> {
  const local = await pc.createOffer();
  await pc.setLocalDescription(local);
  await gatherIce(pc);
  const answer = await offer(roomId ?? "", kind, pc.localDescription?.sdp ?? "", opts);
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

/** Close everything and release the camera/microphone and any display capture. */
export function teardown(): void {
  pubpc?.close();
  pubpc = null;
  screenSender = null;
  subpc?.close();
  subpc = null;
  subKey = "";
  subGeneration += 1;
  roomId = null;
  remoteOrder = [];
  releaseStream();
  releaseScreen();
  captureError = null;
}

