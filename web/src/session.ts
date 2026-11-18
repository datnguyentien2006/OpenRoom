// What this tab knows about itself between screens.
//
// Two kinds of state live here, kept apart on purpose:
//
//  * the display name — not a secret, remembered for this tab;
//  * the participant credential — a secret the server minted, kept in
//    sessionStorage and nowhere else.
//
// sessionStorage dies with the tab and is not shared between tabs; localStorage
// would outlive both and leave a room credential on a borrowed machine. The
// credential is never put in a URL, a query string or a cookie: it travels to
// the socket as the `zr.auth.<token>` subprotocol and to the HTTP surface as a
// bearer header, both of which stay out of history and `Referer`.

export type Credential = {
  room_id: string;
  participant_id: string;
  token: string;
  display_name: string;
  /** The room passcode this tab was given, if any. Session-only, like the rest. */
  passcode?: string;
};

/** The shape `room.ts` and the roster use for "this participant". */
export type Me = { participant_id: string; display_name: string };

export type PendingJoin = { room: string; passcode: string };

const CRED_KEY = "zr.participant";
const NAME_KEY = "zr.name";

// A tab in a locked-down browser can refuse storage. None of this is worth an
// exception: without a credential the person joins again, and without a name
// they type one again.

function read(key: string): string | null {
  try {
    return sessionStorage.getItem(key);
  } catch {
    return null;
  }
}

function write(key: string, value: string): void {
  try {
    sessionStorage.setItem(key, value);
  } catch {
    /* not fatal */
  }
}

function drop(key: string): void {
  try {
    sessionStorage.removeItem(key);
  } catch {
    /* not fatal */
  }
}

function isCredential(value: unknown): value is Credential {
  if (typeof value !== "object" || value === null) return false;
  const c = value as Record<string, unknown>;
  return (
    typeof c["room_id"] === "string" &&
    typeof c["participant_id"] === "string" &&
    typeof c["token"] === "string" &&
    typeof c["display_name"] === "string" &&
    c["token"] !== ""
  );
}

/** The credential this tab holds, if any. */
export function getCredential(): Credential | null {
  const raw = read(CRED_KEY);
  if (!raw) return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    return isCredential(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

export function saveCredential(credential: Credential): void {
  write(CRED_KEY, JSON.stringify(credential));
}

export function clearCredential(): void {
  drop(CRED_KEY);
}

/** The credential for a specific room; a credential for another room is not it. */
export function credentialFor(room: string): Credential | null {
  const held = getCredential();
  return held && held.room_id === room ? held : null;
}

/** The participant view of this tab, shaped for the code that renders it. */
export function getMe(): Me | null {
  const held = getCredential();
  if (!held) return null;
  return { participant_id: held.participant_id, display_name: held.display_name };
}

export function getDisplayName(): string {
  return read(NAME_KEY) ?? "";
}

export function setDisplayName(name: string): void {
  write(NAME_KEY, name);
}

// A `#join=...` link asks to join a specific meeting. It is held in memory
// only, and it does not survive a reload: a passcode in a URL is read, used,
// and then removed from the address bar (see `main.ts`).
let pending: PendingJoin | null = null;

export function setPendingJoin(next: PendingJoin | null): void {
  pending = next;
}

export function takePendingJoin(): PendingJoin | null {
  const next = pending;
  pending = null;
  return next;
}