//! The meeting socket: presence, roster and control events.
//!
//! JSON over the WebSocket, deliberately small. The enum grows when a phase
//! needs a new event, and it grows *additively*: older clients ignore fields
//! they do not know, and an event they do not know is a decode error the
//! adapter reports rather than a silent no-op.

use serde::{Deserialize, Serialize};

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
    /// A participant's role changed (host transfer, co-host appointment).
    RoleChanged {
        participant_id: String,
        /// "host" | "cohost" | "guest"
        role: String,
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
