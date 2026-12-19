//! Breakout rooms: the binary wire format on `or-rel` and the REST bodies.
//!
//! The opcode range `0x50`-`0x5F` is reserved for breakout rooms (Turn 5).
//! Five messages claim it, all on [`DataChannelKind::Reliable`] only: a
//! breakout notice that arrived out of order or not at all would put two
//! peers in different rooms while the UI says otherwise, so the channel is
//! part of the contract and a frame on any other kind is refused.
//!
//! | opcode | message | direction |
//! |---|---|---|
//! | `0x50` | [`BreakoutStateNotice`] | server → whole meeting tree |
//! | `0x51` | [`BreakoutAnnouncement`] | host (server-stamped) → whole tree |
//! | `0x52` | [`BreakoutHelpRequest`] | member (server-stamped) → host |
//! | `0x53` | [`BreakoutMoveNotice`] | server → one target peer |
//! | `0x54` | [`BreakoutTimeExtended`] | server → whole tree |
//!
//! Layouts are little-endian after the two header bytes. Every variable-length
//! field carries a `u16` byte length, is validated as UTF-8, and is refused if
//! it holds a control character or exceeds its cap: a title is one line, an
//! announcement is one paragraph, and neither is a place to smuggle a terminal
//! escape or a newline into a log or a native label.
//!
//! The REST bodies in the second half of this module are the authoritative
//! control plane (ADR-0023 keeps the wire contract in one crate): a client
//! mid-DTLS-handshake or reconnecting after a network drop reads the whole
//! breakout state and its own transition grant from HTTP, so it can never miss
//! a transition because a datagram did. The binary frames are the real-time
//! delivery path; both carry `(session_id, revision)` so a client that sees
//! the same transition twice (WS and `or-rel`) applies it once.

use serde::{Deserialize, Serialize};

use crate::datachannel::{DataChannelKind, PROTOCOL_VERSION};

// -- bounds (shared client and server) ---------------------------------------

/// The fewest breakout rooms a session may open. One room is not a breakout;
/// it is a second meeting with extra steps.
pub const MIN_BREAKOUT_ROOMS: u8 = 2;
/// The most breakout rooms a session may open. The meeting-tree cap is what
/// bounds seats; this bounds the tree's width, and ten rooms of a 50-seat
/// meeting is already thinner than any real workshop.
pub const MAX_BREAKOUT_ROOMS: u8 = 10;
/// The shortest breakout duration. Ten seconds exists so an automated test can
/// drive a real open → close without waiting minutes; the UI defaults to
/// minutes and never offers this.
pub const MIN_BREAKOUT_DURATION_SECS: u32 = 10;
/// The longest breakout duration: the same 30-hour ceiling the parent meeting
/// has. A child is additionally clamped to the parent's remaining time, so
/// this constant alone never lets a breakout outlive its meeting.
pub const MAX_BREAKOUT_DURATION_SECS: u32 = 108_000;
/// The longest close countdown. Two minutes is the outer bound; the product
/// default is 30 seconds.
pub const MAX_CLOSE_COUNTDOWN_SECS: u16 = 120;
/// The most bytes a breakout room title may occupy (UTF-8).
pub const MAX_ROOM_TITLE_BYTES: usize = 64;
/// The most bytes a host announcement may occupy (UTF-8).
pub const MAX_ANNOUNCEMENT_BYTES: usize = 300;
/// How long one breakout room must wait between help requests. The cooldown is
/// per room, not per person: a room that has already asked is not helped any
/// sooner by a second voice.
pub const HELP_REQUEST_COOLDOWN_MS: u64 = 30_000;
/// How long a transition token stays redeemable.
pub const TRANSITION_TOKEN_TTL_SECS: u64 = 30;
/// The upper bound on the anti-herd jitter a client waits before joining its
/// target room. Bounded so a transition feels instant; jittered so fifty peers
/// do not hit the SFU in one millisecond.
pub const MAX_ANTI_HERD_JITTER_MS: u64 = 300;

// -- opcodes -----------------------------------------------------------------

/// [`BreakoutStateNotice`]: the session's phase, revision, clocks and the
/// per-room summary. Broadcast to every room in the tree on every mutation.
pub const OP_BREAKOUT_STATE_NOTICE: u8 = 0x50;
/// [`BreakoutAnnouncement`]: a host message fanned out to the whole tree.
pub const OP_BREAKOUT_ANNOUNCEMENT: u8 = 0x51;
/// [`BreakoutHelpRequest`]: a member asking the host for help. Delivered to
/// the host wherever in the tree the host sits.
pub const OP_BREAKOUT_HELP_REQUEST: u8 = 0x52;
/// [`BreakoutMoveNotice`]: tells one target peer that its room changed.
pub const OP_BREAKOUT_MOVE_NOTICE: u8 = 0x53;
/// [`BreakoutTimeExtended`]: the session's close time moved later.
pub const OP_BREAKOUT_TIME_EXTENDED: u8 = 0x54;

// -- enums -------------------------------------------------------------------

