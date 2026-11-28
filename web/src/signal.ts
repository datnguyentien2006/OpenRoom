// The signalling socket. One socket per meeting.
//
// Connection = attach: the socket presents the credential the join endpoint
// minted as a subprotocol name. A browser WebSocket cannot set headers, and a
// token in a query string would land in every log and `Referer`; the protocol
// list is the only header a browser will write. The family name `zr.v1` is
// offered first so the handshake stays valid, and the server answers with it â€”
// it never echoes the credential back.

/** The protocol family this client speaks; the server selects it. */
const PROTOCOL = "zr.v1";

/** How the credential is spelled inside the protocol list. */
const TOKEN_PREFIX = "zr.auth.";

export type RosterEntry = {
  participant_id: string;
  name: string;
  role: string;
  mic_muted: boolean;
  camera_off: boolean;
  /** The mic is down because a host forced it, not because they chose it. */
  host_muted: boolean;
};

export type MuteMode = "strict" | "allow";

/** Who may start a screen share: `all` (the product default) or `host_only`. */
export type SharePolicy = "all" | "host_only";

export type ServerMsg =
  | {
      type: "joined";
      room_id: string;
      you: RosterEntry;
      roster: RosterEntry[];
      mute_mode: MuteMode;
      /** Unix seconds: the room's creation time, the server's clock, and the plan's deadline if any. */
      started_at: number;
      server_now: number;
      ends_at: number | null;
      /** Who may share here. Optional on the wire; `all` when a server predates it. */
      share_policy?: SharePolicy;
      /** The participant presenting their screen, if any: a joiner builds the Stage at once. */
      presenter_id?: string | null;
    }
  | { type: "peer_joined"; entry: RosterEntry }
  | { type: "peer_left"; participant_id: string }
  | { type: "media_state"; participant_id: string; mic_muted: boolean; camera_off: boolean; host_muted: boolean }
  | { type: "room_locked"; locked: boolean }
  | { type: "roster"; roster: RosterEntry[] }
  | { type: "removed"; room_id: string }
  | { type: "expiry_warning"; minutes_left: number }
  | { type: "room_ended" }
  | { type: "presenter_changed"; presenter_id: string | null }
  | { type: "share_policy_changed"; policy: SharePolicy }
  | { type: "error"; code: string; message: string }
  | { type: "pong" };

export type SignalHandlers = {
  onOpen: () => void;
  onMessage: (msg: ServerMsg) => void;
  onClose: () => void;
  onError: (message: string) => void;
  /**
   * The socket was refused before it ever opened. The server answers an
   * unseated credential with 401 on the handshake, so a browser sees a bare
   * error; this separates "the door said no" from "the connection dropped
   * later", which are different recoveries.
   */
  onRefused?: () => void;
};

let socket: WebSocket | null = null;

export function connect(room: string, token: string, handlers: SignalHandlers): void {
  close();
  const scheme = location.protocol === "https:" ? "wss" : "ws";
  const ws = new WebSocket(
    `${scheme}://${location.host}/api/rooms/${encodeURIComponent(room)}/ws`,
    [PROTOCOL, `${TOKEN_PREFIX}${token}`],
  );
  socket = ws;
  let opened = false;
  let refused = false;
  /** Once each: a refused handshake fires both `error` and `close`. */
  const refuse = (): void => {
    if (opened || refused) return;
    refused = true;
    handlers.onRefused?.();
  };
  ws.onopen = () => {
    opened = true;
    handlers.onOpen();
  };
  ws.onmessage = (event) => {
    try {
      handlers.onMessage(JSON.parse(String(event.data)) as ServerMsg);
    } catch (error) {
      handlers.onError((error as Error).message);
    }
  };
  ws.onerror = () => {
    if (handlers.onRefused && !opened) refuse();
    else handlers.onError("socket error");
  };
  ws.onclose = () => {
    if (socket === ws) socket = null;
    if (!opened && handlers.onRefused) {
      refuse();
      return;
    }
    handlers.onClose();
  };
}

export function send(message: unknown): void {
  if (socket && socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify(message));
}

export function close(): void {
  const ws = socket;
  socket = null;
  ws?.close();
}

