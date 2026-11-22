//! The meeting socket: presence, roster and control events.
//!
//! JSON over the WebSocket, deliberately small. The enum grows when a phase
//! needs a new event, and it grows *additively*: older clients ignore fields
//! they do not know, and an event they do not know is a decode error the
//! adapter reports rather than a silent no-op.

use serde::{Deserialize, Serialize};

/// The subprotocol the socket is answered with. A browser offers it alongside
/// the credential; the server selects this one so the handshake stays valid.
///
/// It lives here, beside the messages, because both ends of one handshake read
/// it: the adapter that selects it (`zoom-http`) and every client that offers
/// it. Two copies of the string would be one rename away from a handshake that
/// fails with no compile error — which is the drift this crate exists to stop.
pub const SUBPROTOCOL: &str = "zr.v1";

/// The credential, when it travels as a subprotocol name, is prefixed with
/// this. The prefix keeps the secret self-describing in a list of protocols
/// (`zr.v1, zr.auth.<token>`) and keeps a bare token from being mistaken for a
/// protocol name if we ever add another.
pub const TOKEN_PROTOCOL_PREFIX: &str = "zr.auth.";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RosterEntry {
    pub participant_id: String,
    pub name: String,
    /// "host" | "cohost" | "guest"
    pub role: String,
    pub mic_muted: bool,
    pub camera_off: bool,
    /// The mic is down because a host forced it, not because the participant
    /// chose it (ADR-0018). The client needs the distinction: in strict mode
    /// the mic control is not theirs until the host releases it.
    pub host_muted: bool,
}

/// Client → server.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    /// This participant's own presence state changed.
    MediaState {
        mic_muted: bool,
        camera_off: bool,
    },
    Ping,
}

/// Server → client.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Sent once, right after the socket is accepted and the join succeeded.
    Joined {
        room_id: String,
        you: RosterEntry,
        roster: Vec<RosterEntry>,
        /// "strict" | "allow" — the room's host-mute policy (ADR-0018).
        mute_mode: String,
        /// Unix seconds: when the room was opened. The meeting clock counts
        /// elapsed time from here, so it survives a reload and a rejoin.
        started_at: u64,
        /// Unix seconds on the server now. Paired with `started_at` so the
        /// client can tick without trusting the local clock.
        server_now: u64,
        /// Unix seconds when the plan ends the meeting, or `None` when it has
        /// no duration limit.
        ends_at: Option<u64>,
    },
    PeerJoined {
        entry: RosterEntry,
    },
    PeerLeft {
        participant_id: String,
    },
    MediaState {
        participant_id: String,
        mic_muted: bool,
        camera_off: bool,
        /// The mic is down because a host forced it (ADR-0018). `mic_muted`
        /// alone cannot tell a self-mute from a host mute, and the two are
        /// opposite for the participant: one is a choice, the other a rule.
        host_muted: bool,
    },
    /// Host or co-host locked/unlocked the room.
    RoomLocked {
        locked: bool,
    },
    /// The room's roster after a role change (host transfer, co-host
    /// appointment). A snapshot, not a delta: whatever the last one says is
    /// the room's truth, so a client that missed or reordered an earlier
    /// frame cannot keep a stale badge. The moderation endpoints return the
    /// same shape, which lets the actor apply its own request's verdict
    /// without waiting for the fan-out.
    Roster {
        roster: Vec<RosterEntry>,
    },
    /// A moderator removed this member. The socket closes after it.
    Removed {
        room_id: String,
    },
    /// The server-side deadline is close (sent once).
    ExpiryWarning {
        minutes_left: u64,
    },
    RoomEnded,
    Error {
        code: String,
        message: String,
    },
    Pong,
}