/// Where a breakout session is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BreakoutPhase {
    /// No session is running. Never broadcast as a notice; a client learns it
    /// from the authoritative snapshot instead.
    Inactive = 0,
    /// Rooms are open and the clocks run to `closes_at`.
    Open = 1,
    /// The close countdown is running; the hard close follows it.
    Closing = 2,
}

impl BreakoutPhase {
    pub fn to_u8(self) -> u8 {
        self as u8
    }

    /// Strict: an unknown byte is `None`, never a clamp to the nearest phase.
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Inactive),
            1 => Some(Self::Open),
            2 => Some(Self::Closing),
            _ => None,
        }
    }

    /// The wire/REST label ("inactive" | "open" | "closing").
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inactive => "inactive",
            Self::Open => "open",
            Self::Closing => "closing",
        }
    }
}

/// How participants are placed when a session opens.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum AssignmentMode {
    /// The server balances the non-host participants round-robin.
    #[default]
    Auto,
    /// The host names every assignment; unassigned members stay in Main.
    Manual,
    /// Rooms open empty and members place themselves.
    SelfSelect,
}

impl AssignmentMode {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Auto => 1,
            Self::Manual => 2,
            Self::SelfSelect => 3,
        }
    }

    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Auto),
            2 => Some(Self::Manual),
            3 => Some(Self::SelfSelect),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
            Self::SelfSelect => "self_select",
        }
    }

    /// Whether members may move themselves while the session is open.
    pub fn allows_self_select(self) -> bool {
        matches!(self, Self::SelfSelect)
    }
}

/// Why a peer was told to move. The reason is UI copy and an audit fact; the
/// move itself is the same transition whichever value it carries.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum MoveReason {
    /// The session opened and this participant was assigned.
    Assigned = 1,
    /// The host moved this participant live.
    HostMoved = 2,
    /// The participant chose a room itself.
    SelfSelected = 3,
    /// The close countdown reached zero.
    SessionClosing = 4,
    /// The participant asked to return to Main.
    ReturnedToMain = 5,
    /// The host hopped into a room to visit it.
    HostHop = 6,
}

impl MoveReason {
    pub fn to_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Assigned),
            2 => Some(Self::HostMoved),
            3 => Some(Self::SelfSelected),
            4 => Some(Self::SessionClosing),
            5 => Some(Self::ReturnedToMain),
            6 => Some(Self::HostHop),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Assigned => "assigned",
            Self::HostMoved => "host_moved",
            Self::SelfSelected => "self_selected",
            Self::SessionClosing => "session_closing",
            Self::ReturnedToMain => "returned_to_main",
            Self::HostHop => "host_hop",
        }
    }
}

// -- decoded messages --------------------------------------------------------

/// One breakout room's compact summary in a state notice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomSummary {
    pub index: u8,
    pub member_count: u8,
    pub title: String,
}

/// A decoded `or-rel` breakout payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BreakoutMsg {
    /// [`OP_BREAKOUT_STATE_NOTICE`].
    StateNotice {
        session_id: u32,
        revision: u64,
        phase: BreakoutPhase,
        allow_self_select: bool,
        remaining_secs: u32,
        countdown_secs: u16,
        rooms: Vec<RoomSummary>,
    },
    /// [`OP_BREAKOUT_ANNOUNCEMENT`]. `sender_id` is stamped by the server; a
    /// client that sends this opcode is spoofing the relay and is refused.
    Announcement {
        session_id: u32,
        seq: u32,
        sender_id: u64,
        text: String,
    },
    /// [`OP_BREAKOUT_HELP_REQUEST`]. `requester_id` is stamped by the server.
    HelpRequest {
        session_id: u32,
        room_index: u8,
        requester_id: u64,
        requester_name: String,
    },
    /// [`OP_BREAKOUT_MOVE_NOTICE`]. Carries no token: the credential travels
    /// on the authenticated control plane, never on a room-wide channel.
    MoveNotice {
        session_id: u32,
        revision: u64,
        target_room_index: u8,
        reason: MoveReason,
    },
    /// [`OP_BREAKOUT_TIME_EXTENDED`].
    TimeExtended {
        session_id: u32,
        revision: u64,
        added_secs: u32,
        new_remaining_secs: u32,
    },
}

/// Why a breakout payload was refused. Variants are ordered as [`decode`]
/// checks them, so the variant says how far validation got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreakoutDecodeError {
    /// Fewer than the two header bytes (version, opcode).
    TooShort,
    /// Byte 0 is not [`PROTOCOL_VERSION`].
    BadVersion,
    /// Byte 1 names no breakout opcode.
    UnknownOpcode(u8),
    /// A breakout verb arrived on a channel that is not
    /// [`DataChannelKind::Reliable`].
    WrongChannel,
    /// The payload is not exactly the length its layout implies (shorter, or
    /// trailing bytes, which are never silently ignored).
    BadLength { expected: usize },
    /// A phase byte names no [`BreakoutPhase`].
    BadPhase(u8),
    /// A reason byte names no [`MoveReason`].
    BadMoveReason(u8),
    /// A room index outside `0..=MAX_BREAKOUT_ROOMS` (or `1..=` where 0 is not
    /// meaningful).
    BadRoomIndex(u8),
    /// A room count outside `MIN_BREAKOUT_ROOMS..=MAX_BREAKOUT_ROOMS`.
    BadRoomCount(u8),
    /// A length-prefixed field is not valid UTF-8.
    BadUtf8,
    /// A text field is empty where it must not be, too long, or holds a
    /// control character.
    BadText,
}

