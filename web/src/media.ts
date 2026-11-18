// Media: capture, publish (simulcast), subscribe. The wire decisions â€” which
// rid, which codec order, who receives what â€” live server-side; this module
// only captures, exchanges SDP over HTTP, and reports what happened.
//
// One session at a time: the publisher and subscriber RTCPeerConnections and
// the local stream are module state, torn down together.

import { offer } from "./api";

export type Remote = { participant_id: string; name: string };

export type MediaEvents = {
  /** A local stream exists and can be shown in a tile. */
  onLocal: (stream: MediaStream) => void;
  /** A remote video track arrived. `index` is its position in the offer. */
  onRemoteVideo: (trackId: string, stream: MediaStream, index: number) => void;
  /** A remote audio track arrived (needs an element of its own). */
  onRemoteAudio: (track: MediaStreamTrack) => void;
  /** The subscriber is about to be rebuilt: drop the old remote tiles. */
  onResubscribe: () => void;
  /** `play()` on the audio element was rejected. */
  onAudioBlocked: (error: string) => void;
};

let events: MediaEvents | null = null;
let localStream: MediaStream | null = null;
let pubpc: RTCPeerConnection | null = null;
let subpc: RTCPeerConnection | null = null;
let captureError: string | null = null;
let subKey = "";
let roomId: string | null = null;
let remoteOrder: Remote[] = [];

export function setMediaEvents(next: MediaEvents): void {
  events = next;
}

export const getLocalStream = (): MediaStream | null => localStream;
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

/** Create the simulcast publisher. Returns false when there is nothing to send. */
export async function publish(room: string): Promise<boolean> {
  roomId = room;
  if (!localStream) return false;
  const pc = new RTCPeerConnection({ iceServers: [] });
  pubpc = pc;
  const encodings: RTCRtpEncodingParameters[] = [
    { rid: "q", maxBitrate: 250_000, scaleResolutionDownBy: 4, active: true },
    { rid: "h", maxBitrate: 700_000, scaleResolutionDownBy: 1, active: true },
  ];
  const video = pc.addTransceiver("video", { direction: "sendrecv", sendEncodings: encodings });
  const audio = pc.addTransceiver("audio", { direction: "sendrecv" });
  preferH264(video);
  const vtrack = localStream.getVideoTracks()[0];
  const atrack = localStream.getAudioTracks()[0];
  if (!vtrack || !atrack) throw new Error("capture produced no tracks");
  await video.sender.replaceTrack(vtrack);
  await audio.sender.replaceTrack(atrack);
  await exchange(pc, "pub");
  return true;
}

/**
 * Rebuild the subscriber when the set of remote members changes.
 *
 * A roster message that only updates a display name or a mute flag must not
 * rebuild: a rebuild is a new ICE session and a new SFU client, which costs a
 * media gap and leaves a lingering session behind.
 */
export async function syncSubscriber(room: string, remotes: Remote[]): Promise<void> {
  roomId = room;
  const key = remotes.map((r) => r.participant_id).join(",");
  if (key === subKey && subpc) return;
  subKey = key;
  remoteOrder = remotes;
  if (subpc) {
    subpc.close();
    subpc = null;
  }
  // Rebuilt subscriber = new track ids: the previous tiles (and their audio
  // elements) are stale and must go, or the gallery accumulates dead media.
  events?.onResubscribe();
  if (remotes.length === 0) return;

  const pc = new RTCPeerConnection({ iceServers: [] });
  subpc = pc;
  pc.ontrack = (event) => {
    if (event.track.kind === "audio") {
      events?.onRemoteAudio(event.track);
      return;
    }
    // The answer carries no msid, so `event.streams` is empty: build a stream
    // from the track itself. The mid indexes the offer's remote pairs.
    const mid = event.transceiver.mid !== null ? Number(event.transceiver.mid) : 0;
    const index = Math.floor(mid / 2);
    const stream = event.streams[0] ?? new MediaStream([event.track]);
    events?.onRemoteVideo(event.track.id, stream, index);
  };
  for (let i = 0; i < remotes.length; i++) {
    pc.addTransceiver("video", { direction: "recvonly" });
    pc.addTransceiver("audio", { direction: "recvonly" });
  }
  await exchange(pc, "sub");
}

async function exchange(pc: RTCPeerConnection, kind: "pub" | "sub"): Promise<void> {
  const local = await pc.createOffer();
  await pc.setLocalDescription(local);
  await gatherIce(pc);
  const answer = await offer(roomId ?? "", kind, pc.localDescription?.sdp ?? "");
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

/** Close everything and release the camera/microphone. */
export function teardown(): void {
  pubpc?.close();
  pubpc = null;
  subpc?.close();
  subpc = null;
  subKey = "";
  roomId = null;
  remoteOrder = [];
  releaseStream();
  captureError = null;
}

