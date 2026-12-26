// The HTTP surface the shell uses.
//
// A non-2xx becomes an Error carrying the status and the server's own body, so
// the screens show the reason the server gave ("too many failed join attempts
// for this room...") rather than a generic failure.

import { credentialFor } from "./session";
import type {
  BreakoutAnnounceRequest,
  BreakoutCloseRequest,
  BreakoutExtendRequest,
  BreakoutJoinRequest,
  BreakoutMoveRequest,
  BreakoutOpenRequest,
  BreakoutSnapshot,
  BreakoutTreeState,
  TransitionGrant,
} from "./breakout";

export type AuthMode = "anonymous" | "accounts";

export type RoomIdRules = { min_len: number; max_len: number; require_all_classes: boolean };

/**
 * The domain's display-name ceiling (`DisplayName::new`), in grapheme
 * clusters. The server is the authority; this check lets the form say the
 * same thing without a round trip.
 */
export const DISPLAY_NAME_MAX = 64;

/**
 * The name as the server will store it: NFC, and counted the way a reader
 * counts. `Intl.Segmenter` counts grapheme clusters, so a combining sequence
 * ("Nguye" + circumflex + tilde) is one character, not three, and the same
 * name typed decomposed or precomposed is one name in the room.
 */
export function cleanDisplayName(name: string): string {
  const nfc = name.normalize("NFC");
  const length = [...new Intl.Segmenter().segment(nfc)].length;
  if (length === 0) throw new Error("display name must not be empty");
  if (length > DISPLAY_NAME_MAX) {
    throw new Error(`display name must be at most ${DISPLAY_NAME_MAX} characters`);
  }
  if (/\p{Cc}/u.test(nfc)) throw new Error("display name must not contain control characters");
  if (/[\u200E\u200F\u202A-\u202E\u2066-\u2069]/u.test(nfc)) {
    throw new Error("display name must not contain a bidi control");
  }
  if (/\p{Cf}/u.test(nfc)) throw new Error("display name must not contain invisible characters");
  return nfc;
}

/** What the deployment tells the shell before it paints. */
export type Mode = {
  auth_mode: AuthMode;
  room_id: RoomIdRules;
  display_name_max: number;
  /** Media host candidates the server advertises (diagnostic; not needed to connect). */
  media_advertise: string[];
  /** Public page URL for invitation links, or null to use the address bar. */
  public_base_url: string | null;
};

/** The account, in accounts mode only. */
export type Me = { user_id: string; display_name: string };

/** What a client needs to act as the participant it just became. */
export type Issued = {
  room_id: string;
  participant_id: string;
  token: string;
  has_passcode: boolean;
  /**
   * A breakout transition this credential must take (reconnect affinity:
   * seated in Main while the breakout still holds an assignment). The room
   * snapshot repeats it, so the client follows it from there.
   */
  transition?: TransitionGrant | null;
};

export async function api<T>(
  path: string,
  body?: unknown,
  token?: string,
  signal?: AbortSignal,
): Promise<T> {
  const headers: Record<string, string> = {};
  if (body !== undefined) headers["content-type"] = "application/json";
  // The participant credential, when the call acts as a participant. It is not
  // a cookie: a bearer header stays out of titles, history and `Referer`.
  if (token) headers["authorization"] = `Bearer ${token}`;
  const res = await fetch(path, {
    method: body === undefined ? "GET" : "POST",
    headers: Object.keys(headers).length ? headers : undefined,
    credentials: "same-origin",
    body: body === undefined ? undefined : JSON.stringify(body),
    signal,
  });
  if (!res.ok) {
    const text = await res.text().catch(() => "");
    throw new Error(`${res.status} ${text}`.trim());
  }
  const text = await res.text();
  return (text ? JSON.parse(text) : null) as T;
}

/**
 * The deployment's identity policy. This is the only call the shell makes
 * before choosing a first screen: anonymous deployments have no `/api/me`, so
 * asking it and treating failure as "signed out" is what used to strand the
 * product on a sign-in form that could not work.
 */
export async function fetchMode(): Promise<Mode> {
  const mode = await api<Mode>("/api/mode");
  // A deployment can pin the page URL its invitation links must use — the LAN
  // address — even when this browser opened the page on localhost.
  publicBaseUrl = mode.public_base_url?.trim() || null;
  return mode;
}