impl std::fmt::Display for BreakoutDecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooShort => f.write_str("payload shorter than the two-byte header"),
            Self::BadVersion => f.write_str("unknown breakout payload version"),
            Self::UnknownOpcode(op) => write!(f, "unknown breakout opcode 0x{op:02x}"),
            Self::WrongChannel => f.write_str("breakout messages ride or-rel only"),
            Self::BadLength { expected } => {
                write!(f, "breakout payload is not exactly {expected} bytes")
            }
            Self::BadPhase(p) => write!(f, "invalid breakout phase {p}"),
            Self::BadMoveReason(r) => write!(f, "invalid breakout move reason {r}"),
            Self::BadRoomIndex(i) => write!(f, "invalid breakout room index {i}"),
            Self::BadRoomCount(n) => write!(f, "invalid breakout room count {n}"),
            Self::BadUtf8 => f.write_str("breakout text field is not UTF-8"),
            Self::BadText => {
                f.write_str("breakout text is empty, too long or holds a control character")
            }
        }
    }
}

impl std::error::Error for BreakoutDecodeError {}

// -- text helpers ------------------------------------------------------------

/// Whether `text` is acceptable as a one-line breakout label: non-empty, at
/// most `max` bytes, and free of control characters.
pub fn is_valid_text(text: &str, max: usize) -> bool {
    !text.is_empty() && text.len() <= max && !text.chars().any(char::is_control)
}

/// The same rule as [`is_valid_text`], but allowing an empty title (the server
/// fills a default before it ever reaches the wire).
pub fn is_valid_optional_text(text: &str, max: usize) -> bool {
    text.len() <= max && !text.chars().any(char::is_control)
}

fn push_text(out: &mut Vec<u8>, text: &str) {
    let len = u16::try_from(text.len()).expect("breakout text is capped far below u16::MAX");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(text.as_bytes());
}

fn read_text(
    payload: &[u8],
    at: &mut usize,
    max: usize,
    allow_empty: bool,
) -> Result<String, BreakoutDecodeError> {
    let len_at = *at;
    let len = read_u16(payload, at)?;
    let len = usize::from(len);
    let end = len_at + 2 + len;
    if end > payload.len() {
        return Err(BreakoutDecodeError::BadLength {
            expected: end.max(2),
        });
    }
    let text =
        std::str::from_utf8(&payload[len_at + 2..end]).map_err(|_| BreakoutDecodeError::BadUtf8)?;
    if len > max || (!allow_empty && text.is_empty()) || text.chars().any(char::is_control) {
        return Err(BreakoutDecodeError::BadText);
    }
    *at = end;
    Ok(text.to_string())
}

fn read_u8(payload: &[u8], at: &mut usize) -> Result<u8, BreakoutDecodeError> {
    let value = *payload
        .get(*at)
        .ok_or(BreakoutDecodeError::BadLength { expected: *at + 1 })?;
    *at += 1;
    Ok(value)
}

