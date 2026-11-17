// The HTTP surface the shell uses. Every call rides the session cookie
// (`credentials: "same-origin"`); a non-2xx becomes an Error whose message is
// the status plus the server's body, which is what the screens show.

export type Me = { user_id: string; display_name: string };

export async function api<T>(path: string, body?: unknown): Promise<T> {
  const res = await fetch(path, {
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
  return (text ? JSON.parse(text) : null) as T;
}

/** The signed-in account, or null when there is no valid session. */
export async function fetchMe(): Promise<Me | null> {
  try {
    return await api<Me>("/api/me");
  } catch {
    return null;
  }
}

export async function createRoom(passcode: string): Promise<string> {
  const created = await api<{ room_id: string }>("/api/rooms", { passcode });
  return created.room_id;
}

export async function offer(
  room: string,
  kind: "pub" | "sub",
  sdp: string,
): Promise<RTCSessionDescriptionInit> {
  return api<RTCSessionDescriptionInit>(`/api/rooms/${encodeURIComponent(room)}/offer`, {
    kind,
    sdp: { type: "offer", sdp },
  });
}