/** The configured public page URL for invitation links, or null. */
export function getPublicBaseUrl(): string | null {
  return publicBaseUrl;
}

let publicBaseUrl: string | null = null;

/** The signed-in account, or null when there is no valid session. */
export async function fetchMe(): Promise<Me | null> {
  try {
    return await api<Me>("/api/me");
  } catch {
    return null;
  }
}

export async function createRoom(input: {
  room_id: string;
  display_name: string;
  passcode: string;
  mute_mode?: string;
}): Promise<Issued> {
  return api<Issued>("/api/rooms", { ...input, display_name: cleanDisplayName(input.display_name) });
}

/** Mint (or re-attach) the credential for a room. */
export async function joinRoom(
  room: string,
  input: {
    display_name: string;
    passcode?: string;
    token?: string;
    /** The short-lived grant a breakout move handed this client. */
    transition_token?: string;
  },
): Promise<Issued> {
  return api<Issued>(`/api/rooms/${encodeURIComponent(room)}/join`, {
    ...input,
    display_name: cleanDisplayName(input.display_name),
  });
}

/**
 * Which content a video m-line carries, in the offer's own m-line order. The
 * wire spelling is snake_case (`camera` | `screen`) and it is *positional*:
 * `video_kinds[k]` describes the k-th `m=video` section. The SFU binds a screen
 * share from this list instead of counting mids, and refuses a shape it cannot
 * map (see `OfferBody::video_kinds`). Omitted entirely for the camera-only
 * shape, which is what every client sent before screen share existed.
 */
export type VideoKind = "camera" | "screen";

export async function offer(
  room: string,
  kind: "pub" | "sub",
  sdp: string,
  opts: { wanted?: string[]; videoKinds?: VideoKind[] } = {},
  signal?: AbortSignal,
): Promise<RTCSessionDescriptionInit> {
  const held = credentialFor(room);
  const body: Record<string, unknown> = { kind, sdp: { type: "offer", sdp } };
  // Only send the fields that are meaningful for this shape, so a camera-only
  // offer stays byte-identical to the one older servers accept.
  if (opts.wanted && opts.wanted.length) body.wanted = opts.wanted;
  if (opts.videoKinds && opts.videoKinds.length) body.video_kinds = opts.videoKinds;
  return api<RTCSessionDescriptionInit>(
    `/api/rooms/${encodeURIComponent(room)}/offer`,
    body,
    held?.token,
    signal,
  );
}

/** One room's screen-share state, as `GET /api/rooms/{id}/state` reports it. */
export type ShareState = { share_policy: "all" | "host_only"; presenter_id: string | null };

type PostResult = { ok: boolean; status: number; body: unknown; error: string };

/**
 * A participant POST that returns the status instead of throwing. The share
 * endpoints use their status as meaning (409 = someone else holds the stage),
 * so a thrown error would erase the one fact the UI needs.
 */
