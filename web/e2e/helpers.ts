// Shared page-driving helpers for the Phase-1 browser gates.
//
// Every verdict in these specs comes from numbers the page itself reports
// through `window.__or` (tiles, RTP counters) or from HTTP responses â€” never
// from "no exception was thrown". The helpers only move the mouse; they do not
// decide anything.

import { expect, Page, Browser } from "@playwright/test";

export type Tile = { id: string; ready: number; w: number; h: number };
export type RosterEntry = {
  participant_id: string;
  name: string;
  role: string;
  mic_muted: boolean;
  camera_off: boolean;
  host_muted: boolean;
};
export type PubStat = { rid: string | null; frames: number; keyFrames: number; bytes: number };
export type SubStats = {
  video: Array<{
    frames: number;
    dropped: number;
    keyFrames: number;
    lost: number;
    packets: number;
    fps: number | null;
    w: number | null;
    h: number | null;
    ssrc: number | null;
  }>;
  rtt: number | null;
};
export type AudioStats = {
  outbound: Array<{ packetsSent: number; bytesSent: number; audioLevel: number | null }>;
  inbound: Array<{
    packetsReceived: number;
    bytesReceived: number;
    totalAudioEnergy: number;
    totalSamplesReceived: number;
    concealedSamples: number;
    silentConcealedSamples: number;
    concealmentEvents: number;
    packetsLost: number;
    insertedSamplesForDeceleration: number;
    removedSamplesForAcceleration: number;
    audioLevel: number | null;
    ssrc: number | null;
    jitterBufferDelay: number;
    jitterBufferEmittedCount: number;
  }>;
  elements: Array<{
    id: string;
    tag: string;
    muted: boolean;
    paused: boolean;
    volume: number;
    readyState: number;
    kinds: string[];
    live: number;
  }>;
  receivers: Array<{
    kind: string;
    mid: string | null;
    enabled: boolean;
    muted: boolean;
    readyState: string;
  }>;
};
export type ScreenSend = {
  contentHint: string | null;
  degradationPreference: string | null;
  maxBitrate: number | null;
  maxFramerate: number | null;
  scaleResolutionDownBy: number | null;
};
/** One synthetic sample for the adaptive tier policy (mirrors `TierSample`). */
export type TierSample = {
  availableOutgoingBitrate?: number | null;
  qualityLimitationReason?: string | null;
  framesPerSecond?: number | null;
};
/** The three rungs of the adaptive screen ladder, best first. */
export type ScreenTierName = "1080p30" | "720p30" | "720p15";
/** The live tier the share holds and whether the adaptive poll is armed. */
export type TierInfo = { tier: ScreenTierName; scale: number; running: boolean } | null;
export type WbState = { open: boolean; activePage: number; pageCount: number; allowDraw: boolean; owner: string };
export type WbObject = { author: string; localSeq: number; z: string; page: number; kind: string };
export type WbPoint = { x: number; y: number };
export type WbPages = { activePage: number; pageCount: number; pages: number[] };
/** The screen-annotation layer's state, as `__or.ann.state()` reports it. */
export type AnnState = {
  active: boolean;
  shareSession: number;
  presenterId: string;
  allow: boolean;
  revision: string;
  objectCount: number;
};
export type AnnObject = { author: string; seq: number; tool: string };
export type AnnRect = { x: number; y: number; w: number; h: number };
export type Ann = {
  state: () => AnnState;
  objects: () => AnnObject[];
  setAllow: (v: boolean) => void;
  clearViewers: () => void;
  drawRectStroke: () => void;
  laserSweep: () => void;
  toggleLayerVisible: (visible: boolean) => void;
  canvasRect: () => AnnRect | null;
};

/** One file offer as the catalog reports it (Phase 4C). */
export type FileOffer = {
  fileId: string;
  name: string;
  size: number;
  senderId: string;
  status: string;
  transferId: string | null;
  progress: number;
};