fn read_u16(payload: &[u8], at: &mut usize) -> Result<u16, BreakoutDecodeError> {
    let bytes = payload
        .get(*at..*at + 2)
        .ok_or(BreakoutDecodeError::BadLength { expected: *at + 2 })?;
    *at += 2;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(payload: &[u8], at: &mut usize) -> Result<u32, BreakoutDecodeError> {
    let bytes = payload
        .get(*at..*at + 4)
        .ok_or(BreakoutDecodeError::BadLength { expected: *at + 4 })?;
    *at += 4;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_u64(payload: &[u8], at: &mut usize) -> Result<u64, BreakoutDecodeError> {
    let bytes = payload
        .get(*at..*at + 8)
        .ok_or(BreakoutDecodeError::BadLength { expected: *at + 8 })?;
    *at += 8;
    Ok(u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

// -- decode ------------------------------------------------------------------

/// Validate, then decode, one breakout payload that arrived on `channel`.
///
/// The checks, in order: two header bytes; version; a known opcode; the
/// `or-rel` channel; the exact layout length; then every field (enums, room
/// indexes, UTF-8, text caps, control characters). No input panics.
pub fn decode(
    channel: DataChannelKind,
    payload: &[u8],
) -> Result<BreakoutMsg, BreakoutDecodeError> {
    if payload.len() < 2 {
        return Err(BreakoutDecodeError::TooShort);
    }
    if payload[0] != PROTOCOL_VERSION {
        return Err(BreakoutDecodeError::BadVersion);
    }
    let opcode = payload[1];
    if !(OP_BREAKOUT_STATE_NOTICE..=OP_BREAKOUT_TIME_EXTENDED).contains(&opcode) {
        return Err(BreakoutDecodeError::UnknownOpcode(opcode));
    }
    if channel != DataChannelKind::Reliable {
        return Err(BreakoutDecodeError::WrongChannel);
    }
    let mut at = 2usize;
    let msg = match opcode {
        OP_BREAKOUT_STATE_NOTICE => {
            let session_id = read_u32(payload, &mut at)?;
            let revision = read_u64(payload, &mut at)?;
            let phase = read_u8(payload, &mut at)?;
            let phase =
                BreakoutPhase::from_u8(phase).ok_or(BreakoutDecodeError::BadPhase(phase))?;
            let flags = read_u8(payload, &mut at)?;
            let remaining_secs = read_u32(payload, &mut at)?;
            let countdown_secs = read_u16(payload, &mut at)?;
            let room_count = read_u8(payload, &mut at)?;
            if !(MIN_BREAKOUT_ROOMS..=MAX_BREAKOUT_ROOMS).contains(&room_count) {
                return Err(BreakoutDecodeError::BadRoomCount(room_count));
            }
            if remaining_secs > MAX_BREAKOUT_DURATION_SECS {
                return Err(BreakoutDecodeError::BadLength {
                    expected: payload.len(),
                });
            }
            if countdown_secs > MAX_CLOSE_COUNTDOWN_SECS {
                return Err(BreakoutDecodeError::BadLength {
                    expected: payload.len(),
                });
            }
            let mut rooms = Vec::with_capacity(usize::from(room_count));
            for expected_index in 1..=room_count {
                let index = read_u8(payload, &mut at)?;
                if index != expected_index {
                    return Err(BreakoutDecodeError::BadRoomIndex(index));
                }
                let member_count = read_u8(payload, &mut at)?;
                let title = read_text(payload, &mut at, MAX_ROOM_TITLE_BYTES, true)?;
                rooms.push(RoomSummary {
                    index,
                    member_count,
                    title,
                });
            }
            if at != payload.len() {
                return Err(BreakoutDecodeError::BadLength { expected: at });
            }
            BreakoutMsg::StateNotice {
                session_id,
                revision,
                phase,
                allow_self_select: flags & 1 != 0,
                remaining_secs,
                countdown_secs,
                rooms,
            }
        }
        OP_BREAKOUT_ANNOUNCEMENT => {
            let session_id = read_u32(payload, &mut at)?;
            let seq = read_u32(payload, &mut at)?;
            let sender_id = read_u64(payload, &mut at)?;
            let text = read_text(payload, &mut at, MAX_ANNOUNCEMENT_BYTES, false)?;
            if at != payload.len() {
                return Err(BreakoutDecodeError::BadLength { expected: at });
            }
            BreakoutMsg::Announcement {
                session_id,
                seq,
                sender_id,
                text,
            }
        }
        OP_BREAKOUT_HELP_REQUEST => {
            let session_id = read_u32(payload, &mut at)?;
            let room_index = read_u8(payload, &mut at)?;
            if !(1..=MAX_BREAKOUT_ROOMS).contains(&room_index) {
                return Err(BreakoutDecodeError::BadRoomIndex(room_index));
            }
            let requester_id = read_u64(payload, &mut at)?;
            let requester_name = read_text(payload, &mut at, MAX_ROOM_TITLE_BYTES, false)?;
            if at != payload.len() {
                return Err(BreakoutDecodeError::BadLength { expected: at });
            }
            BreakoutMsg::HelpRequest {
                session_id,
                room_index,
                requester_id,
                requester_name,
            }
        }
        OP_BREAKOUT_MOVE_NOTICE => {
            let session_id = read_u32(payload, &mut at)?;
            let revision = read_u64(payload, &mut at)?;
            let target_room_index = read_u8(payload, &mut at)?;
            if target_room_index > MAX_BREAKOUT_ROOMS {
                return Err(BreakoutDecodeError::BadRoomIndex(target_room_index));
            }
            let reason = read_u8(payload, &mut at)?;
            let reason =
                MoveReason::from_u8(reason).ok_or(BreakoutDecodeError::BadMoveReason(reason))?;
            if at != payload.len() {
                return Err(BreakoutDecodeError::BadLength { expected: at });
            }
            BreakoutMsg::MoveNotice {
                session_id,
                revision,
                target_room_index,
                reason,
            }
        }
        OP_BREAKOUT_TIME_EXTENDED => {
            let session_id = read_u32(payload, &mut at)?;
            let revision = read_u64(payload, &mut at)?;
            let added_secs = read_u32(payload, &mut at)?;
            let new_remaining_secs = read_u32(payload, &mut at)?;
            if added_secs == 0
                || added_secs > MAX_BREAKOUT_DURATION_SECS
                || new_remaining_secs > MAX_BREAKOUT_DURATION_SECS
            {
                return Err(BreakoutDecodeError::BadLength {
                    expected: payload.len(),
                });
            }
            if at != payload.len() {
                return Err(BreakoutDecodeError::BadLength { expected: at });
            }
            BreakoutMsg::TimeExtended {
                session_id,
                revision,
                added_secs,
                new_remaining_secs,
            }
        }
        _ => unreachable!("the range check above admits only 0x50..=0x54"),
    };
    Ok(msg)
}

// -- encode ------------------------------------------------------------------

fn header(opcode: u8) -> Vec<u8> {
    vec![PROTOCOL_VERSION, opcode]
}

/// `0x50`: phase, revision, clocks and the per-room summary.
pub fn encode_state_notice(
    session_id: u32,
    revision: u64,
    phase: BreakoutPhase,
    allow_self_select: bool,
    remaining_secs: u32,
    countdown_secs: u16,
    rooms: &[RoomSummary],
) -> Vec<u8> {
    debug_assert!((MIN_BREAKOUT_ROOMS..=MAX_BREAKOUT_ROOMS).contains(&(rooms.len() as u8)));
    debug_assert!(rooms.len() <= usize::from(MAX_BREAKOUT_ROOMS));
    let mut out = header(OP_BREAKOUT_STATE_NOTICE);
    out.extend_from_slice(&session_id.to_le_bytes());
    out.extend_from_slice(&revision.to_le_bytes());
    out.push(phase.to_u8());
    out.push(u8::from(allow_self_select));
    out.extend_from_slice(&remaining_secs.to_le_bytes());
    out.extend_from_slice(&countdown_secs.to_le_bytes());
    out.push(rooms.len() as u8);
    for room in rooms {
        out.push(room.index);
        out.push(room.member_count);
        push_text(&mut out, &room.title);
    }
    out
}

/// `0x51`: a host announcement as the server stamps it.
pub fn encode_announcement(session_id: u32, seq: u32, sender_id: u64, text: &str) -> Vec<u8> {
    let mut out = header(OP_BREAKOUT_ANNOUNCEMENT);
    out.extend_from_slice(&session_id.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&sender_id.to_le_bytes());
    push_text(&mut out, text);
    out
}

/// `0x52`: a help request as the server stamps it.
pub fn encode_help_request(
    session_id: u32,
    room_index: u8,
    requester_id: u64,
    requester_name: &str,
) -> Vec<u8> {
    let mut out = header(OP_BREAKOUT_HELP_REQUEST);
    out.extend_from_slice(&session_id.to_le_bytes());
    out.push(room_index);
    out.extend_from_slice(&requester_id.to_le_bytes());
    push_text(&mut out, requester_name);
    out
}

/// `0x53`: a move notice. The transition token never rides this frame.
pub fn encode_move_notice(
    session_id: u32,
    revision: u64,
    target_room_index: u8,
    reason: MoveReason,
) -> Vec<u8> {
    let mut out = header(OP_BREAKOUT_MOVE_NOTICE);
    out.extend_from_slice(&session_id.to_le_bytes());
    out.extend_from_slice(&revision.to_le_bytes());
    out.push(target_room_index);
    out.push(reason.to_u8());
    out
}

/// `0x54`: the session's close time moved later.
pub fn encode_time_extended(
    session_id: u32,
    revision: u64,
    added_secs: u32,
    new_remaining_secs: u32,
) -> Vec<u8> {
    let mut out = header(OP_BREAKOUT_TIME_EXTENDED);
    out.extend_from_slice(&session_id.to_le_bytes());
    out.extend_from_slice(&revision.to_le_bytes());
    out.extend_from_slice(&added_secs.to_le_bytes());
    out.extend_from_slice(&new_remaining_secs.to_le_bytes());
    out
}

// -- REST bodies -------------------------------------------------------------

/// One participant's initial assignment when a session opens.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BreakoutAssignment {
    pub participant_id: String,
    pub room_index: u8,
}

/// `POST /api/rooms/{id}/breakout/open`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct BreakoutOpenRequest {
    pub room_count: u8,
    #[serde(default)]
    pub mode: AssignmentMode,
    pub duration_secs: u32,
    #[serde(default)]
    pub countdown_secs: u16,
    /// Optional per-room titles, in index order; a missing entry gets the
    /// server's default ("Room k"). At most one per room, each ≤ 64 bytes.
    #[serde(default)]
    pub titles: Vec<String>,
    /// Manual assignments. Ignored by `Auto` (the server balances) and by
    /// `SelfSelect` (rooms open empty).
    #[serde(default)]
    pub assignments: Vec<BreakoutAssignment>,
}

/// `POST /api/rooms/{id}/breakout/move`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BreakoutMoveRequest {
    pub participant_id: String,
    /// 0 = Main, 1..=10 = a breakout room.
    pub room_index: u8,
}

/// `POST /api/rooms/{id}/breakout/join` (self-select, return, host hop).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BreakoutJoinRequest {
    /// 0 = Main, 1..=10 = a breakout room.
    pub room_index: u8,
}