async function participantPost(room: string, path: string, body?: unknown): Promise<PostResult> {
  const held = credentialFor(room);
  const headers: Record<string, string> = {};
  if (body !== undefined) headers["content-type"] = "application/json";
  if (held?.token) headers["authorization"] = `Bearer ${held.token}`;
  const res = await fetch(`/api/rooms/${encodeURIComponent(room)}/${path}`, {
    method: "POST",
    headers: Object.keys(headers).length ? headers : undefined,
    credentials: "same-origin",
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text().catch(() => "");
  let parsed: unknown = null;
  try {
    parsed = text ? JSON.parse(text) : null;
  } catch {
    parsed = null;
  }
  const error =
    parsed && typeof parsed === "object" && typeof (parsed as { error?: unknown }).error === "string"
      ? (parsed as { error: string }).error
      : text.trim();
  return { ok: res.ok, status: res.status, body: parsed, error };
}

/**
 * `POST /api/rooms/{id}/share` — claim the single presenter slot for yourself.
 *
 * The server is the authority: 409 means another participant is presenting and
 * is *not* preempted; 403 means the room's policy forbids this role. The caller
 * captures first and releases the capture when this does not resolve `ok`, so a
 * picker that never resolves cannot claim a slot with nothing behind it.
 */
export async function startShare(
  room: string,
): Promise<{ ok: true; presenterId: string } | { ok: false; status: number; error: string }> {
  const r = await participantPost(room, "share");
  if (!r.ok) return { ok: false, status: r.status, error: r.error };
  const presenterId =
    r.body && typeof r.body === "object"
      ? String((r.body as { presenter_id?: unknown }).presenter_id ?? "")
      : "";
  return { ok: true, presenterId };
}

/** `POST /api/rooms/{id}/stop-share` — end a share (self or a moderated stop). */
export async function stopShare(
  room: string,
  participantId: string,
): Promise<{ ok: boolean; status: number; error: string }> {
  const r = await participantPost(room, "stop-share", { participant_id: participantId });
  return { ok: r.ok, status: r.status, error: r.error };
}

/** `POST /api/rooms/{id}/share-policy` — host/co-host narrows or reopens sharing. */
export async function setSharePolicy(
  room: string,
  policy: "all" | "host_only",
): Promise<{ ok: boolean; status: number; error: string }> {
  const r = await participantPost(room, "share-policy", { policy });
  return { ok: r.ok, status: r.status, error: r.error };
}

/* -- breakout rooms -------------------------------------------------------- */

/**
 * The participant credential for a breakout call. The room in the path may be
 * any room in the meeting tree (the server locates the token in the tree), so
 * the caller may pass the token it holds even when the path names Main.
 */
function breakoutToken(room: string, token?: string): string | undefined {
  return token ?? credentialFor(room)?.token;
}

function breakoutPath(room: string, verb: string): string {
  return `/api/rooms/${encodeURIComponent(room)}/breakout${verb ? `/${verb}` : ""}`;
}

/** `GET /api/rooms/{id}/breakout` — the authoritative snapshot for the caller. */
export async function breakoutStatus(room: string, token?: string): Promise<BreakoutSnapshot> {
  return api<BreakoutSnapshot>(breakoutPath(room, ""), undefined, breakoutToken(room, token));
}

/** `POST /api/rooms/{id}/breakout/open` (host only). */
export async function breakoutOpen(
  room: string,
  req: BreakoutOpenRequest,
  token?: string,
): Promise<BreakoutSnapshot> {
  return api<BreakoutSnapshot>(breakoutPath(room, "open"), req, breakoutToken(room, token));
}

/** `POST /api/rooms/{id}/breakout/move` (host only). */
export async function breakoutMove(
  room: string,
  req: BreakoutMoveRequest,
  token?: string,
): Promise<BreakoutTreeState | null> {
  return api<BreakoutTreeState | null>(breakoutPath(room, "move"), req, breakoutToken(room, token));
}

/** `POST /api/rooms/{id}/breakout/join` (self-select, return, host hop). */
export async function breakoutJoin(
  room: string,
  req: BreakoutJoinRequest,
  token?: string,
): Promise<BreakoutTreeState | null> {
  return api<BreakoutTreeState | null>(breakoutPath(room, "join"), req, breakoutToken(room, token));
}

/** `POST /api/rooms/{id}/breakout/announce` (host only). */
export async function breakoutAnnounce(
  room: string,
  req: BreakoutAnnounceRequest,
  token?: string,
): Promise<{ sent: boolean }> {
  return api<{ sent: boolean }>(breakoutPath(room, "announce"), req, breakoutToken(room, token));
}

/** `POST /api/rooms/{id}/breakout/help` (a member seated in a breakout). */
export async function breakoutHelp(room: string, token?: string): Promise<{ sent: boolean }> {
  // The endpoint takes no body; `{}` keeps the shared helper on POST.
  return api<{ sent: boolean }>(breakoutPath(room, "help"), {}, breakoutToken(room, token));
}

/** `POST /api/rooms/{id}/breakout/extend` (host only). */
export async function breakoutExtend(
  room: string,
  req: BreakoutExtendRequest,
  token?: string,
): Promise<BreakoutTreeState | null> {
  return api<BreakoutTreeState | null>(breakoutPath(room, "extend"), req, breakoutToken(room, token));
}

/** `POST /api/rooms/{id}/breakout/close` (host only). */
export async function breakoutClose(
  room: string,
  req: BreakoutCloseRequest,
  token?: string,
): Promise<BreakoutTreeState | null> {
  return api<BreakoutTreeState | null>(breakoutPath(room, "close"), req, breakoutToken(room, token));
}