/** The file-transfer driver surface (`window.__or.files`). */
export type Files = {
  offerFile: (name: string, bytes: number[] | string[]) => string;
  listOffers: () => FileOffer[];
  download: (fileId: string) => Promise<string>;
  cancel: (transferId: string) => void;
  sha256Hex: (bytes: number[]) => string;
  chunkCount: (fileId: string) => number;
  observedChunks: () => number;
};
export type Wb = {
  open: () => void;
  close: () => void;
  state: () => WbState;
  objects: () => WbObject[];
  laserCount: () => number;
  liveStrokeCount: () => number;
  exportPng: () => Promise<{ length: number; base64: string }>;
  pages: () => WbPages;
  setTool: (name: string) => void;
  setAllowDraw: (allow: boolean) => void;
  drawStroke: (points: WbPoint[]) => void;
  drawRect: (a: WbPoint, b: WbPoint) => void;
  drawArrow: (a: WbPoint, b: WbPoint) => void;
  addText: (text: string, at: WbPoint) => void;
  moveLaser: (at: WbPoint) => void;
  eraseAt: (at: WbPoint) => void;
  addPage: () => void;
  selectPage: (page: number) => void;
  undo: () => void;
  redo: () => void;
  clearMine: () => void;
  clearPage: () => void;
};

/** The breakout state one seat renders, as `__or.breakout.state()` reports it. */
export type BreakoutState = {
  active: boolean;
  phase: string;
  roomIndex: number;
  roomId: string;
  isHost: boolean;
  transitioning: boolean;
  remaining: number;
  countdown: number;
  rooms: Array<{ index: number; title: string; memberCount: number }>;
  helpQueue: Array<{ roomIndex: number; requesterName: string }>;
};

/** The breakout driver surface (`window.__or.breakout`). */
export type Breakout = {
  state: () => BreakoutState;
  lastEvent: () => string;
  helpQueue: () => Array<{ roomIndex: number; requesterName: string; receivedAtMs: number }>;
};

export type Zr = {
  tiles: () => Tile[];
  roster: () => RosterEntry[];
  speaking: (on: boolean) => void;
  share: () => { presenterId: string | null; sharePolicy: "all" | "host_only"; sharing: boolean };
  capture: () => { error: string | null; video: boolean; audio: boolean };
  channels: () => { pub: ChanState[]; sub: number };
  subChannelCount: () => number;
  reactions: () => Array<{ kind: number; senderId: string; seq: number; at: number }>;
  wb: Wb;
  ann: Ann;
  files: Files;
  breakout: Breakout;
  screenSend: () => ScreenSend | null;
  screenTier: () => TierInfo;
  screenTierSample: (sample: TierSample) => ScreenTierName;
  screenTierPause: () => void;
  screenTierResume: () => void;
  audioStats: () => Promise<AudioStats | null>;
  pubStats: () => Promise<PubStat[] | null>;
  subStats: () => Promise<SubStats | null>;
};

declare global {
  interface Window {
    __or: Zr;
  }
}

/** Unique-enough id: openroomd may be file-backed across runs. */
export function accountId(prefix: string): string {
  return `${prefix}${Date.now().toString(36)}${Math.floor(Math.random() * 4096).toString(36)}`;
}

/**
 * Load the shell and wait for `__or`.
 *
 * `__or` is assigned by the bundle's last statement, so its presence proves
 * every listener is attached. Waiting for a visible element instead is a race:
 * the HTML parses before main.js runs, and a click in that window is a silent
 * no-op (found the hard way, see docs/perf/p1-e2e.md).
 */
export async function openShell(page: Page): Promise<void> {
  await page.goto("/");
  await page.waitForFunction(() => typeof window.__or === "object");
}

/**
 * Anonymous mode's first screen: there is no account to create, so a "sign-in"
 * is a display name. The name is one field for both doors (create and join).
 */
export async function signIn(page: Page, name: string): Promise<void> {
  await openShell(page);
  await expect(page.locator("#view-welcome")).toBeVisible();
  await page.fill("#f-name", name);
}

/** Accounts mode only (the -Tls and -Lan gates): register and land on welcome. */
export async function registerAccount(page: Page, user: string, pass: string): Promise<void> {
  await openShell(page);
  await page.fill("#f-user", user);
  await page.fill("#f-pass", pass);
  await page.click("#b-register");
  await expect(page.locator("#view-welcome")).toBeVisible();
  // The account's name is the user id; the welcome card lets it be changed.
  await page.fill("#f-name", user);
}

/**
 * The pre-join step, which is now a real screen rather than an automatic
 * hand-off: the preview attempt finishes (successfully or not), then the click
 * that finally joins. Returns the meeting id the screen was showing.
 */
