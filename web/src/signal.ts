// The signalling socket. One socket per meeting; the server performs the join
// (the passcode rides the query string because a browser WebSocket cannot carry
// headers) and a failed join never upgrades.

export type RosterEntry = {
  user_id: string;
  name: string;
  role: string;
  mic_muted: boolean;
  camera_off: boolean;
  /** The mic is down because a host forced it, not because they chose it. */
  host_muted: boolean;
};

export type MuteMode = "strict" | "allow";

export type ServerMsg =
  | { type: "joined"; room_id: string; you: RosterEntry; roster: RosterEntry[]; mute_mode: MuteMode }
  | { type: "peer_joined"; entry: RosterEntry }
  | { type: "peer_left"; user_id: string }
  | { type: "media_state"; user_id: string; mic_muted: boolean; camera_off: boolean; host_muted: boolean }
  | { type: "room_locked"; locked: boolean }
  | { type: "role_changed"; user_id: string; role: string }
  | { type: "removed"; room_id: string }
  | { type: "expiry_warning"; minutes_left: number }
  | { type: "room_ended" }
  | { type: "error"; code: string; message: string }
  | { type: "pong" };

export type SignalHandlers = {
  onOpen: () => void;
  onMessage: (msg: ServerMsg) => void;
  onClose: () => void;
  onError: (message: string) => void;
};

let socket: WebSocket | null = null;

export function connect(room: string, passcode: string, handlers: SignalHandlers): void {
  close();
  const scheme = location.protocol === "https:" ? "wss" : "ws";
  const query = passcode ? `?passcode=${encodeURIComponent(passcode)}` : "";
  const ws = new WebSocket(
    `${scheme}://${location.host}/api/rooms/${encodeURIComponent(room)}/ws${query}`,
  );
  socket = ws;
  ws.onopen = () => handlers.onOpen();
  ws.onmessage = (event) => {
    try {
      handlers.onMessage(JSON.parse(String(event.data)) as ServerMsg);
    } catch (error) {
      handlers.onError((error as Error).message);
    }
  };
  ws.onerror = () => handlers.onError("socket error");
  ws.onclose = () => {
    if (socket === ws) socket = null;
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