/// `POST /api/rooms/{id}/breakout/announce`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BreakoutAnnounceRequest {
    pub text: String,
}

/// `POST /api/rooms/{id}/breakout/extend`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BreakoutExtendRequest {
    pub added_secs: u32,
}

/// `POST /api/rooms/{id}/breakout/close`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BreakoutCloseRequest {
    #[serde(default)]
    pub countdown_secs: u16,
}

/// One room as the snapshot reports it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BreakoutRoomView {
    pub index: u8,
    pub title: String,
    pub room_id: String,
    pub member_count: u8,
    /// Participant ids and names, present only for the host (the Move control
    /// needs a target) and for a self-select viewer (the Join control needs to
    /// know who is where). Empty otherwise: a participant does not need the
    /// other rooms' rosters to sit in its own.
    #[serde(default)]
    pub members: Vec<BreakoutMemberView>,
}

/// One member inside a breakout room, as the snapshot lists them.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BreakoutMemberView {
    pub participant_id: String,
    pub name: String,
}

/// A short-lived credential to move one participant to one room.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TransitionGrant {
    pub session_id: u32,
    /// 0 = Main, 1..=10 = a breakout room.
    pub target_room_index: u8,
    pub target_room_id: String,
    pub transition_token: String,
    pub reason: MoveReason,
}