async function enterFromPrejoin(page: Page): Promise<string> {
  await expect(page.locator("#view-prejoin")).toBeVisible();
  await expect(page.locator("#b-join-now")).toBeEnabled();
  const id = (await page.textContent("#prejoin-room"))?.trim() ?? "";
  await page.click("#b-join-now");
  await expect(page.locator("#view-room")).toBeVisible();
  return id;
}

/**
 * Create a room through the welcome card, walk the share screen, then join
 * through pre-join. The person must already have a display name (signIn).
 */
export async function createRoom(page: Page, passcode = "", id = ""): Promise<string> {
  const room = id || accountId("room");
  await page.fill("#f-new-room", room);
  if (passcode) await page.fill("#f-passcode", passcode);
  await page.click("#b-create");
  // The share screen is the host's proof the room exists; entering from it is
  // the same pre-join step a guest gets.
  await expect(page.locator("#view-share")).toBeVisible();
  await expect(page.locator("#share-room")).toHaveText(room);
  await page.click("#b-enter");
  const shown = await enterFromPrejoin(page);
  if (!shown) throw new Error("pre-join opened with an empty room id");
  return shown;
}

/**
 * Create a room with a policy the create screen does not surface yet
 * (mute_mode, ADR-0018): the same API call the form makes, then the same
 * credential hand-off the share screen performs, so the rest of the flow is
 * the UI's.
 */
export async function createRoomViaApi(page: Page, muteMode: string): Promise<string> {
  const room = accountId("apiroom");
  const name = (await page.inputValue("#f-name")) || "host";
  const resp = await page.request.post("/api/rooms", {
    data: { room_id: room, display_name: name, passcode: "", mute_mode: muteMode },
  });
  if (!resp.ok()) throw new Error(`room create failed: ${resp.status()} ${await resp.text()}`);
  const issued = (await resp.json()) as {
    room_id: string;
    participant_id: string;
    token: string;
  };
  // The credential is a secret the page keeps in sessionStorage; writing it
  // here is exactly what the share screen's creator path does.
  await page.evaluate(
    (credential) => sessionStorage.setItem("or.participant", JSON.stringify(credential)),
    {
      room_id: issued.room_id,
      participant_id: issued.participant_id,
      token: issued.token,
      display_name: name,
      passcode: "",
    },
  );
  return room;
}

export async function joinRoom(page: Page, id: string, passcode = ""): Promise<void> {
  await page.fill("#f-room", id);
  if (passcode) await page.fill("#f-join-passcode", passcode);
  await page.click("#join-form button");
  await enterFromPrejoin(page);
}

export async function tiles(page: Page): Promise<Tile[]> {
  return page.evaluate(() => window.__or.tiles());
}

export async function roster(page: Page): Promise<RosterEntry[]> {
  return page.evaluate(() => window.__or.roster());
}

/** The room's screen-share state as the room view paints it. */
export async function shareState(
  page: Page,
): Promise<{ presenterId: string | null; sharePolicy: "all" | "host_only"; sharing: boolean }> {
  return page.evaluate(() => window.__or.share());
}

/**
 * The minted public id of the participant whose display name is `name`.
 *
 * The id is what the DOM's `data-target` carries and what the media plane calls
 * the participant; the name is all a spec knows before it looks. Display names
 * in these fixtures are unique (they are generated per person).
 */
export async function pidOf(page: Page, name: string, ms = 15000): Promise<string> {
  // The roster is eventually consistent: `peer_joined` reaches this page only
  // once the other side's socket has attached, which is well after *their*
  // join form returns. Waiting for the entry is the point; reading once turns a
  // slow handshake into "no roster entry named ...".
  const deadline = Date.now() + ms;
  for (;;) {
    const found = (await roster(page)).find((r) => r.name === name);
    if (found) return found.participant_id;
    if (Date.now() >= deadline) {
      throw new Error(`no roster entry named ${name} after ${ms} ms`);
    }
    await new Promise((r) => setTimeout(r, 100));
  }
}

export async function pubStats(page: Page): Promise<PubStat[]> {
  return (await page.evaluate(() => window.__or.pubStats())) ?? [];
}

export async function subStats(page: Page): Promise<SubStats> {
  return (await page.evaluate(() => window.__or.subStats())) ?? { video: [], rtt: null };
}

export async function audioStats(page: Page): Promise<AudioStats> {
  return (
    (await page.evaluate(() => window.__or.audioStats())) ?? {
      outbound: [],
      inbound: [],
      elements: [],
      receivers: [],
    }
  );
}

