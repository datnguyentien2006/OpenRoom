// Zoom Rust — Phase 1 UI shell.
//
// TypeScript over native DOM (the S2b verdict; see docs/perf/s2-ui.md). This
// file is glue: every policy decision — who may join, what a subscriber
// receives, which layer is sent — lives server-side. The browser here only
// captures media, exchanges SDP over the HTTP endpoints, and renders what the
// WebSocket tells it.
//
// Wire shapes are pinned by zoom-app's serde (tag = "type", snake_case).

// The E2E driver reads state through this hook; it never drives behaviour.
declare global {
  interface Window {
    __zr: {
      tiles: () => Array<{ ready: number; w: number; h: number }>;
      roster: () => RosterEntry[];
      pubStats: () => Promise<Array<{ rid: string | null; frames: number; bytes: number }> | null>;
      subStats: () => Promise<{
        video: Array<{ frames: number; keyFrames: number; lost: number; packets: number; fps: number | null }>;
        rtt: number | null;
      } | null>;
    };
  }
}

type RosterEntry = {
  user_id: string;
  name: string;
  role: string;
  mic_muted: boolean;
  camera_off: boolean;
};

type ServerMsg =
  | { type: "joined"; room_id: string; you: RosterEntry; roster: RosterEntry[] }
  | { type: "peer_joined"; entry: RosterEntry }
  | { type: "peer_left"; user_id: string }
  | { type: "media_state"; user_id: string; mic_muted: boolean; camera_off: boolean }
  | { type: "error"; code: string; message: string }
  | { type: "pong" };

let me: { user_id: string; display_name: string } | null = null;
let room: string | null = null;
let ws: WebSocket | null = null;
let roster: RosterEntry[] = [];

let localStream: MediaStream | null = null;
let pubpc: RTCPeerConnection | null = null;
let subpc: RTCPeerConnection | null = null;

// -- tiny DOM helpers ---------------------------------------------------------

// Call sites use selector syntax $("#id"); the DOM lookup wants the bare id.
const $ = <T extends HTMLElement>(selector: string): T => {
  const id = selector.startsWith("#") ? selector.slice(1) : selector;
  const el = document.getElementById(id);
  if (!el) throw new Error(`missing #${id}`);
  return el as T;
};

const show = (id: string) => {
  for (const v of document.querySelectorAll<HTMLElement>(".view")) v.hidden = true;
  $(id).hidden = false;
};

const err = (id: string, msg: string | null) => {
  const el = $(id);
  el.hidden = msg === null;
  if (msg !== null) el.textContent = msg;
};