/// The caller's own position and, when it must move, its grant.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BreakoutYou {
    /// 0 = Main, 1..=10 = a breakout room.
    pub room_index: u8,
    pub room_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<TransitionGrant>,
}

/// One room's compact state in a tree-wide update: no member list, so it can
/// be fanned out to every room in the tree.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BreakoutRoomSummary {
    pub index: u8,
    pub title: String,
    pub room_id: String,
    pub member_count: u8,
}

/// The tree-wide breakout state. Delivered over WS to every room in the tree
/// on every mutation (and, as `0x50`, on `or-rel`), so a client clock and room
/// list update without a round-trip. The caller's own position still comes
/// from [`BreakoutSnapshot::you`] and [`BreakoutMoveDirective`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct BreakoutTreeState {
    pub active: bool,
    pub session_id: u32,
    pub revision: u64,
    /// "inactive" | "open" | "closing".
    pub phase: String,
    pub allow_self_select: bool,
    pub remaining_secs: u32,
    pub countdown_secs: u16,
    pub rooms: Vec<BreakoutRoomSummary>,
}

impl BreakoutTreeState {
    pub fn inactive() -> Self {
        Self {
            active: false,
            session_id: 0,
            revision: 0,
            phase: BreakoutPhase::Inactive.as_str().to_string(),
            allow_self_select: false,
            remaining_secs: 0,
            countdown_secs: 0,
            rooms: Vec::new(),
        }
    }
}

/// The authoritative breakout state a client renders.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct BreakoutSnapshot {
    pub active: bool,
    pub session_id: u32,
    pub revision: u64,
    /// "inactive" | "open" | "closing".
    pub phase: String,
    pub allow_self_select: bool,
    pub remaining_secs: u32,
    pub countdown_secs: u16,
    pub rooms: Vec<BreakoutRoomView>,
    pub is_host: bool,
    pub you: BreakoutYou,
}

impl BreakoutSnapshot {
    /// The empty snapshot a room with no session answers with.
    pub fn inactive(room_id: &str) -> Self {
        Self {
            active: false,
            session_id: 0,
            revision: 0,
            phase: BreakoutPhase::Inactive.as_str().to_string(),
            allow_self_select: false,
            remaining_secs: 0,
            countdown_secs: 0,
            rooms: Vec::new(),
            is_host: false,
            you: BreakoutYou {
                room_index: 0,
                room_id: room_id.to_string(),
                transition: None,
            },
        }
    }
}

/// `ServerMsg` payload for an individual move directive. The grant is the
/// credential; the WS is the only channel it rides.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BreakoutMoveDirective {
    pub session_id: u32,
    pub revision: u64,
    pub target_room_index: u8,
    pub target_room_id: String,
    pub transition_token: String,
    pub reason: MoveReason,
}