export type ChanState = {
  label: string;
  readyState: RTCDataChannelState | "absent";
  bufferedAmount: number;
};

/** The data channels' live state: the publisher's channels and the
 * subscriber's count (0 - it offers no data section). */
export async function chanState(
  page: Page,
): Promise<{ pub: ChanState[]; sub: number }> {
  return page.evaluate(() => window.__or.channels());
}

/** How many data channels the subscriber connection negotiated (always 0). */
export async function subChannelCount(page: Page): Promise<number> {
  return page.evaluate(() => window.__or.subChannelCount());
}

/** The reaction broadcasts this page accepted, newest last. */
export async function reactions(
  page: Page,
): Promise<Array<{ kind: number; senderId: string; seq: number; at: number }>> {
  return page.evaluate(() => window.__or.reactions());
}
/** One round trip for the whiteboard polls: state, objects, lasers, live strokes, pages. */
export async function wbSnapshot(page: Page): Promise<{ state: WbState; objects: WbObject[]; lasers: number; live: number; pages: WbPages }> {
  return page.evaluate(() => ({
    state: window.__or.wb.state(),
    objects: window.__or.wb.objects(),
    lasers: window.__or.wb.laserCount(),
    live: window.__or.wb.liveStrokeCount(),
    pages: window.__or.wb.pages(),
  }));
}

export async function wbState(page: Page): Promise<WbState> {
  return page.evaluate(() => window.__or.wb.state());
}

export async function wbObjects(page: Page): Promise<WbObject[]> {
  return page.evaluate(() => window.__or.wb.objects());
}

export const wbObjectId = (o: WbObject): string => o.author + ":" + o.localSeq;

export async function wbOpen(page: Page): Promise<void> {
  await page.evaluate(() => window.__or.wb.open());
}

export async function wbSetTool(page: Page, name: string): Promise<void> {
  await page.evaluate((n) => window.__or.wb.setTool(n), name);
}

export async function wbDrawStroke(page: Page, points: WbPoint[]): Promise<void> {
  await page.evaluate((pts) => window.__or.wb.drawStroke(pts), points);
}

export async function wbDrawRect(page: Page, a: WbPoint, b: WbPoint): Promise<void> {
  await page.evaluate(({ a, b }) => window.__or.wb.drawRect(a, b), { a, b });
}

export async function wbDrawArrow(page: Page, a: WbPoint, b: WbPoint): Promise<void> {
  await page.evaluate(({ a, b }) => window.__or.wb.drawArrow(a, b), { a, b });
}

export async function wbAddText(page: Page, text: string, at: WbPoint): Promise<void> {
  await page.evaluate(({ text, at }) => window.__or.wb.addText(text, at), { text, at });
}

export async function wbMoveLaser(page: Page, at: WbPoint): Promise<void> {
  await page.evaluate((p) => window.__or.wb.moveLaser(p), at);
}

export async function wbEraseAt(page: Page, at: WbPoint): Promise<void> {
  await page.evaluate((p) => window.__or.wb.eraseAt(p), at);
}

export async function wbExportPng(page: Page): Promise<{ length: number; base64: string }> {
  return page.evaluate(() => window.__or.wb.exportPng());
}

/* -- screen annotation ----------------------------------------------------------------- */

/** The annotation layer's state on one page. */
export async function annState(page: Page): Promise<AnnState> {
  return page.evaluate(() => window.__or.ann.state());
}

/** Committed annotation objects, in z order. */
export async function annObjects(page: Page): Promise<AnnObject[]> {
  return page.evaluate(() => window.__or.ann.objects());
}

/** One round trip: state, objects, picture rect. */
export async function annSnapshot(
  page: Page,
): Promise<{ state: AnnState; objects: AnnObject[]; rect: AnnRect | null }> {
  return page.evaluate(() => ({
    state: window.__or.ann.state(),
    objects: window.__or.ann.objects(),
    rect: window.__or.ann.canvasRect(),
  }));
}

export const annObjectId = (o: AnnObject): string => o.author + ":" + o.seq;

/* -- file transfer --------------------------------------------------------------------- */

/** The room's file offers with their transfer status. */
export async function filesOffers(page: Page): Promise<FileOffer[]> {
  return page.evaluate(() => window.__or.files.listOffers());
}

/** Offer in-memory bytes; returns the SHA-256 hex ("" when refused). */
export async function filesOffer(page: Page, name: string, bytes: number[]): Promise<string> {
  return page.evaluate(({ name, bytes }) => window.__or.files.offerFile(name, bytes), { name, bytes });
}

