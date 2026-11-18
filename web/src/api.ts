// The HTTP surface the shell uses.
//
// A non-2xx becomes an Error carrying the status and the server's own body, so
// the screens show the reason the server gave ("too many failed join attempts
// for this room...") rather than a generic failure.

import { credentialFor } from "./session";

export type AuthMode = "anonymous" | "accounts";

export type RoomIdRules = { min_len: number; max_len: number; require_all_classes: boolean };

/** What the deployment tells the shell before it paints. */
export type Mode = {
  auth_mode: AuthMode;
  room_id: RoomIdRules;
  display_name_max: number;
};

/** The account, in accounts mode only. */
export type Me = { user_id: string; display_name: string };

/** What a client needs to act as the participant it just became. */
export type Issued = {
  room_id: string;
  participant_id: string;
  token: string;
  has_passcode: boolean;
};

export async function api<T>(path: string, body?: unknown, token?: string): Promise<T> {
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
  return api<Mode>("/api/mode");
}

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
  return api<Issued>("/api/rooms", input);
}

/** Mint (or re-attach) the credential for a room. */
export async function joinRoom(
  room: string,
  input: { display_name: string; passcode?: string; token?: string },
): Promise<Issued> {
  return api<Issued>(`/api/rooms/${encodeURIComponent(room)}/join`, input);
}

export async function offer(
  room: string,
  kind: "pub" | "sub",
  sdp: string,
): Promise<RTCSessionDescriptionInit> {
  const held = credentialFor(room);
  return api<RTCSessionDescriptionInit>(
    `/api/rooms/${encodeURIComponent(room)}/offer`,
    { kind, sdp: { type: "offer", sdp } },
    held?.token,
  );
}