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
/// it: the adapter that selects it (`openroom-http`) and every client that offers
/// it. Two copies of the string would be one rename away from a handshake that
/// fails with no compile error — which is the drift this crate exists to stop.
pub const SUBPROTOCOL: &str = "or.v1";

/// The credential, when it travels as a subprotocol name, is prefixed with
/// this. The prefix keeps the secret self-describing in a list of protocols
/// (`or.v1, or.auth.<token>`) and keeps a bare token from being mistaken for a
/// protocol name if we ever add another.
pub const TOKEN_PROTOCOL_PREFIX: &str = "or.auth.";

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
    /// The participant has raised their hand. Additive: a frame from a server
    /// that predates the field parses, and reads as hand down.
    #[serde(default)]
    pub hand_raised: bool,
    /// The participant's microphone is producing speech right now, as their
    /// own client last reported it (smoothed, rate-limited). Always false while
    /// `mic_muted`. Additive, same as `hand_raised`.
    #[serde(default)]
    pub speaking: bool,
}

/// One chat message as the room stores it: a server-assigned id, the author's
/// public id and display name, a server timestamp, and the body.
///
/// The author fields are written by the server from the seat that sent it, never
/// from the frame, so a client cannot post as someone else. `sent_at_ms` is
/// milliseconds since the Unix epoch, from the server clock.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ChatLine {
    pub msg_id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub sent_at_ms: u64,
    pub text: String,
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
    /// This participant raised or lowered their hand.
    SetHand {
        raised: bool,
    },
    /// This participant's speech activity changed. Sent only on a transition
    /// (the client applies hysteresis and rate-limits), so a room of quiet
    /// people is silent on the wire.
    Speaking {
        speaking: bool,
    },
    /// Post a chat message. The server trims, rejects empty, caps the length and
    /// rate-limits a burst; the author is the seat, not anything in this frame.
    ChatSend {
        text: String,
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
        /// "all" | "host_only" — who may screen-share here. Optional on
        /// the way in so a frame from a server that predates the field parses;
        /// a missing value reads as the product default, `all` (via
        /// `default_share_policy`, not `String::default()`).
        #[serde(default = "default_share_policy")]
        share_policy: String,
        /// The participant currently sharing their screen, if any. A
        /// client that joins mid-share needs it to build the Stage at once.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        presenter_id: Option<String>,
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
    /// A participant raised or lowered their hand.
    HandRaised {
        participant_id: String,
        raised: bool,
    },
    /// A participant's speech activity changed (the active-speaker signal).
    Speaking {
        participant_id: String,
        speaking: bool,
    },
    /// A chat message was posted to the room. Fanned out to everyone, including
    /// the author, so every window shows the server's own ordering and id.
    Chat {
        line: ChatLine,
    },
    /// The room's recent chat history, sent once to a participant right after
    /// `Joined`. Bounded by the room's ring buffer.
    ChatHistory {
        lines: Vec<ChatLine>,
    },
    /// The authoritative breakout snapshot, sent once right after `Joined`
    /// (the meeting tree this room belongs to, its phase and clocks, and the
    /// caller's own room) and again after every control-plane mutation. A
    /// client that was mid-handshake or reconnecting reads this instead of
    /// having to have caught a datagram.
    BreakoutSnapshot {
        snapshot: crate::breakout::BreakoutSnapshot,
    },
    /// An individual move directive. Only the target participant receives it,
    /// and it carries the short-lived transition token — the one breakout
    /// value that must never ride a room-wide channel.
    BreakoutMove {
        directive: crate::breakout::BreakoutMoveDirective,
    },
    /// The tree-wide breakout state, fanned out to every room in the tree on
    /// every mutation (phase, revision, clocks and the room list).
    BreakoutTree {
        tree: crate::breakout::BreakoutTreeState,
    },
    /// A host announcement, fanned out to every room in the tree. `seq` is
    /// monotonic per session so a client applies one delivery once.
    BreakoutAnnouncement {
        session_id: u32,
        seq: u32,
        sender_id: u64,
        text: String,
    },
    /// A breakout member asked the host for help. Delivered only to the host,
    /// wherever in the tree the host is sitting.
    BreakoutHelp {
        session_id: u32,
        room_index: u8,
        requester_id: u64,
        requester_name: String,
    },
    /// Host or co-host locked/unlocked the room.
    RoomLocked {
        locked: bool,
    },
    /// The active screen presenter changed: `Some(id)` when someone
    /// started, `None` when the share ended (the presenter stopped, left or was
    /// removed). Every client re-evaluates its Stage and its screen-track
    /// subscription on this single event. A room that ends sends `RoomEnded`
    /// instead, not this.
    PresenterChanged {
        #[serde(default)]
        presenter_id: Option<String>,
    },
    /// The room's screen-share policy changed: "all" | "host_only".
    SharePolicyChanged {
        policy: String,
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

/// The product default for `Joined::share_policy` when the field is absent (a
/// frame from a server that predates screen share). `String::default()` would
/// be the empty string, which is not a policy; the default is the one the
/// creation path uses.
fn default_share_policy() -> String {
    "all".to_string()
}