/** Start a download and wait for it: resolves with the verified SHA-256 ("" on
 *  cancel/failure). */
export async function filesDownload(page: Page, fileId: string): Promise<string> {
  return page.evaluate((id) => window.__or.files.download(id), fileId);
}

/** Start a download without waiting for it (the cancel path). */
export async function filesStartDownload(page: Page, fileId: string): Promise<void> {
  await page.evaluate((id) => {
    void window.__or.files.download(id);
  }, fileId);
}

export async function filesCancel(page: Page, transferId: string): Promise<void> {
  await page.evaluate((id) => window.__or.files.cancel(id), transferId);
}

/** SHA-256 of bytes, computed by the page's own pure-TS implementation. */
export async function filesSha256Hex(page: Page, bytes: number[]): Promise<string> {
  return page.evaluate((b) => window.__or.files.sha256Hex(b), bytes);
}

/** Chunks an offered file needs, from the catalog's size. */
export async function filesChunkCount(page: Page, fileId: string): Promise<number> {
  return page.evaluate((id) => window.__or.files.chunkCount(id), fileId);
}

/** Chunk frames this page received on or-files (a broadcast would raise it). */
export async function filesObservedChunks(page: Page): Promise<number> {
  return page.evaluate(() => window.__or.files.observedChunks());
}

/* -- breakout rooms ------------------------------------------------------------------- */

/** The breakout state this seat renders. */
export async function breakoutState(page: Page): Promise<BreakoutState> {
  return page.evaluate(() => window.__or.breakout.state());
}

/** The last decoded breakout event (`move:...`, `notice:...`, `announcement:...`). */
export async function breakoutLastEvent(page: Page): Promise<string> {
  return page.evaluate(() => window.__or.breakout.lastEvent());
}

/** The host's pending help alerts, oldest first. */
export async function breakoutHelpQueue(
  page: Page,
): Promise<Array<{ roomIndex: number; requesterName: string; receivedAtMs: number }>> {
  return page.evaluate(() => window.__or.breakout.helpQueue());
}

/** The picture rect the page's annotation canvas derived, CSS px. */
export async function annRect(page: Page): Promise<AnnRect | null> {
  return page.evaluate(() => window.__or.ann.canvasRect());
}

/**
 * The rect the video picture should occupy under `object-fit: contain`,
 * computed in the page from the video element's own box and intrinsic size:
 * the independent expectation the annotation layer's geometry is checked
 * against. The last screen tile is used, matching what the stage paints on top.
 */
export async function videoContainRect(page: Page): Promise<AnnRect | null> {
  return page.evaluate(() => {
    const tiles = [...document.querySelectorAll<HTMLElement>("#tiles .tile.screen")];
    const tile = tiles[tiles.length - 1];
    const video = tile?.querySelector("video");
    if (!tile || !video) return null;
    const vr = video.getBoundingClientRect();
    const aspect = video.videoWidth > 0 && video.videoHeight > 0 ? video.videoWidth / video.videoHeight : 16 / 9;
    let w: number;
    let h: number;
    if (vr.width / vr.height >= aspect) {
      h = vr.height;
      w = h * aspect;
    } else {
      w = vr.width;
      h = w / aspect;
    }
    return { x: (vr.width - w) / 2, y: (vr.height - h) / 2, w, h };
  });
}


/**
 * FNV-1a-64 of a participant id, the id a reaction broadcast carries for its
 * sender (`openroom_proto::datachannel::sender_id_for_participant`). Written
 * here independently of the app's own copy, so the E2E test cross-checks the
 * two ends against a third implementation rather than against themselves.
 */
export function fnv1a64(text: string): bigint {
  let hash = 14695981039346656037n;
  for (const byte of new TextEncoder().encode(text)) {
    hash ^= BigInt(byte);
    hash = (hash * 1099511628211n) & 0xffffffffffffffffn;
  }
  return hash;
}

/** What this window's own capture did: the error string is the diagnostic. */
export async function capture(page: Page): Promise<{ error: string | null; video: boolean; audio: boolean }> {
  return page.evaluate(() => window.__or.capture());
}

/** What the screen share actually applied: contentHint and sender parameters. */
export async function screenSend(page: Page): Promise<ScreenSend | null> {
  return page.evaluate(() => window.__or.screenSend());
}