async function api(url: string, body?: unknown): Promise<unknown> {
  const res = await fetch(url, {
    method: body === undefined ? "GET" : "POST",
    headers: body === undefined ? undefined : { "content-type": "application/json" },
    credentials: "same-origin",
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!res.ok) {
    const text = await res.text().catch(() => "");
    throw new Error(`${res.status} ${text}`.trim());
  }
  const text = await res.text();
  return text ? JSON.parse(text) : null;
}

// -- auth ---------------------------------------------------------------------

$("#b-register").addEventListener("click", () => doAuth("register"));
$("#auth-form").addEventListener("submit", (e) => {
  e.preventDefault();
  void doAuth("login");
});

async function doAuth(kind: "login" | "register"): Promise<void> {
  err("auth-error", null);
  const body = {
    user_id: $<HTMLInputElement>("f-user").value.trim(),
    password: $<HTMLInputElement>("f-pass").value,
    display_name: $<HTMLInputElement>("f-name").value.trim(),
  };
  try {
    me = (await api(`/api/${kind}`, body)) as { user_id: string; display_name: string };
    enterLobby();
  } catch (e) {
    err("auth-error", (e as Error).message);
  }
}

function enterLobby() {
  $("#who").textContent = me?.display_name ?? "";
  show("view-lobby");
  // Profile check also proves the cookie round-trips.
  void api("/api/me").catch((e) => err("lobby-error", (e as Error).message));
}

// -- lobby --------------------------------------------------------------------

$("#create-form").addEventListener("submit", (e) => {
  e.preventDefault();
  void createRoom();
});

$("#join-form").addEventListener("submit", (e) => {
  e.preventDefault();
  const id = $<HTMLInputElement>("f-room").value.trim();
  const passcode = $<HTMLInputElement>("f-join-passcode").value;
  void enterRoom(id, passcode);
});

async function createRoom(): Promise<void> {
  err("lobby-error", null);
  const passcode = $<HTMLInputElement>("f-passcode").value;
  try {
    const r = (await api("/api/rooms", { passcode })) as { room_id: string };
    await enterRoom(r.room_id, passcode);
  } catch (e) {
    err("lobby-error", (e as Error).message);
  }
}

// -- room ---------------------------------------------------------------------

async function enterRoom(id: string, passcode: string): Promise<void> {
  err("room-error", null);
  room = id;
  // The WebSocket handler performs the join (passcode rides the query string:
  // a browser socket cannot carry headers). Failed joins never upgrade.
  const qs = passcode ? `?passcode=${encodeURIComponent(passcode)}` : "";
  ws = new WebSocket(
    `${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/api/rooms/${encodeURIComponent(id)}/ws${qs}`,
  );
  ws.onmessage = (ev) => {
    const msg = JSON.parse(String(ev.data)) as ServerMsg;
    void onServer(msg);
  };
  ws.onclose = () => {
    if (room !== null) err("room-error", "socket closed");
  };
  show("view-room");
  $("#room-id").textContent = id;
  await startMedia();
}

async function startMedia(): Promise<void> {
  localStream = await navigator.mediaDevices.getUserMedia({
    video: { width: 1280, height: 720, frameRate: 30 },
    audio: { echoCancellation: true, noiseSuppression: true },
  });
  addTile("local", localStream, me?.display_name ?? "");
  await negotiatePub();
}

// Publisher: one video m-line with two simulcast layers (rid `q`, `h` — the
// names the SFU's policy selects from) plus one audio m-line.
async function negotiatePub(): Promise<void> {
  const pc = new RTCPeerConnection({ iceServers: [] });
  pubpc = pc;
  const enc = [
    { rid: "q", maxBitrate: 250_000, scaleResolutionDownBy: 4, active: true },
    { rid: "h", maxBitrate: 700_000, scaleResolutionDownBy: 1, active: true },
  ];
  const vt = pc.addTransceiver("video", { direction: "sendrecv", sendEncodings: enc });
  const at = pc.addTransceiver("audio", { direction: "sendrecv" });
  preferH264(vt);
  const vtrack = localStream!.getVideoTracks()[0];
  const atrack = localStream!.getAudioTracks()[0];
  if (!vtrack || !atrack) throw new Error("capture produced no tracks");
  await vt.sender.replaceTrack(vtrack);
  await at.sender.replaceTrack(atrack);
  await exchange(pc, "pub");
}

// Subscriber: one recvonly video+audio pair per remote member. The server
// decides the mapping (roster order minus me); a new member means a new
// offer. Phase 1 keeps this simple: rebuild the subscriber from scratch.
async function negotiateSub(): Promise<void> {
  if (subpc) {
    subpc.close();
    subpc = null;
  }
  // Rebuilt subscriber = new track ids: clear the old remote tiles so the
  // gallery doesn't accumulate dead video elements.
  for (const el of [...document.querySelectorAll("#tiles > div")]) {
    if (el.id.startsWith("tile-remote-")) el.remove();
  }
  const remotes = roster.filter((p) => p.user_id !== me?.user_id);
  if (remotes.length === 0) return;
  const pc = new RTCPeerConnection({ iceServers: [] });
  subpc = pc;
  pc.ontrack = (e) => {
    // Audio tracks get no tile of their own: they ride the member's stream
    // (tiles are keyed by the video track; e.streams[0] groups both).
    if (e.track.kind !== "video") return;
    // The SFU answers with one media line per remote member; the mid indexes
    // the remotes array in the same order the offer listed them.
    const mid = e.transceiver.mid !== null ? Number(e.transceiver.mid) : 0;
    const label = remotes[mid]?.name ?? "remote";
    addTile(`remote-${e.track.id}`, e.streams[0] ?? new MediaStream([e.track]), label);
  };
  for (let i = 0; i < remotes.length; i++) {
    pc.addTransceiver("video", { direction: "recvonly" });
    pc.addTransceiver("audio", { direction: "recvonly" });
  }
  await exchange(pc, "sub");
}

// SDP over HTTP: the browser creates the offer, the media thread answers.
// The answer JSON is itself an RTCSessionDescriptionInit (str0m's wire shape).
async function exchange(pc: RTCPeerConnection, kind: "pub" | "sub"): Promise<void> {
  const offer = await pc.createOffer();
  await pc.setLocalDescription(offer);
  await gatherIce(pc);
  const answer = (await api(`/api/rooms/${encodeURIComponent(room!)}/offer`, {
    kind,
    sdp: { type: "offer", sdp: pc.localDescription!.sdp },
  })) as RTCSessionDescriptionInit;
  await pc.setRemoteDescription(answer);
}

function gatherIce(pc: RTCPeerConnection): Promise<void> {
  if (pc.iceGatheringState === "complete") return Promise.resolve();
  return new Promise((resolve) => {
    const done = () => {
      pc.removeEventListener("icegatheringstatechange", check);
      resolve();
    };
    const check = () => {
      if (pc.iceGatheringState === "complete") done();
    };
    pc.addEventListener("icegatheringstatechange", check);
    setTimeout(done, 3000);
  });
}

// D4: H.264 preferred before the offer, so the answer's payload order follows.
function preferH264(t: RTCRtpTransceiver): void {
  try {
    const caps = RTCRtpSender.getCapabilities("video");
    if (!caps) return;
    const h264 = caps.codecs.filter((c) => c.mimeType.toLowerCase() === "video/h264");
    if (h264.length) t.setCodecPreferences([...h264, ...caps.codecs]);
  } catch (e) {
    console.warn("codec preferences unavailable", e);
  }
}

// -- server events --------------------------------------------------------------

async function onServer(msg: ServerMsg): Promise<void> {
  switch (msg.type) {
    case "joined": {
      roster = msg.roster;
      renderRoster();
      await negotiateSub();
      break;
    }
    case "peer_joined": {
      if (!roster.some((p) => p.user_id === msg.entry.user_id)) roster.push(msg.entry);
      renderRoster();
      await negotiateSub();
      break;
    }
    case "peer_left": {
      roster = roster.filter((p) => p.user_id !== msg.user_id);
      renderRoster();
      await negotiateSub();
      break;
    }
    case "media_state": {
      const p = roster.find((x) => x.user_id === msg.user_id);
      if (p) {
        p.mic_muted = msg.mic_muted;
        p.camera_off = msg.camera_off;
        renderRoster();
      }
      break;
    }
    case "error":
      err("room-error", `${msg.code}: ${msg.message}`);
      break;
    case "pong":
      break;
  }
}

// -- tiles and roster -------------------------------------------------------------

function addTile(key: string, stream: MediaStream, label: string): void {
  const tiles = $("#tiles");
  let wrap = document.getElementById(`tile-${key}`);
  if (wrap) {
    const v = wrap.querySelector("video");
    if (v && v.srcObject !== stream) v.srcObject = stream;
    return;
  }
  wrap = document.createElement("div");
  wrap.id = `tile-${key}`;
  const v = document.createElement("video");
  v.autoplay = true;
  v.playsInline = true;
  if (key === "local") v.muted = true; // never hear yourself
  v.srcObject = stream;
  const cap = document.createElement("span");
  cap.textContent = label;
  wrap.append(v, cap);
  tiles.append(wrap);
}

function renderRoster(): void {
  const ul = $("#roster");
  ul.replaceChildren();
  for (const p of roster) {
    const li = document.createElement("li");
    const flags = [p.mic_muted ? "muted" : null, p.camera_off ? "cam off" : null]
      .filter(Boolean)
      .join(", ");
    li.textContent = `${p.name} (${p.role})${flags ? ` — ${flags}` : ""}`;
    ul.append(li);
  }
}

// -- controls -------------------------------------------------------------------

$("#b-mic").addEventListener("click", () => {
  const track = localStream?.getAudioTracks()[0];
  if (!track) return;
  track.enabled = !track.enabled;
  sendMediaState(!track.enabled, $<HTMLButtonElement>("b-cam").classList.contains("off"));
  $("#b-mic").textContent = track.enabled ? "Mic on" : "Mic off";
  $("#b-mic").classList.toggle("off", !track.enabled);
});

$("#b-cam").addEventListener("click", () => {
  const track = localStream?.getVideoTracks()[0];
  if (!track) return;
  track.enabled = !track.enabled;
  sendMediaState($<HTMLButtonElement>("b-mic").classList.contains("off"), !track.enabled);
  $("#b-cam").textContent = track.enabled ? "Cam on" : "Cam off";
  $("#b-cam").classList.toggle("off", !track.enabled);
});

function sendMediaState(mic_muted: boolean, camera_off: boolean): void {
  ws?.send(JSON.stringify({ type: "media_state", mic_muted, camera_off }));
}

// A module, so the `declare global` above merges into Window.
export {};

$("#b-leave").addEventListener("click", () => {
  ws?.close();
  ws = null;
  pubpc?.close();
  pubpc = null;
  subpc?.close();
  subpc = null;
  localStream?.getTracks().forEach((t) => t.stop());
  localStream = null;
  room = null;
  roster = [];
  $("#tiles").replaceChildren();
  enterLobby();
});

// E2E driver hook: a read-only window into what this page actually did —
// the same numbers the S2a gate judged encoder/decoder health by. Nothing
// here changes behaviour; it exists so a test can report facts, not hopes.
window.__zr = {
  tiles: () =>
    [...document.querySelectorAll<HTMLVideoElement>("#tiles video")].map((v) => ({
      ready: v.readyState,
      w: v.videoWidth,
      h: v.videoHeight,
    })),
  roster: () => roster,
  pubStats: async () => {
    const stats = await pubpc?.getStats();
    if (!stats) return null;
    const out: Array<{ rid: string | null; frames: number; bytes: number }> = [];
    stats.forEach((r) => {
      if (r.type === "outbound-rtp" && r.kind === "video")
        out.push({ rid: r.rid ?? null, frames: r.framesEncoded ?? 0, bytes: r.bytesSent ?? 0 });
    });
    return out;
  },
  subStats: async () => {
    const stats = await subpc?.getStats();
    if (!stats) return null;
    const vid: Array<{ frames: number; keyFrames: number; lost: number; packets: number; fps: number | null }> = [];
    let rtt: number | null = null;
    stats.forEach((r) => {
      if (r.type === "inbound-rtp" && r.kind === "video")
        vid.push({
          frames: r.framesDecoded ?? 0,
          keyFrames: r.keyFramesDecoded ?? 0,
          lost: r.packetsLost ?? 0,
          packets: r.packetsReceived ?? 0,
          fps: r.framesPerSecond ?? null,
        });
      if (r.type === "candidate-pair" && r.nominated && r.currentRoundTripTime != null)
        rtt = r.currentRoundTripTime * 1000;
    });
    return { video: vid, rtt };
  },
};