impl BreakoutMoveDirective {
    pub fn grant(&self) -> TransitionGrant {
        TransitionGrant {
            session_id: self.session_id,
            target_room_index: self.target_room_index,
            target_room_id: self.target_room_id.clone(),
            transition_token: self.transition_token.clone(),
            reason: self.reason,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rooms() -> Vec<RoomSummary> {
        vec![
            RoomSummary {
                index: 1,
                member_count: 7,
                title: "Nhóm 1".to_string(),
            },
            RoomSummary {
                index: 2,
                member_count: 0,
                title: String::new(),
            },
        ]
    }

    #[test]
    fn every_opcode_round_trips_on_the_reliable_channel() {
        let notice = encode_state_notice(9, 42, BreakoutPhase::Closing, true, 123, 30, &rooms());
        assert_eq!(
            decode(DataChannelKind::Reliable, &notice),
            Ok(BreakoutMsg::StateNotice {
                session_id: 9,
                revision: 42,
                phase: BreakoutPhase::Closing,
                allow_self_select: true,
                remaining_secs: 123,
                countdown_secs: 30,
                rooms: rooms(),
            })
        );

        let announcement = encode_announcement(9, 3, 0x0102_0304_0506_0708, "check-in");
        assert_eq!(
            decode(DataChannelKind::Reliable, &announcement),
            Ok(BreakoutMsg::Announcement {
                session_id: 9,
                seq: 3,
                sender_id: 0x0102_0304_0506_0708,
                text: "check-in".to_string(),
            })
        );

        let help = encode_help_request(9, 2, 77, "An");
        assert_eq!(
            decode(DataChannelKind::Reliable, &help),
            Ok(BreakoutMsg::HelpRequest {
                session_id: 9,
                room_index: 2,
                requester_id: 77,
                requester_name: "An".to_string(),
            })
        );

        let mv = encode_move_notice(9, 43, 0, MoveReason::SessionClosing);
        assert_eq!(
            decode(DataChannelKind::Reliable, &mv),
            Ok(BreakoutMsg::MoveNotice {
                session_id: 9,
                revision: 43,
                target_room_index: 0,
                reason: MoveReason::SessionClosing,
            })
        );

        let ext = encode_time_extended(9, 44, 300, 900);
        assert_eq!(
            decode(DataChannelKind::Reliable, &ext),
            Ok(BreakoutMsg::TimeExtended {
                session_id: 9,
                revision: 44,
                added_secs: 300,
                new_remaining_secs: 900,
            })
        );
    }

    #[test]
    fn layouts_are_little_endian_at_pinned_offsets() {
        let notice = encode_state_notice(
            0x0102_0304,
            0x0506_0708_090a_0b0c,
            BreakoutPhase::Open,
            false,
            60,
            5,
            &rooms(),
        );
        assert_eq!(notice[0], PROTOCOL_VERSION);
        assert_eq!(notice[1], OP_BREAKOUT_STATE_NOTICE);
        assert_eq!(&notice[2..6], &0x0102_0304u32.to_le_bytes());
        assert_eq!(&notice[6..14], &0x0506_0708_090a_0b0cu64.to_le_bytes());
        assert_eq!(notice[14], 1);
        assert_eq!(notice[15], 0);
        assert_eq!(&notice[16..20], &60u32.to_le_bytes());
        assert_eq!(&notice[20..22], &5u16.to_le_bytes());
        assert_eq!(notice[22], 2);
        // First room: index, count, u16 title length, then UTF-8 bytes.
        assert_eq!(notice[23], 1);
        assert_eq!(notice[24], 7);
        let title_len = usize::from(u16::from_le_bytes([notice[25], notice[26]]));
        assert_eq!(title_len, "Nhóm 1".len());

        let mv = encode_move_notice(1, 2, 3, MoveReason::HostHop);
        assert_eq!(mv.len(), 16);
        assert_eq!(mv[14], 3);
        assert_eq!(mv[15], MoveReason::HostHop.to_u8());
    }

    #[test]
    fn a_payload_on_any_other_channel_is_refused() {
        let notice = encode_state_notice(1, 1, BreakoutPhase::Open, false, 60, 5, &rooms());
        for kind in [DataChannelKind::Realtime, DataChannelKind::Files] {
            assert_eq!(
                decode(kind, &notice),
                Err(BreakoutDecodeError::WrongChannel)
            );
        }
    }

    #[test]
    fn short_versionless_and_unknown_payloads_are_refused() {
        assert_eq!(
            decode(DataChannelKind::Reliable, &[]),
            Err(BreakoutDecodeError::TooShort)
        );
        assert_eq!(
            decode(DataChannelKind::Reliable, &[PROTOCOL_VERSION]),
            Err(BreakoutDecodeError::TooShort)
        );
        assert_eq!(
            decode(DataChannelKind::Reliable, &[2, OP_BREAKOUT_STATE_NOTICE]),
            Err(BreakoutDecodeError::BadVersion)
        );
        assert_eq!(
            decode(DataChannelKind::Reliable, &[PROTOCOL_VERSION, 0x5f]),
            Err(BreakoutDecodeError::UnknownOpcode(0x5f))
        );
        assert_eq!(
            decode(DataChannelKind::Reliable, &[PROTOCOL_VERSION, 0x40]),
            Err(BreakoutDecodeError::UnknownOpcode(0x40))
        );
    }

    #[test]
    fn malformed_room_counts_and_indexes_are_refused() {
        let mut notice = encode_state_notice(1, 1, BreakoutPhase::Open, false, 60, 5, &rooms());
        notice[22] = 0;
        assert_eq!(
            decode(DataChannelKind::Reliable, &notice),
            Err(BreakoutDecodeError::BadRoomCount(0))
        );
        let mut notice = encode_state_notice(1, 1, BreakoutPhase::Open, false, 60, 5, &rooms());
        notice[22] = 11;
        assert_eq!(
            decode(DataChannelKind::Reliable, &notice),
            Err(BreakoutDecodeError::BadRoomCount(11))
        );
        let mut notice = encode_state_notice(1, 1, BreakoutPhase::Open, false, 60, 5, &rooms());
        notice[23] = 2; // first summary claims index 2
        assert_eq!(
            decode(DataChannelKind::Reliable, &notice),
            Err(BreakoutDecodeError::BadRoomIndex(2))
        );
        let mut mv = encode_move_notice(1, 1, 0, MoveReason::Assigned);
        mv[14] = 11;
        assert_eq!(
            decode(DataChannelKind::Reliable, &mv),
            Err(BreakoutDecodeError::BadRoomIndex(11))
        );
        let mut help = encode_help_request(1, 1, 2, "A");
        help[6] = 0;
        assert_eq!(
            decode(DataChannelKind::Reliable, &help),
            Err(BreakoutDecodeError::BadRoomIndex(0))
        );
    }

    #[test]
    fn invalid_enums_are_refused_never_clamped() {
        let mut notice = encode_state_notice(1, 1, BreakoutPhase::Open, false, 60, 5, &rooms());
        notice[14] = 3;
        assert_eq!(
            decode(DataChannelKind::Reliable, &notice),
            Err(BreakoutDecodeError::BadPhase(3))
        );
        let mut mv = encode_move_notice(1, 1, 1, MoveReason::Assigned);
        mv[15] = 7;
        assert_eq!(
            decode(DataChannelKind::Reliable, &mv),
            Err(BreakoutDecodeError::BadMoveReason(7))
        );
        assert_eq!(BreakoutPhase::from_u8(0), Some(BreakoutPhase::Inactive));
        assert_eq!(BreakoutPhase::from_u8(9), None);
        assert_eq!(AssignmentMode::from_u8(0), None);
        assert_eq!(AssignmentMode::from_u8(3), Some(AssignmentMode::SelfSelect));
        assert_eq!(MoveReason::from_u8(6), Some(MoveReason::HostHop));
        assert_eq!(MoveReason::from_u8(0), None);
    }

    #[test]
    fn oversized_empty_and_control_text_is_refused() {
        let long = "x".repeat(MAX_ANNOUNCEMENT_BYTES + 1);
        let payload = encode_announcement(1, 1, 1, &long);
        assert_eq!(
            decode(DataChannelKind::Reliable, &payload),
            Err(BreakoutDecodeError::BadText)
        );
        let payload = encode_announcement(1, 1, 1, "");
        assert_eq!(
            decode(DataChannelKind::Reliable, &payload),
            Err(BreakoutDecodeError::BadText)
        );
        let payload = encode_announcement(1, 1, 1, "line\nbreak");
        assert_eq!(
            decode(DataChannelKind::Reliable, &payload),
            Err(BreakoutDecodeError::BadText)
        );
        let payload = encode_help_request(1, 1, 1, "esc\u{1b}[31m");
        assert_eq!(
            decode(DataChannelKind::Reliable, &payload),
            Err(BreakoutDecodeError::BadText)
        );
        assert!(is_valid_text("ok", MAX_ROOM_TITLE_BYTES));
        assert!(!is_valid_text("", MAX_ROOM_TITLE_BYTES));
        assert!(!is_valid_text("a\nb", MAX_ROOM_TITLE_BYTES));
        assert!(is_valid_optional_text("", MAX_ROOM_TITLE_BYTES));
    }

    #[test]
    fn invalid_utf8_and_truncation_are_refused() {
        let mut payload = encode_announcement(1, 1, 1, "ok");
        let last = payload.len() - 1;
        payload[last] = 0xff;
        assert_eq!(
            decode(DataChannelKind::Reliable, &payload),
            Err(BreakoutDecodeError::BadUtf8)
        );
        let mut payload = encode_announcement(1, 1, 1, "hello");
        payload.truncate(payload.len() - 2);
        assert!(matches!(
            decode(DataChannelKind::Reliable, &payload),
            Err(BreakoutDecodeError::BadLength { .. })
        ));
        let mut payload = encode_announcement(1, 1, 1, "hello");
        payload.push(0);
        assert!(matches!(
            decode(DataChannelKind::Reliable, &payload),
            Err(BreakoutDecodeError::BadLength { .. })
        ));
    }

    #[test]
    fn adversarial_bytes_never_panic() {
        // Deterministic pseudo-random payloads with breakout opcodes: every
        // outcome is Err or a valid message, never a panic.
        let mut state = 0x1234_5678_9abc_def0u64;
        for _ in 0..2_000 {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let len = (state % 96) as usize;
            let mut payload = vec![PROTOCOL_VERSION, OP_BREAKOUT_STATE_NOTICE];
            for _ in 0..len {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                payload.push((state >> 33) as u8);
            }
            let _ = decode(DataChannelKind::Reliable, &payload);
        }
    }

    #[test]
    fn the_rest_bodies_serialize_with_the_documented_field_names() {
        let open = BreakoutOpenRequest {
            room_count: 2,
            mode: AssignmentMode::SelfSelect,
            duration_secs: 900,
            countdown_secs: 30,
            titles: vec!["A".into(), "B".into()],
            assignments: vec![BreakoutAssignment {
                participant_id: "p1".into(),
                room_index: 1,
            }],
        };
        let json = serde_json::to_value(&open).unwrap();
        assert_eq!(json["mode"], "self_select");
        assert_eq!(json["room_count"], 2);
        assert_eq!(json["assignments"][0]["room_index"], 1);
        // A body from before `titles`/`assignments` existed still parses.
        let old: BreakoutOpenRequest = serde_json::from_str(
            r#"{"room_count":3,"mode":"auto","duration_secs":600,"countdown_secs":15}"#,
        )
        .unwrap();
        assert!(old.titles.is_empty());
        assert!(old.assignments.is_empty());

        let snapshot = BreakoutSnapshot::inactive("main");
        let json = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(json["active"], false);
        assert_eq!(json["phase"], "inactive");
        assert_eq!(json["you"]["room_index"], 0);
        assert!(json["you"].get("transition").is_none());
    }
}