/** The live adaptive tier the share holds, its applied scale, poll state. */
export async function screenTier(page: Page): Promise<TierInfo> {
  return page.evaluate(() => window.__or.screenTier());
}

/** Feed one synthetic tier sample to the live policy; returns the new tier. */
export async function screenTierSample(page: Page, sample: TierSample): Promise<ScreenTierName> {
  return page.evaluate((s) => window.__or.screenTierSample(s), sample);
}

export const audioOut = (a: AudioStats): number =>
  a.outbound.reduce((n, x) => n + x.packetsSent, 0);

/** Decoded-audio energy on the receiving side: the only real "I heard it". */
export const audioEnergy = (a: AudioStats): number =>
  a.inbound.reduce((n, x) => n + x.totalAudioEnergy, 0);

export const audioIn = (a: AudioStats): number =>
  a.inbound.reduce((n, x) => n + x.packetsReceived, 0);

export const audioSamples = (a: AudioStats): number =>
  a.inbound.reduce((n, x) => n + x.totalSamplesReceived, 0);

export const audioConcealed = (a: AudioStats): number =>
  a.inbound.reduce((n, x) => n + x.concealedSamples, 0);

/** The remote tile's decoded picture size â€” the ground truth of which rid arrived. */
export async function remoteTile(page: Page): Promise<Tile | undefined> {
  const all = await tiles(page);
  return all.find((t) => t.id.startsWith("tile-remote") && t.w > 0);
}

/** The local (camera) tile â€” must NOT change size when a remote layer switches. */
export async function localTile(page: Page): Promise<Tile | undefined> {
  return (await tiles(page)).find((t) => t.id === "tile-local");
}

export type Poll = { ok: boolean; last: unknown; attempts: number };

/** Poll a page-side probe until `predicate` holds; returns the last sample. */
export async function poll<T>(
  probe: () => Promise<T>,
  predicate: (sample: T) => boolean,
  ms: number,
  what: string,
): Promise<T> {
  const deadline = Date.now() + ms;
  let last: T | undefined;
  while (Date.now() < deadline) {
    last = await probe();
    if (predicate(last)) return last;
    await new Promise((r) => setTimeout(r, 400));
  }
  throw new Error(
    `timed out after ${ms} ms waiting for ${what}; last sample: ${JSON.stringify(last)}`,
  );
}

/** Same-origin fetch from inside the page, as the participant the tab holds. */
export async function apiJson(
  page: Page,
  path: string,
  body?: unknown,
): Promise<{ status: number; json: unknown }> {
  const arg = { path, body: body === undefined ? null : JSON.stringify(body) };
  return page.evaluate(async ({ path, body }) => {
    // The participant endpoints (media stats, layer switch) ask who is calling
    // with a bearer credential — the same secret the tab already holds for the
    // socket. A test that forgot it would measure a 401, not the media plane.
    let token = "";
    try {
      const held = JSON.parse(sessionStorage.getItem("or.participant") ?? "{}") as {
        token?: string;
      };
      token = held.token ?? "";
    } catch {
      token = "";
    }
    const headers: Record<string, string> = {};
    if (body !== null) headers["content-type"] = "application/json";
    if (token) headers["authorization"] = `Bearer ${token}`;
    const res = await fetch(path, {
      method: body === null ? "GET" : "POST",
      headers,
      body: body ?? undefined,
    });
    const text = await res.text();
    let json: unknown = null;
    try {
      json = text ? JSON.parse(text) : null;
    } catch {
      json = text;
    }
    return { status: res.status, json };
  }, arg);
}

export type SfuStats = {
  uptime_s: number;
  clients?: number;
  keyframe_requests: number;
  keyframe_relayed?: number;
  switches_total: number;
  frames_in: number;
  writes_forwarded: number;
  high_streams: number;
  receiver_streams: number;
  skips?: Record<string, number>;
  per_pub?: Array<{
    label: string;
    frames_in: number;
    audio_frames: number;
    video_frames: number;
  }>;
  per_sub?: Array<{
    label: string;
    streams: number;
    high_streams: number;
    sent_frames: number;
    sent_audio: number;
    stalls: number;
    switches: number;
  }>;
};

export async function sfuStats(page: Page): Promise<SfuStats> {
  const r = await apiJson(page, "/api/media/stats");
  if (r.status !== 200) throw new Error(`/api/media/stats -> ${r.status}`);
  return r.json as SfuStats;
}

/**
 * Audio writes the SFU made to a subscriber, summed over every session carrying
 * that label. A session can appear more than once (a rebuilt subscriber leaves
 * the old SFU client behind until ICE reaps it), and the live one is not
 * necessarily first â€” reading it by `find` measures the corpse.
 */
export const subAudioWrites = (s: SfuStats, label: string): number =>
  (s.per_sub ?? []).filter((x) => x.label === label).reduce((n, x) => n + x.sent_audio, 0);

/** Audio frames the SFU received from that publisher. */
export const pubAudioFrames = (s: SfuStats, label: string): number =>
  (s.per_pub ?? []).filter((x) => x.label === label).reduce((n, x) => n + x.audio_frames, 0);

export type Pair = {
  room: string;
  alice: Page;
  bob: Page;
  aliceName: string;
  bobName: string;
  /** The minted public ids, which is what `data-target` and the SFU use. */
  aliceId: string;
  bobId: string;
  close: () => Promise<void>;
};

/** Display name for alice, create a room, bob joins it â€” through the UI. */
export async function twoPersonRoom(
  browser: Browser,
  permissions: string[] = [],
  opts: { muteMode?: string } = {},
): Promise<Pair> {
  const ctxA = await browser.newContext();
  const ctxB = await browser.newContext();
  if (permissions.length) {
    await ctxA.grantPermissions(permissions);
    await ctxB.grantPermissions(permissions);
  }
  const alice = await ctxA.newPage();
  const bob = await ctxB.newPage();

  const aliceName = accountId("e2ea");
  const bobName = accountId("e2eb");
  await signIn(alice, aliceName);
  const room = opts.muteMode
    ? await createRoomViaApi(alice, opts.muteMode)
    : await createRoom(alice);
  if (opts.muteMode) await joinRoom(alice, room);
  await signIn(bob, bobName);
  await joinRoom(bob, room);

  return {
    room,
    alice,
    bob,
    aliceName,
    bobName,
    aliceId: await pidOf(alice, aliceName),
    bobId: await pidOf(alice, bobName),
    close: async () => {
      await ctxA.close();
      await ctxB.close();
    },
  };
}

/**
 * Replace the desktop picker with a canvas that repaints, so a captured surface
 * is a real video track without needing a headless desktop. Written as an init
 * script: a page or context installs it with `addInitScript` before the first
 * navigation. Only the picker is stood in for — the returned track goes through
 * the real encoder and RTCPeerConnection, so every hop downstream is exercised.
 */
export function fakeDisplayInit(): void {
  navigator.mediaDevices.getDisplayMedia = async (): Promise<MediaStream> => {
    const canvas = document.createElement("canvas");
    canvas.width = 960;
    canvas.height = 540;
    const ctx = canvas.getContext("2d");
    let tick = 0;
    // A moving, high-contrast surface: a black screen would encode too few
    // frames to distinguish "forwarded" from "stalled".
    const timer = window.setInterval(() => {
      if (!ctx) return;
      tick += 1;
      ctx.fillStyle = `hsl(${(tick * 6) % 360} 65% 40%)`;
      ctx.fillRect(0, 0, canvas.width, canvas.height);
      ctx.fillStyle = "#ffffff";
      ctx.font = "40px sans-serif";
      ctx.fillText(`shared screen ${tick}`, 32, 72);
    }, 60);
    const stream = canvas.captureStream(15);
    for (const track of stream.getVideoTracks()) {
      track.addEventListener("ended", () => window.clearInterval(timer));
    }
    return stream;
  };
}

/** Install {@link fakeDisplayInit} on one page before it navigates. */
export async function installFakeDisplay(page: Page): Promise<void> {
  await page.addInitScript(fakeDisplayInit);
}

export const totalDecoded = (s: SubStats | null): number =>
  (s?.video ?? []).reduce((n, v) => n + v.frames, 0);

export const totalKeyFrames = (s: SubStats | null): number =>
  (s?.video ?? []).reduce((n, v) => n + v.keyFrames, 0);

export const totalEncoded = (p: PubStat[]): number => p.reduce((n, v) => n + v.frames, 0);

/** Keyframes one rid's encoder has produced so far (the PLI's far end). */
export const encodedKeyFrames = (p: PubStat[], rid: string): number =>
  p.filter((x) => x.rid === rid).reduce((n, x) => n + x.keyFrames, 0);

