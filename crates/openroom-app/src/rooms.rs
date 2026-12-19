//! The room manager: rooms as live state, every action entitlement- or
//! role-checked.
//!
//! Rules enforced here (never in the adapters):
//! * creating a room consumes one of the creator's `max_live_rooms_per_user`;
//! * joining consumes a seat of the creator's `max_room_participants` — the
//!   room's effective capacity is fixed at creation, and no plan a joiner holds
//!   can raise it;
//! * a room passcode, when set, is verified with argon2 before admission;
//! * the creator's plan fixes the meeting deadline at creation, and
//!   [`RoomService::tick`] is the server-side clock that warns once and then
//!   ends the room when the deadline passes;
//! * moderation (lock, mute, remove, host transfer, co-host) is answered by the
//!   domain's permission matrix, not by whoever calls the adapter;
//! * membership changes and room state are mirrored to a [`RoomStore`], so a
//!   restart resumes the same deadlines instead of resetting them.
//!
//! # Identity
//!
//! A participant is two values (see [`openroom_domain::participant`]): a public id
//! and a secret token. The server mints both. The room stores the id and the
//! *digest* of the token, so the store is not a credential store — there is
//! nothing in it worth stealing, and a restart restores the members, their
//! roles and the tombstones without ever holding a token.
//!
//! Joining is therefore two steps: [`RoomService::issue`] validates the door
//! (passcode, tombstone, lock, room state) and mints a credential; the socket
//! connects with it and [`RoomService::attach`] seats the holder. Between the
//! two the credential sits in a short-lived ticket in memory — the response
//! that returns it to the client has no other place to be remembered, because
//! the token is not recoverable from its digest.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use openroom_domain::entitle::Limits;
use openroom_domain::participant::{ParticipantId, ParticipantToken, TokenHash};
use openroom_domain::room::{
    ChatLine, EndReason, HostSeat, MediaState, MuteMode, PasscodeVerified, Removal, Role, Room,
    RoomError, RoomId, RoomSnapshot, RoomState, SharePolicy,
};
use openroom_domain::user::{DisplayName, PasswordHash, UserId};
use serde::{Deserialize, Serialize};

use crate::crypto;

#[derive(Debug, PartialEq, Eq)]
pub enum RoomServiceError {
    Domain(RoomError),
    NoSuchRoom,
    /// The creator's plan caps their live rooms.
    RoomLimit {
        cap: u32,
    },
    /// Somebody is already sitting in a room with this ID. The host chooses
    /// the ID (ADR-0019), so a collision is a fact about two people, not a
    /// server bug — and the room already there is never replaced by the new one.
    RoomIdInUse,
    PasscodeRequired,
    /// The credential is neither seated nor holding a join ticket: the client
    /// should join again (a fresh process has no ticket for it).
    UnknownCredential,
    /// The deployment's live-room ceiling is reached. Distinct from
    /// `RoomLimit` (one creator's quota) so the refusal can say which one it
    /// is: "this server is at capacity" is not "you have too many meetings".
    ServerAtCapacity {
        max: u32,
    },
    /// A breakout-room action was refused by the meeting-tree rules.
    Breakout(openroom_domain::breakout::BreakoutError),
    /// A breakout child room may only be entered through a valid transition
    /// grant; a direct join (or an expired/reused token) is refused.
    BreakoutEntryRequired,
    /// The meeting tree (Main + active breakouts) is full: no new unique
    /// participant may enter until someone leaves. Transfers of seated
    /// participants never take this path.
    TreeFull {
        cap: u32,
    },
    Store(String),
}

impl std::fmt::Display for RoomServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Domain(e) => write!(f, "{e}"),
            Self::NoSuchRoom => f.write_str("no such room"),
            Self::RoomLimit { cap } => write!(f, "room limit reached ({cap} live rooms)"),
            Self::RoomIdInUse => f.write_str("that room ID is already in use"),
            Self::PasscodeRequired => f.write_str("this room needs a passcode"),
            Self::UnknownCredential => f.write_str("unknown participant credential"),
            Self::ServerAtCapacity { max } => {
                write!(f, "server at capacity ({max} live rooms); try again later")
            }
            Self::Breakout(e) => write!(f, "{e}"),
            Self::BreakoutEntryRequired => f.write_str(
                "a breakout room can only be entered through a transition from the meeting",
            ),
            Self::TreeFull { cap } => write!(f, "room is full (cap {cap})"),
            Self::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RoomServiceError {}

impl From<RoomError> for RoomServiceError {
    fn from(e: RoomError) -> Self {
        Self::Domain(e)
    }
}

impl From<openroom_domain::breakout::BreakoutError> for RoomServiceError {
    fn from(e: openroom_domain::breakout::BreakoutError) -> Self {
        Self::Breakout(e)
    }
}

/// What happened, for the caller's event fan-out. Participants are named by
/// their public id — the value the roster and the events carry, and the one a
/// client may act on. No event ever carries a credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoomEvent {
    Created {
        room_id: String,
    },
    Joined {
        room_id: String,
        participant: ParticipantId,
    },
    Left {
        room_id: String,
        participant: ParticipantId,
        room_empty: bool,
        /// Whether the leaver held the Stage. Read under the same lock as the
        /// leave, so the fan-out cannot race a concurrent start that moved the
        /// slot between a caller's own read and the mutation.
        was_presenter: bool,
    },
    Ended {
        room_id: String,
        reason: EndReason,
    },
    /// The deadline is close. Emitted once per room, by the ticker.
    ExpiryWarning {
        room_id: String,
        seconds_left: u64,
    },
    MediaState {
        room_id: String,
        participant: ParticipantId,
    },
    Locked {
        room_id: String,
        locked: bool,
    },
    Muted {
        room_id: String,
        participant: ParticipantId,
    },
    /// The host released a mute (ADR-0018): the participant's mic flag stays
    /// down and they unmute themselves. The host flag — the rule that forced the
    /// mic down — is what lifted.
    Released {
        room_id: String,
        participant: ParticipantId,
    },
    Removed {
        room_id: String,
        participant: ParticipantId,
        /// Whether the removed participant held the Stage. Read under the same
        /// lock as the removal for the same reason as [`RoomEvent::Left`].
        was_presenter: bool,
    },
    /// The host cleared a removal (ADR-0017); the person may join again.
    AllowedBack {
        room_id: String,
        participant: ParticipantId,
    },
    HostChanged {
        room_id: String,
        host: ParticipantId,
    },
    CoHostChanged {
        room_id: String,
        participant: ParticipantId,
        co_host: bool,
    },
    /// A participant started sharing their screen.
    ShareStarted {
        room_id: String,
        participant: ParticipantId,
        /// Whether this request moved the Stage. `false` for an idempotent
        /// retry by the presenter already holding the slot, decided under the
        /// service's lock so the fan-out cannot emit a duplicate
        /// `presenter_changed`.
        changed: bool,
    },
    /// The presenter's share was stopped, by themselves or a moderator. A
    /// departure or removal is reported as its own `Left`/`Removed` event; the
    /// HTTP layer fans the cleared Stage out as `PresenterChanged { None }`.
    ShareStopped {
        room_id: String,
        participant: ParticipantId,
    },
    /// A host or co-host narrowed or reopened who may share.
    SharePolicyChanged {
        room_id: String,
        policy: SharePolicy,
    },
    /// A participant raised or lowered their hand.
    HandRaised {
        room_id: String,
        participant: ParticipantId,
        raised: bool,
    },
    /// A participant's speech activity changed (the active-speaker signal).
    Speaking {
        room_id: String,
        participant: ParticipantId,
        speaking: bool,
    },
    /// A chat message was posted. `line` is the server-assigned message: its
    /// id, its author (taken from the seat, never the frame), its timestamp and
    /// its body.
    Chat {
        room_id: String,
        line: ChatLine,
    },
}

/// A created room and its host's credential. The token appears exactly once,
/// here, on its way to the client that created the room.
#[derive(Debug)]
pub struct RoomCreation {
    pub room_id: RoomId,
    pub participant_id: ParticipantId,
    pub token: ParticipantToken,
}

/// A join credential, issued but not yet seated.
#[derive(Debug)]
pub struct JoinTicket {
    pub participant_id: ParticipantId,
    pub token: ParticipantToken,
    /// Set when a reconnect to the parent while a breakout session is open
    /// finds an active assignment: the client follows this grant into its
    /// child room instead of sitting in Main.
    pub transition: Option<openroom_proto::breakout::TransitionGrant>,
}

/// How long an issued credential may wait for its socket. Long enough to
/// survive a slow page load, short enough that abandoned tickets cannot pile
/// up: the ticket is the only thing in this service that holds plaintext, and
/// it only exists until the socket arrives.
pub(crate) const TICKET_TTL: Duration = Duration::from_secs(120);

pub(crate) struct Ticket {
    pub(crate) room_id: String,
    pub(crate) participant_id: ParticipantId,
    pub(crate) name: DisplayName,
    pub(crate) issued_at: SystemTime,
    /// True when redeeming a breakout transition grant: `attach` transfers the
    /// participant's seat from wherever they sat to the ticket's room.
    pub(crate) transfer: bool,
    /// True when the credential was recognised as an identity already in the
    /// meeting (a reconnect or a transfer). Such a participant is never
    /// refused by the tree cap at attach: they were part of the tree before.
    pub(crate) recognized: bool,
}

// -- persistence --------------------------------------------------------------

/// Where room state lives across a restart. The trait is deliberately about
/// snapshots, not rooms: a store cannot mutate membership, it can only keep
/// what the service told it.
pub trait RoomStore: Send + Sync {
    fn load(&self) -> Result<Vec<RoomSnapshot>, String>;
    fn save(&self, rooms: &[RoomSnapshot]) -> Result<(), String>;
}

/// In-process store: survives a [`RoomService`] rebuild, not a process restart.
/// This is what `RoomService::new()` uses, and what tests use when they do not
/// care about the file.
#[derive(Default)]
pub struct MemoryRoomStore {
    snapshot: Mutex<Vec<RoomSnapshot>>,
}

impl RoomStore for MemoryRoomStore {
    fn load(&self) -> Result<Vec<RoomSnapshot>, String> {
        Ok(self.snapshot.lock().unwrap().clone())
    }

    fn save(&self, rooms: &[RoomSnapshot]) -> Result<(), String> {
        *self.snapshot.lock().unwrap() = rooms.to_vec();
        Ok(())
    }
}

/// JSON file store: one document, rewritten on every change, replaced
/// atomically so a crash mid-write cannot truncate the last good state.
pub struct JsonRoomStore {
    path: PathBuf,
}

impl JsonRoomStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl RoomStore for JsonRoomStore {
    fn load(&self) -> Result<Vec<RoomSnapshot>, String> {
        let raw = match std::fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            // No file yet is the first start, not an error.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{}: {e}", self.path.display())),
        };
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        let doc: WireDocument = serde_json::from_str(&raw)
            .map_err(|e| format!("{}: not a room store: {e}", self.path.display()))?;
        doc.rooms
            .into_iter()
            .map(|w| {
                w.into_snapshot()
                    .map_err(|e| format!("{}: {e}", self.path.display()))
            })
            .collect()
    }

    fn save(&self, rooms: &[RoomSnapshot]) -> Result<(), String> {
        let doc = WireDocument {
            rooms: rooms.iter().map(WireRoom::from_snapshot).collect(),
        };
        let body = serde_json::to_string_pretty(&doc)
            .map_err(|e| format!("{}: {e}", self.path.display()))?;
        let tmp = self.path.with_extension("json.tmp");
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&tmp, body).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        Ok(())
    }
}

// The wire shape. Room state is not a public API: this document is internal to
// one deployment's data directory, so it may change with the code.
//
// `token` fields hold the SHA-256 digest of the participant's credential, in
// hex — never the token. That is the whole point of storing a digest: a copy
// of this file is not a set of keys.

#[derive(Serialize, Deserialize)]
struct WireDocument {
    rooms: Vec<WireRoom>,
}

#[derive(Serialize, Deserialize)]
struct WireRoom {
    id: String,
    /// The host's public id.
    host: String,
    /// SHA-256 (hex) of the host's credential.
    host_token: String,
    passcode_phc: Option<String>,
    participants: Vec<WireParticipant>,
    state: String,
    created_at_ms: i64,
    deadline_ms: Option<i64>,
    cap: u32,
    /// "strict" | "allow" (ADR-0018). Default keeps pre-2a stores loadable —
    /// a store without the field reads as the strict rule those rooms had.
    #[serde(default)]
    mute_mode: String,
    locked: bool,
    /// People the host removed (ADR-0017); default keeps stores without the
    /// field loadable — a store without it reads as "no one was removed".
    #[serde(default)]
    removed: Vec<WireRemoval>,
    /// The account that created the room, when one did (accounts mode). The
    /// live-room quota is per creator, and it has to survive a restart to
    /// mean anything.
    #[serde(default)]
    created_by: Option<String>,
    ended_by: Option<String>,
    /// When the last seat left (ms since the epoch); `None` = seated, or a
    /// store from before the idle rule, which reads as "not empty".
    #[serde(default)]
    empty_since_ms: Option<i64>,
    /// "all" | "host_only". Default keeps pre-2a stores loadable — a
    /// store without the field predates screen share and reads as `all`.
    #[serde(default)]
    share_policy: String,
    /// The participant presenting their screen, if any. Default keeps
    /// pre-2a stores loadable.
    #[serde(default)]
    presenter: Option<String>,
    /// The room's recent chat, oldest first. Default keeps pre-chat stores
    /// loadable — a store without the field reads as no chat.
    #[serde(default)]
    chat: Vec<WireChatLine>,
    /// The last chat id assigned. Default 0 continues the sequence from the
    /// start, which is correct for a store that predates chat.
    #[serde(default)]
    chat_seq: u64,
}

#[derive(Serialize, Deserialize)]
struct WireParticipant {
    /// Public id (in rosters and events).
    id: String,
    /// SHA-256 (hex) of the seat's credential.
    token: String,
    name: String,
    role: String,
    mic_muted: bool,
    camera_off: bool,
    /// A host forced the mic down; default keeps pre-2a stores loadable.
    #[serde(default)]
    host_muted: bool,
    /// The participant raised their hand. Default keeps pre-chat stores
    /// loadable (a store without the field reads as hand down).
    #[serde(default)]
    hand_raised: bool,
    /// The participant's mic was producing speech. Default keeps pre-chat
    /// stores loadable; a room that loads with a muted speaking seat is
    /// normalised by `Room::restore`.
    #[serde(default)]
    speaking: bool,
    joined_at_ms: i64,
}

/// One stored chat line. Independent of the domain's [`ChatLine`] like the
/// rest of this module: the store's shape is internal, and the domain stays
/// transport-free.
#[derive(Serialize, Deserialize)]
struct WireChatLine {
    msg_id: String,
    sender_id: String,
    sender_name: String,
    sent_at_ms: u64,
    text: String,
}

#[derive(Serialize, Deserialize)]
struct WireRemoval {
    id: String,
    token: String,
}

fn to_ms(t: SystemTime) -> i64 {
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_millis().min(i64::MAX as u128) as i64,
        // Before the epoch cannot happen for a server clock; clamping beats a
        // panic in a persistence path.
        Err(_) => 0,
    }
}

fn from_ms(ms: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64)
}

impl WireRoom {
    fn from_snapshot(s: &RoomSnapshot) -> Self {
        Self {
            id: s.id.as_str().to_string(),
            host: s.host.as_str().to_string(),
            host_token: s.host_token.to_hex(),
            passcode_phc: s.passcode.as_ref().map(|p| p.phc().to_string()),
            participants: s
                .participants
                .iter()
                .map(|p| WireParticipant {
                    id: p.id.as_str().to_string(),
                    token: p.token.to_hex(),
                    name: p.name.as_str().to_string(),
                    role: p.role.as_str().to_string(),
                    mic_muted: p.media.mic_muted,
                    camera_off: p.media.camera_off,
                    host_muted: p.host_muted,
                    hand_raised: p.hand_raised,
                    speaking: p.speaking,
                    joined_at_ms: to_ms(p.joined_at),
                })
                .collect(),
            state: match s.state {
                RoomState::Active => "active".to_string(),
                RoomState::Ended => "ended".to_string(),
            },
            created_at_ms: to_ms(s.created_at),
            deadline_ms: s.deadline.map(to_ms),
            cap: s.cap,
            mute_mode: s.mute_mode.as_str().to_string(),
            locked: s.locked,
            removed: s
                .removed
                .iter()
                .map(|r| WireRemoval {
                    id: r.id.as_str().to_string(),
                    token: r.token.to_hex(),
                })
                .collect(),
            created_by: s.created_by.as_ref().map(|u| u.as_str().to_string()),
            ended_by: s.ended_by.map(|r| match r {
                EndReason::Host => "host".to_string(),
                EndReason::Expired => "expired".to_string(),
                EndReason::Idle => "idle".to_string(),
            }),
            empty_since_ms: s.empty_since.map(to_ms),
            share_policy: s.share_policy.as_str().to_string(),
            presenter: s.presenter.as_ref().map(|p| p.as_str().to_string()),
            chat: s
                .chat
                .iter()
                .map(|l| WireChatLine {
                    msg_id: l.msg_id.clone(),
                    sender_id: l.sender_id.as_str().to_string(),
                    sender_name: l.sender_name.as_str().to_string(),
                    sent_at_ms: l.sent_at_ms,
                    text: l.text.clone(),
                })
                .collect(),
            chat_seq: s.chat_seq,
        }
    }

    fn into_snapshot(self) -> Result<RoomSnapshot, String> {
        let state = match self.state.as_str() {
            "active" => RoomState::Active,
            "ended" => RoomState::Ended,
            other => return Err(format!("room {}: unknown state {other:?}", self.id)),
        };
        let ended_by = match self.ended_by.as_deref() {
            None => None,
            Some("host") => Some(EndReason::Host),
            Some("expired") => Some(EndReason::Expired),
            Some("idle") => Some(EndReason::Idle),
            Some(other) => return Err(format!("room {}: unknown ended_by {other:?}", self.id)),
        };
        if state == RoomState::Ended && ended_by.is_none() {
            return Err(format!("room {}: ended without a reason", self.id));
        }
        if state == RoomState::Active && ended_by.is_some() {
            return Err(format!("room {}: active but has a reason", self.id));
        }
        if self.cap == 0 {
            return Err(format!("room {}: capacity 0", self.id));
        }
        let mute_mode = match self.mute_mode.as_str() {
            "" | "strict" => MuteMode::Strict,
            "allow" => MuteMode::Allow,
            other => return Err(format!("room {}: unknown mute_mode {other:?}", self.id)),
        };
        let host_token = TokenHash::from_hex(&self.host_token)
            .map_err(|e| format!("room {}: host_token: {e}", self.id))?;

        let participants = self
            .participants
            .into_iter()
            .map(|p| {
                let role = match p.role.as_str() {
                    "host" => Role::Host,
                    "cohost" => Role::CoHost,
                    "guest" => Role::Guest,
                    other => return Err(format!("unknown role {other:?}")),
                };
                Ok(openroom_domain::room::Participant {
                    id: ParticipantId::new(p.id),
                    token: TokenHash::from_hex(&p.token)
                        .map_err(|e| format!("participant token: {e}"))?,
                    name: DisplayName::new(p.name).map_err(|e| e.to_string())?,
                    role,
                    media: MediaState {
                        mic_muted: p.mic_muted,
                        camera_off: p.camera_off,
                    },
                    host_muted: p.host_muted,
                    hand_raised: p.hand_raised,
                    speaking: p.speaking,
                    joined_at: from_ms(p.joined_at_ms),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;

        let removed = self
            .removed
            .into_iter()
            .map(|r| {
                Ok(Removal {
                    id: ParticipantId::new(r.id),
                    token: TokenHash::from_hex(&r.token)
                        .map_err(|e| format!("removal token: {e}"))?,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;

        // Invariants the rest of the domain relies on, re-checked at the
        // boundary where they could arrive violated (a hand-edited file).
        if let Some(dup) = first_duplicate(participants.iter().map(|p| p.id.as_str())) {
            return Err(format!("room {}: two seats with id {dup}", self.id));
        }
        let mut seen_tokens: HashMap<TokenHash, &str> = HashMap::new();
        for p in &participants {
            if let Some(other) = seen_tokens.insert(p.token, p.id.as_str()) {
                return Err(format!(
                    "room {}: seats {other} and {} share a credential",
                    self.id,
                    p.id.as_str()
                ));
            }
        }
        let hosts: Vec<&ParticipantId> = participants
            .iter()
            .filter(|p| p.role.is_host())
            .map(|p| &p.id)
            .collect();
        if hosts.len() > 1 {
            return Err(format!("room {}: {} hosts", self.id, hosts.len()));
        }
        let host = ParticipantId::new(self.host);
        if let Some(seated) = hosts.first()
            && **seated != host
        {
            return Err(format!(
                "room {}: seated host is not the room host",
                self.id
            ));
        }
        if let Some(seated) = participants.iter().find(|p| p.id == host)
            && seated.token != host_token
        {
            return Err(format!(
                "room {}: the host seat does not hold the host credential",
                self.id
            ));
        }
        let share_policy = match self.share_policy.as_str() {
            "" | "all" => SharePolicy::All,
            "host_only" => SharePolicy::HostOnly,
            other => return Err(format!("room {}: unknown share_policy {other:?}", self.id)),
        };
        // A presenter that is no longer seated is not a reason to refuse the
        // whole store: a crash between the seat removal and the next write
        // would otherwise keep the room from loading. Heal to "nobody sharing".
        let mut presenter = self.presenter.map(ParticipantId::new);
        if let Some(p) = &presenter
            && !participants.iter().any(|x| &x.id == p)
        {
            presenter = None;
        }
        // A stored chat line names its author with the domain's own types, so
        // the boundary re-validates the display name exactly as it does for a
        // seat (a hand-edited store cannot smuggle in a bad name).
        let chat = self
            .chat
            .into_iter()
            .map(|l| {
                Ok(ChatLine {
                    msg_id: l.msg_id,
                    sender_id: ParticipantId::new(l.sender_id),
                    sender_name: DisplayName::new(l.sender_name)
                        .map_err(|e| format!("chat sender name: {e}"))?,
                    sent_at_ms: l.sent_at_ms,
                    text: l.text,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;

        Ok(RoomSnapshot {
            id: RoomId::new(self.id),
            host,
            host_token,
            passcode: self.passcode_phc.map(PasswordHash::from_phc),
            participants,
            state,
            created_at: from_ms(self.created_at_ms),
            deadline: self.deadline_ms.map(from_ms),
            cap: self.cap,
            mute_mode,
            locked: self.locked,
            removed,
            created_by: self.created_by.map(UserId::new),
            ended_by,
            empty_since: self.empty_since_ms.map(from_ms),
            share_policy,
            presenter,
            chat: chat.into(),
            chat_seq: self.chat_seq,
        })
    }
}

/// The first value that appears twice, if any. Small helper so the load path
/// can name the offending id in its error.
fn first_duplicate<'a>(values: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut seen = HashSet::new();
    values.into_iter().find(|v| !seen.insert(*v))
}

// -- the service --------------------------------------------------------------

/// What a create needs from its caller: the host's choice of ID (already parsed
/// and normalised under the deployment's policy), the name they typed, the
/// door's password if any, the mute policy, and — in accounts mode — the
/// account whose live-room quota the room counts against. Grouped so the
/// arguments cannot be swapped pairwise.
pub struct NewRoom<'a> {
    pub id: RoomId,
    pub created_by: Option<&'a UserId>,
    pub host_name: DisplayName,
    pub passcode: Option<&'a str>,
    pub mute_mode: MuteMode,
}

pub struct RoomService {
    pub(crate) rooms: Mutex<HashMap<String, Room>>,
    store: Arc<dyn RoomStore>,
    /// The deployment's live-room ceiling and idle window. Process-wide limits,
    /// not plan rules: they protect the box, so they are configured rather than
    /// entitled per creator.
    limits: ServiceLimits,
    /// Rooms whose pre-expiry warning has already fired, so the ticker warns
    /// once rather than every period.
    warned: Mutex<HashSet<String>>,
    /// Issued credentials waiting for their socket, keyed by digest. The only
    /// place in the service that holds a plaintext token, and only until it is
    /// redeemed.
    pub(crate) tickets: Mutex<HashMap<TokenHash, Ticket>>,
    /// Breakout sessions across the meeting tree: child room links, transition
    /// grants and the server clock state that closes them.
    pub(crate) breakout: Mutex<crate::breakout::BreakoutState>,
}

/// The deployment's live-room ceiling and its idle rule.
#[derive(Clone, Copy, Debug)]
pub struct ServiceLimits {
    /// Active rooms this process will hold. 0 is a configuration error.
    pub max_active_rooms: u32,
    /// How long a room with nobody in it keeps its ID. Zero = forever (the
    /// room is then only released by ending or by its deadline).
    pub idle_timeout: Duration,
}

impl Default for ServiceLimits {
    fn default() -> Self {
        Self {
            max_active_rooms: 1000,
            idle_timeout: Duration::from_secs(3600),
        }
    }
}

impl Default for RoomService {
    fn default() -> Self {
        Self::new()
    }
}

impl RoomService {
    pub fn new() -> Self {
        Self::with_limits(
            Arc::new(MemoryRoomStore::default()),
            ServiceLimits::default(),
        )
        .expect("an empty store loads")
    }

    /// Build from a store, restoring every room it holds, under the
    /// deployment's limits. This is the restart path: deadlines are anchored to
    /// the original `created_at`, so a room that ran out while the process was
    /// down is ended by the first tick.
    pub fn with_limits(
        store: Arc<dyn RoomStore>,
        limits: ServiceLimits,
    ) -> Result<Self, RoomServiceError> {
        if limits.max_active_rooms == 0 {
            return Err(RoomServiceError::Store(
                "max_active_rooms must be at least 1".to_string(),
            ));
        }
        let snapshots = store.load().map_err(RoomServiceError::Store)?;
        let mut rooms = HashMap::new();
        for snapshot in snapshots {
            let id = snapshot.id.as_str().to_string();
            if rooms.contains_key(&id) {
                return Err(RoomServiceError::Store(format!("duplicate room id {id}")));
            }
            rooms.insert(id, Room::restore(snapshot));
        }
        Ok(Self {
            rooms: Mutex::new(rooms),
            store,
            limits,
            warned: Mutex::new(HashSet::new()),
            tickets: Mutex::new(HashMap::new()),
            breakout: Mutex::new(crate::breakout::BreakoutState::default()),
        })
    }

    /// Build from a store with the documented defaults. Kept because the
    /// ceiling is not what a test of the store's rules is about.
    pub fn with_store(store: Arc<dyn RoomStore>) -> Result<Self, RoomServiceError> {
        Self::with_limits(store, ServiceLimits::default())
    }

    /// Create a room and mint the host's credential. The host is seated at
    /// creation: they created the meeting and hold its key.
    ///
    /// The ID is the host's choice (ADR-0019), already parsed and normalised
    /// under the deployment's policy. It must be free: a create that collides
    /// with a live room is refused rather than quietly replacing it, because
    /// the room behind that ID has people in it.
    ///
    /// `created_by` is the *account* that created it, when the deployment is
    /// in accounts mode; the live-room quota is per creator. It is not the
    /// host's identity — that is the returned credential.
    pub fn create(
        &self,
        new: NewRoom<'_>,
        limits: &Limits,
        now: SystemTime,
    ) -> Result<(RoomCreation, RoomEvent), RoomServiceError> {
        let NewRoom {
            id,
            created_by,
            host_name,
            passcode,
            mute_mode,
        } = new;
        let mut rooms = self.rooms.lock().unwrap();
        if let Some(existing) = rooms.get_mut(id.as_str()) {
            // A room that is over has released its ID: the meeting is done, and
            // holding the ID would let an abandoned name squat the product's
            // namespace forever. The ended state is dropped with it (its
            // tombstone died with the room, ADR-0017), so a client still
            // polling the old meeting gets "unknown" rather than someone
            // else's live room.
            existing.expire_if_due(now);
            existing.expire_if_idle(now, self.limits.idle_timeout);
            if existing.state() == RoomState::Active {
                return Err(RoomServiceError::RoomIdInUse);
            }
            rooms.remove(id.as_str());
        }
        // The deployment's ceiling, checked after the release above: creating
        // the 1001st live room is refused, replacing a dead one is not.
        let live = rooms
            .values()
            .filter(|r| r.state() == RoomState::Active)
            .count() as u32;
        if live >= self.limits.max_active_rooms {
            return Err(RoomServiceError::ServerAtCapacity {
                max: self.limits.max_active_rooms,
            });
        }
        if let Some(creator) = created_by {
            let live = rooms
                .values()
                .filter(|r| r.state() == RoomState::Active && r.created_by() == Some(creator))
                .count() as u32;
            if live >= limits.max_live_rooms_per_user {
                return Err(RoomServiceError::RoomLimit {
                    cap: limits.max_live_rooms_per_user,
                });
            }
        }
        let pass_hash = match passcode {
            Some(p) if !p.is_empty() => {
                Some(crypto::hash_secret(p).map_err(RoomServiceError::Store)?)
            }
            _ => None,
        };
        let (participant_id, token) = mint_identity();
        let mut room = Room::create(
            id.clone(),
            HostSeat {
                id: participant_id.clone(),
                token: token.hash(),
                name: host_name,
            },
            pass_hash,
            limits,
            mute_mode,
            now,
        );
        room.set_created_by(created_by.cloned());
        rooms.insert(id.as_str().to_string(), room);
        self.persist(&rooms)?;
        let room_id = id.as_str().to_string();
        Ok((
            RoomCreation {
                room_id: id,
                participant_id,
                token,
            },
            RoomEvent::Created { room_id },
        ))
    }

    /// Validate the door and mint a credential for a newcomer.
    ///
    /// This is a *pre-check*: [`Self::attach`] re-asks the domain when the
    /// socket arrives, because a lock, a removal or the cap can change in
    /// between. `presented` is the credential the client already holds, if any
    /// — the only thing this path uses it for is the tombstone: a person who
    /// was removed and whose own tab retries with the credential it was
    /// removed with must hear "removed", not "welcome back".
    pub fn issue(
        &self,
        room_id: &str,
        name: DisplayName,
        passcode: Option<&str>,
        presented: Option<&ParticipantToken>,
        now: SystemTime,
    ) -> Result<JoinTicket, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let presented_hash = presented.map(|t| t.hash());
        {
            let Some(room) = rooms.get_mut(room_id) else {
                return Err(RoomServiceError::NoSuchRoom);
            };
            room.expire_if_due(now);
            room.expire_if_idle(now, self.limits.idle_timeout);
            if room.state() == RoomState::Ended {
                return Err(RoomError::RoomEnded.into());
            }
            if let Some(h) = &presented_hash
                && room.is_removed(h)
            {
                return Err(RoomError::Removed.into());
            }
            if room.locked()
                && !presented_hash
                    .as_ref()
                    .is_some_and(|h| room.is_host_token(h))
            {
                return Err(RoomError::Locked.into());
            }
            if room.has_passcode()
                && !passcode.is_some_and(|p| {
                    crypto::verify_secret(p, room.passcode_hash().expect("checked"))
                })
            {
                return Err(RoomError::Refused.into());
            }
        }
        // Breakout tree rules: child rooms refuse direct joins; a newcomer to
        // a full tree is refused; a recognised reconnect keeps its identity.
        let identity = crate::breakout::check_issue(
            &rooms,
            &self.breakout,
            room_id,
            presented_hash.as_ref(),
            now,
        )?;
        let (minted_id, token) = mint_identity();
        let recognized = identity.is_some();
        let participant_id = identity.unwrap_or(minted_id);
        if recognized {
            // Hold the returning member's slot until they actually attach.
            crate::breakout::reserve_identity(&self.breakout, room_id, &participant_id, now);
        }
        let token_hash = token.hash();
        let transition = crate::breakout::finish_issue(
            &rooms,
            &self.breakout,
            room_id,
            &participant_id,
            &token_hash,
            now,
        );
        let mut tickets = self.tickets.lock().unwrap();
        tickets.retain(|_, t| now.duration_since(t.issued_at).unwrap_or_default() < TICKET_TTL);
        tickets.insert(
            token_hash,
            Ticket {
                room_id: room_id.to_string(),
                participant_id: participant_id.clone(),
                name,
                issued_at: now,
                transfer: false,
                recognized,
            },
        );
        Ok(JoinTicket {
            participant_id,
            token,
            transition,
        })
    }

    /// Seat a presented credential: a re-attach to an existing seat, or the
    /// redemption of a join ticket. Anything else is refused.
    ///
    /// A credential with no seat and no ticket is not a member — that is the
    /// path after a restart (tickets are memory) and the path a tombstoned
    /// client takes, and the two are named differently so a client can tell
    /// "join again" from "you were removed".
    pub fn attach(
        &self,
        room_id: &str,
        token: &ParticipantToken,
        now: SystemTime,
    ) -> Result<ParticipantId, RoomServiceError> {
        let hash = token.hash();
        let mut rooms = self.rooms.lock().unwrap();
        {
            let Some(room) = rooms.get_mut(room_id) else {
                return Err(RoomServiceError::NoSuchRoom);
            };
            // A meeting that is over admits nobody, including a member whose
            // seat is still in the restored state.
            room.expire_if_due(now);
            room.expire_if_idle(now, self.limits.idle_timeout);
            if room.state() == RoomState::Ended {
                return Err(RoomError::RoomEnded.into());
            }
            if let Some(seated) = room.participant_by_token(&hash) {
                return Ok(seated.id.clone());
            }
            if room.is_removed(&hash) {
                return Err(RoomError::Removed.into());
            }
        }
        let ticket = {
            let mut tickets = self.tickets.lock().unwrap();
            tickets.retain(|_, t| now.duration_since(t.issued_at).unwrap_or_default() < TICKET_TTL);
            // A ticket is for one room. Looking it up by the wrong room must
            // not spend it: the client is still entitled to present it to the
            // room it was issued for (a tab that reconnects to the wrong
            // socket first, then the right one).
            match tickets.get(&hash) {
                Some(t) if t.room_id == room_id => {}
                _ => return Err(RoomServiceError::UnknownCredential),
            }
            tickets.remove(&hash).expect("checked above")
        };
        if ticket.transfer {
            crate::breakout::leave_tree_seats(&mut rooms, &ticket.participant_id, now);
        } else if !ticket.recognized {
            // Concurrent tickets can all have been minted below the cap; the
            // seat is taken under the same locks as the count, so the ceiling
            // holds here too. A recognised identity (a reconnect) was already
            // part of the tree and is never locked out by a newcomer.
            crate::breakout::check_attach(
                &rooms,
                &self.breakout,
                room_id,
                &ticket.participant_id,
                now,
            )?;
        }
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        // A breakout transition mints a fresh credential for the same logical
        // participant. If that participant is the room's host, the room must
        // follow the new credential or the returning host sits as a guest.
        if ticket.transfer && ticket.participant_id == *room.host() {
            room.adopt_host_token(hash);
        }
        let seated = room.join(
            hash,
            ticket.participant_id,
            ticket.name,
            PasscodeVerified,
            now,
        )?;
        let id = seated.id.clone();
        crate::breakout::release_reservation(&self.breakout, &id);
        self.persist(&rooms)?;
        Ok(id)
    }

    pub fn leave(
        &self,
        room_id: &str,
        token: &ParticipantToken,
        now: SystemTime,
    ) -> Result<RoomEvent, RoomServiceError> {
        let hash = token.hash();
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        let participant = room
            .participant_by_token(&hash)
            .map(|p| p.id.clone())
            .ok_or(RoomError::NotJoined)?;
        // Read the Stage *under this lock*, before the leave clears it, so the
        // caller's fan-out decision is the same state the mutation changed.
        let was_presenter = room.presenter() == Some(&participant);
        room.leave(&hash, now)?;
        let room_empty = room.participants().is_empty();
        self.persist(&rooms)?;
        Ok(RoomEvent::Left {
            room_id: room_id.to_string(),
            participant,
            room_empty,
            was_presenter,
        })
    }

    /// Host-only. The room stays in the map (its ended state is the tombstone
    /// signal a reconnecting client reads).
    pub fn end(
        &self,
        room_id: &str,
        token: &ParticipantToken,
    ) -> Result<RoomEvent, RoomServiceError> {
        let hash = token.hash();
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.end(&hash)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::Ended {
            room_id: room_id.to_string(),
            reason: EndReason::Host,
        })
    }

    pub fn set_media_state(
        &self,
        room_id: &str,
        token: &ParticipantToken,
        media: MediaState,
    ) -> Result<RoomEvent, RoomServiceError> {
        let hash = token.hash();
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.set_media_state(&hash, media)?;
        let participant = room
            .participant_by_token(&hash)
            .map(|p| p.id.clone())
            .ok_or(RoomError::NotJoined)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::MediaState {
            room_id: room_id.to_string(),
            participant,
        })
    }

    /// Raise or lower a member's hand. Returns the event to fan out, or `None`
    /// when nothing changed — an unknown participant (a racing removal) or a
    /// hand already where it was asked, which is not news.
    pub fn set_hand(
        &self,
        room_id: &str,
        participant: &ParticipantId,
        raised: bool,
    ) -> Result<Option<RoomEvent>, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        if !room.set_hand(participant, raised) {
            return Ok(None);
        }
        self.persist(&rooms)?;
        Ok(Some(RoomEvent::HandRaised {
            room_id: room_id.to_string(),
            participant: participant.clone(),
            raised,
        }))
    }

    /// Report a member's speech activity. Same shape as
    /// [`set_hand`](Self::set_hand): `None` when nothing changed, including
    /// for an unknown participant or a muted mic (the domain refuses to mark a
    /// muted mic as speaking).
    pub fn set_speaking(
        &self,
        room_id: &str,
        participant: &ParticipantId,
        speaking: bool,
    ) -> Result<Option<RoomEvent>, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        if !room.set_speaking(participant, speaking) {
            return Ok(None);
        }
        self.persist(&rooms)?;
        Ok(Some(RoomEvent::Speaking {
            room_id: room_id.to_string(),
            participant: participant.clone(),
            speaking,
        }))
    }

    /// Store a chat message from a seated participant and return the line to
    /// fan out. The text is expected already trimmed and length-checked by the
    /// adapter (the socket); the room assigns the id, the author and the
    /// timestamp. A sender with no seat (a racing removal) is refused: there is
    /// nobody to post as.
    pub fn chat_send(
        &self,
        room_id: &str,
        from: &ParticipantId,
        text: String,
        now: SystemTime,
    ) -> Result<RoomEvent, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        if room.participant(from).is_none() {
            return Err(RoomError::NotJoined.into());
        }
        let line = room.push_chat(from, text, now);
        self.persist(&rooms)?;
        Ok(RoomEvent::Chat {
            room_id: room_id.to_string(),
            line,
        })
    }

    /// The room's recent chat (oldest first), for a joiner's `ChatHistory`.
    /// `None` = room unknown.
    pub fn chat_history(&self, room_id: &str) -> Option<Vec<ChatLine>> {
        let rooms = self.rooms.lock().unwrap();
        Some(rooms.get(room_id)?.chat_history())
    }

    // -- moderation ----------------------------------------------------------

    pub fn set_locked(
        &self,
        room_id: &str,
        by: &ParticipantToken,
        locked: bool,
    ) -> Result<RoomEvent, RoomServiceError> {
        let hash = by.hash();
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.set_locked(&hash, locked)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::Locked {
            room_id: room_id.to_string(),
            locked,
        })
    }

    pub fn mute(
        &self,
        room_id: &str,
        by: &ParticipantToken,
        target: &ParticipantId,
    ) -> Result<RoomEvent, RoomServiceError> {
        let hash = by.hash();
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.mute(&hash, target)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::Muted {
            room_id: room_id.to_string(),
            participant: target.clone(),
        })
    }

    /// Release a host mute (ADR-0018). Mirrors [`mute`](Self::mute): same
    /// permission matrix, same "room must exist" rule. It clears only the host
    /// flag; the participant unmutes themselves.
    pub fn release(
        &self,
        room_id: &str,
        by: &ParticipantToken,
        target: &ParticipantId,
    ) -> Result<RoomEvent, RoomServiceError> {
        let hash = by.hash();
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.release(&hash, target)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::Released {
            room_id: room_id.to_string(),
            participant: target.clone(),
        })
    }

    pub fn remove(
        &self,
        room_id: &str,
        by: &ParticipantToken,
        target: &ParticipantId,
    ) -> Result<RoomEvent, RoomServiceError> {
        let hash = by.hash();
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        // The Stage read and the removal happen under one lock; a pre-read by
        // the caller would race a concurrent start.
        let was_presenter = room.presenter() == Some(target);
        room.remove(&hash, target)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::Removed {
            room_id: room_id.to_string(),
            participant: target.clone(),
            was_presenter,
        })
    }

    /// Host-only. Clear a removal (ADR-0017): the person may join again.
    pub fn allow_back(
        &self,
        room_id: &str,
        by: &ParticipantToken,
        target: &ParticipantId,
    ) -> Result<RoomEvent, RoomServiceError> {
        let hash = by.hash();
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.allow_back(&hash, target)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::AllowedBack {
            room_id: room_id.to_string(),
            participant: target.clone(),
        })
    }

    pub fn transfer_host(
        &self,
        room_id: &str,
        by: &ParticipantToken,
        target: &ParticipantId,
    ) -> Result<RoomEvent, RoomServiceError> {
        let hash = by.hash();
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.transfer_host(&hash, target)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::HostChanged {
            room_id: room_id.to_string(),
            host: target.clone(),
        })
    }

    pub fn set_co_host(
        &self,
        room_id: &str,
        by: &ParticipantToken,
        target: &ParticipantId,
        co_host: bool,
    ) -> Result<RoomEvent, RoomServiceError> {
        let hash = by.hash();
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.set_co_host(&hash, target, co_host)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::CoHostChanged {
            room_id: room_id.to_string(),
            participant: target.clone(),
            co_host,
        })
    }

    // -- screen share -------------------------------------------------

    pub fn start_share(
        &self,
        room_id: &str,
        by: &ParticipantToken,
    ) -> Result<RoomEvent, RoomServiceError> {
        let hash = by.hash();
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        // Whether the slot was free *inside* the lock decides the fan-out: a
        // retried start (the presenter already holding it) is not news.
        let changed = room.presenter().is_none();
        let participant = room.start_share(&hash)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::ShareStarted {
            room_id: room_id.to_string(),
            participant,
            changed,
        })
    }

    /// End a share. The presenter may stop their own; a host any; a co-host a
    /// guest's only. The permission is the domain's.
    pub fn stop_share(
        &self,
        room_id: &str,
        by: &ParticipantToken,
        target: &ParticipantId,
    ) -> Result<RoomEvent, RoomServiceError> {
        let hash = by.hash();
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.stop_share(&hash, target)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::ShareStopped {
            room_id: room_id.to_string(),
            participant: target.clone(),
        })
    }

    /// Narrow or reopen who may share. Host or co-host only.
    pub fn set_share_policy(
        &self,
        room_id: &str,
        by: &ParticipantToken,
        policy: SharePolicy,
    ) -> Result<RoomEvent, RoomServiceError> {
        let hash = by.hash();
        let mut rooms = self.rooms.lock().unwrap();
        let Some(room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        room.set_share_policy(&hash, policy)?;
        self.persist(&rooms)?;
        Ok(RoomEvent::SharePolicyChanged {
            room_id: room_id.to_string(),
            policy,
        })
    }

    // -- the clock -----------------------------------------------------------

    /// One tick of the server-side meeting clock: end every room whose
    /// deadline has passed, and warn once for every room approaching it.
    ///
    /// `now` is a parameter, not `SystemTime::now()`, so the rule is testable
    /// with a fake clock and cannot be bent by a wall-clock jump inside a
    /// handler.
    pub fn tick(&self, now: SystemTime, warning_window: Duration) -> Vec<RoomEvent> {
        let mut rooms = self.rooms.lock().unwrap();
        let mut events = Vec::new();
        for (id, room) in rooms.iter_mut() {
            if room.expire_if_due(now) {
                self.warned.lock().unwrap().remove(id);
                events.push(RoomEvent::Ended {
                    room_id: id.clone(),
                    reason: EndReason::Expired,
                });
                continue;
            }
            // Release the ID of a room nobody has been in for the configured
            // window. The reason is its own so a client can tell "everyone
            // left" from "time ran out".
            if room.expire_if_idle(now, self.limits.idle_timeout) {
                self.warned.lock().unwrap().remove(id);
                events.push(RoomEvent::Ended {
                    room_id: id.clone(),
                    reason: EndReason::Idle,
                });
                continue;
            }
            let Some(left) = room.time_left(now) else {
                continue;
            };
            // `left == 0` means the deadline is exactly now: already handled
            // above by `expire_if_due`, so only strictly-positive remains.
            if left <= warning_window && left > Duration::ZERO {
                let mut warned = self.warned.lock().unwrap();
                if warned.insert(id.clone()) {
                    events.push(RoomEvent::ExpiryWarning {
                        room_id: id.clone(),
                        seconds_left: left.as_secs(),
                    });
                }
            }
        }
        if !events.is_empty() {
            // A failed persist must not lose the in-memory decision: the room
            // is ended either way, and the next successful write heals the
            // file. Log-worthy, not fatal.
            let Err(e) = self.persist(&rooms) else {
                return events;
            };
            tracing::warn!(error = %e, "room store write failed after tick");
        }
        events
    }

    // -- reads ---------------------------------------------------------------

    /// Read-only view for the roster. `None` = room unknown.
    pub fn roster(
        &self,
        room_id: &str,
    ) -> Option<(RoomState, Vec<openroom_domain::room::Participant>)> {
        let rooms = self.rooms.lock().unwrap();
        let room = rooms.get(room_id)?;
        Some((room.state(), room.participants().to_vec()))
    }

    /// The id a credential belongs to, if the room knows it. This is how an
    /// adapter answers "who is calling" — never from a header the client could
    /// write.
    pub fn participant_of(&self, room_id: &str, token: &ParticipantToken) -> Option<ParticipantId> {
        let rooms = self.rooms.lock().unwrap();
        rooms
            .get(room_id)?
            .participant_by_token(&token.hash())
            .map(|p| p.id.clone())
    }

    /// The room's deadline and lock, for the client's countdown and the
    /// adapter's authorisation. `None` = room unknown.
    pub fn schedule(&self, room_id: &str) -> Option<(Option<SystemTime>, bool, Option<EndReason>)> {
        let rooms = self.rooms.lock().unwrap();
        let room = rooms.get(room_id)?;
        Some((room.deadline(), room.locked(), room.ended_by()))
    }

    /// The room's host-mute policy (ADR-0018). `None` = room unknown.
    pub fn mute_mode(&self, room_id: &str) -> Option<MuteMode> {
        self.rooms.lock().unwrap().get(room_id).map(Room::mute_mode)
    }

    /// The room's screen-share policy and current presenter. `None` =
    /// room unknown.
    pub fn share_state(&self, room_id: &str) -> Option<(SharePolicy, Option<ParticipantId>)> {
        let rooms = self.rooms.lock().unwrap();
        let room = rooms.get(room_id)?;
        Some((room.share_policy(), room.presenter().cloned()))
    }

    /// When the room was opened. The shell's meeting clock counts from this,
    /// so the elapsed time is the server's, not the browser's.
    pub fn created_at(&self, room_id: &str) -> Option<SystemTime> {
        self.rooms
            .lock()
            .unwrap()
            .get(room_id)
            .map(Room::created_at)
    }

    /// The room's health for an operator endpoint: a credential that is seated
    /// somewhere. There is no global account in anonymous mode, so "is this
    /// caller a real participant?" is answered by the rooms themselves.
    /// The room a participant is currently seated in, scanning the registry.
    /// Used by breakout fan-out to reach a member wherever in the meeting tree
    /// they sit (including a host hopping through a child room).
    pub fn room_of_participant(&self, participant: &ParticipantId) -> Option<String> {
        let rooms = self.rooms.lock().unwrap();
        rooms
            .iter()
            .find_map(|(id, room)| room.participant(participant).map(|_| id.clone()))
    }

    pub fn resolve_anywhere(&self, token: &ParticipantToken) -> Option<(String, ParticipantId)> {
        let hash = token.hash();
        let rooms = self.rooms.lock().unwrap();
        rooms.iter().find_map(|(id, room)| {
            room.participant_by_token(&hash)
                .map(|p| (id.clone(), p.id.clone()))
        })
    }

    pub fn room_exists(&self, room_id: &str) -> bool {
        self.rooms.lock().unwrap().contains_key(room_id)
    }

    /// Live room count for a creator account (used by tests and metrics).
    pub fn live_rooms_of(&self, creator: &UserId) -> usize {
        self.rooms
            .lock()
            .unwrap()
            .values()
            .filter(|r| r.created_by() == Some(creator) && r.state() == RoomState::Active)
            .count()
    }

    pub(crate) fn persist(&self, rooms: &HashMap<String, Room>) -> Result<(), RoomServiceError> {
        // Breakout child rooms are ephemeral: their session state is memory
        // only, so a persisted child would come back after a restart as an
        // ordinary room that admits direct joins (no session exists to know it
        // is a child). They live and die with the server clock instead.
        let snapshots: Vec<RoomSnapshot> = rooms
            .values()
            .filter(|room| !room.is_breakout_child())
            .map(Room::snapshot)
            .collect();
        self.store.save(&snapshots).map_err(RoomServiceError::Store)
    }
}

/// A fresh `(public id, secret token)`: 128 bits each, hex-encoded.
///
/// Hex is deliberate. The token travels as a `Sec-WebSocket-Protocol` value,
/// whose alphabet is RFC 6455's `token` production; hex is inside it, and the
/// public id looks the same as the secret so an observer cannot tell which is
/// which from the shape of the string.
pub(crate) fn mint_identity() -> (ParticipantId, ParticipantToken) {
    use std::fmt::Write;
    fn hex16() -> String {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("OS CSPRNG unavailable — cannot mint identities");
        bytes.iter().fold(String::with_capacity(32), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
    }
    let token = ParticipantToken::new(hex16()).expect("hex is a valid RFC 6455 token");
    (ParticipantId::new(hex16()), token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openroom_domain::entitle::Limits;
    use openroom_domain::room::CHAT_CAP;

    fn limits(participants: u32, rooms: u32) -> Limits {
        Limits {
            max_room_participants: participants,
            max_live_rooms_per_user: rooms,
            max_meeting_duration: None,
        }
    }

    fn timed(participants: u32, secs: u64) -> Limits {
        Limits {
            max_room_participants: participants,
            max_live_rooms_per_user: 10,
            max_meeting_duration: Some(Duration::from_secs(secs)),
        }
    }

    fn t(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + secs)
    }

    fn svc() -> RoomService {
        RoomService::new()
    }

    /// Create a room as an account (or anonymously) and return the host's
    /// credential. The ID is derived from `at` so a test that makes several
    /// rooms gets several free IDs without choosing them by hand.
    fn create(
        s: &RoomService,
        creator: Option<&str>,
        passcode: Option<&str>,
        l: &Limits,
        mode: MuteMode,
        at: u64,
    ) -> RoomCreation {
        create_id(s, &format!("room-{at}"), creator, passcode, l, mode, at)
    }

    fn create_id(
        s: &RoomService,
        id: &str,
        creator: Option<&str>,
        passcode: Option<&str>,
        l: &Limits,
        mode: MuteMode,
        at: u64,
    ) -> RoomCreation {
        let owner = creator.map(UserId::new);
        s.create(
            NewRoom {
                id: RoomId::new(id),
                created_by: owner.as_ref(),
                host_name: DisplayName::new("host").unwrap(),
                passcode,
                mute_mode: mode,
            },
            l,
            t(at),
        )
        .expect("create")
        .0
    }

    /// The two-step join a client performs: issue a credential, then attach.
    fn join(
        s: &RoomService,
        room: &str,
        who: &str,
        passcode: Option<&str>,
        at: u64,
    ) -> (ParticipantId, ParticipantToken) {
        let ticket = s
            .issue(room, DisplayName::new(who).unwrap(), passcode, None, t(at))
            .unwrap_or_else(|e| panic!("issue for {who}: {e}"));
        let id = s
            .attach(room, &ticket.token, t(at))
            .unwrap_or_else(|e| panic!("attach for {who}: {e}"));
        assert_eq!(id, ticket.participant_id, "the seat is the issued id");
        (id, ticket.token)
    }

    #[test]
    fn create_respects_the_creators_live_room_limit() {
        let s = svc();
        let one = limits(10, 1);
        create_id(&s, "a", Some("host"), None, &one, MuteMode::Strict, 0);
        assert!(matches!(
            s.create(
                NewRoom {
                    id: RoomId::new("b"),
                    created_by: Some(&UserId::new("host")),
                    host_name: DisplayName::new("host").unwrap(),
                    passcode: None,
                    mute_mode: MuteMode::Strict,
                },
                &one,
                t(1)
            ),
            Err(RoomServiceError::RoomLimit { cap: 1 })
        ));
        let two = limits(10, 2);
        assert!(
            s.create(
                NewRoom {
                    id: RoomId::new("b"),
                    created_by: Some(&UserId::new("host")),
                    host_name: DisplayName::new("host").unwrap(),
                    passcode: None,
                    mute_mode: MuteMode::Strict,
                },
                &two,
                t(2)
            )
            .is_ok()
        );
        assert_eq!(s.live_rooms_of(&UserId::new("host")), 2);
    }

    #[test]
    fn a_taken_room_id_is_refused_and_the_room_behind_it_is_untouched() {
        // The host chooses the ID, so "in use" is an ordinary outcome. What
        // must never happen is the new room landing on top of the old one:
        // the people in it would be thrown out by a stranger's create.
        let s = svc();
        let first = create_id(
            &s,
            "team",
            Some("host"),
            None,
            &limits(10, 10),
            MuteMode::Strict,
            0,
        );
        let (guest, _guest_token) = join(&s, "team", "guest", None, 1);

        assert_eq!(
            s.create(
                NewRoom {
                    id: RoomId::new("team"),
                    created_by: None,
                    host_name: DisplayName::new("impostor").unwrap(),
                    passcode: None,
                    mute_mode: MuteMode::Strict,
                },
                &limits(10, 10),
                t(2)
            )
            .map(|_| ())
            .unwrap_err(),
            RoomServiceError::RoomIdInUse
        );

        // Still the first room: its host, its guest, its roster.
        let (_, roster) = s.roster("team").unwrap();
        assert_eq!(roster.len(), 2);
        assert!(roster.iter().any(|p| p.id == guest));
        assert_eq!(
            s.participant_of("team", &first.token),
            Some(first.participant_id.clone())
        );
    }

    #[test]
    fn an_ended_room_releases_its_id_to_a_new_meeting() {
        // While the ended room is in the map it is the tombstone a reconnecting
        // client reads: same ID, "ended". But the ID is not held forever — an
        // abandoned name would squat the namespace for the life of the
        // deployment and the ended rooms would accumulate without bound. The
        // first create that asks for the ID reclaims it, and that create is a
        // brand-new meeting: no seats, no removals, no credentials.
        let s = svc();
        let room = create_id(
            &s,
            "wrapped",
            Some("host"),
            None,
            &limits(10, 10),
            MuteMode::Strict,
            0,
        );
        let (guest, guest_token) = join(&s, "wrapped", "guest", None, 1);
        s.end("wrapped", &room.token).unwrap();

        // Before reuse: the tombstone answers, and the old host credential is
        // recognised as belonging to an ended meeting rather than unknown.
        assert_eq!(
            s.participant_of("wrapped", &room.token),
            Some(room.participant_id.clone())
        );
        assert!(matches!(
            s.attach("wrapped", &guest_token, t(2)),
            Err(RoomServiceError::Domain(RoomError::RoomEnded))
        ));

        let next = s
            .create(
                NewRoom {
                    id: RoomId::new("wrapped"),
                    created_by: None,
                    host_name: DisplayName::new("next").unwrap(),
                    passcode: None,
                    mute_mode: MuteMode::Allow,
                },
                &limits(10, 10),
                t(60),
            )
            .expect("the ID is free once the meeting it named is over")
            .0;
        assert_ne!(next.participant_id, room.participant_id);

        // The old meeting's facts are gone with it, not inherited by the new
        // one: the old host and guest credentials open nothing here.
        let (_, roster) = s.roster("wrapped").unwrap();
        assert_eq!(roster.len(), 1, "only the new host is seated");
        assert!(
            roster
                .iter()
                .all(|p| p.id != guest && p.id != room.participant_id)
        );
        assert!(matches!(
            s.attach("wrapped", &room.token, t(61)),
            Err(RoomServiceError::UnknownCredential)
        ));
        assert!(matches!(
            s.attach("wrapped", &guest_token, t(61)),
            Err(RoomServiceError::UnknownCredential)
        ));
    }

    #[test]
    fn the_deployment_ceiling_refuses_one_more_room_and_an_ended_one_frees_a_slot() {
        let s = RoomService::with_limits(
            Arc::new(MemoryRoomStore::default()),
            ServiceLimits {
                max_active_rooms: 2,
                idle_timeout: Duration::ZERO,
            },
        )
        .unwrap();
        // A zero ceiling is a configuration error, not "unlimited".
        assert!(
            RoomService::with_limits(
                Arc::new(MemoryRoomStore::default()),
                ServiceLimits {
                    max_active_rooms: 0,
                    idle_timeout: Duration::ZERO,
                },
            )
            .is_err()
        );

        let a = create(&s, None, None, &limits(10, 10), MuteMode::Allow, 0);
        create(&s, None, None, &limits(10, 10), MuteMode::Allow, 1);
        assert_eq!(
            s.create(
                NewRoom {
                    id: RoomId::new("third"),
                    created_by: None,
                    host_name: DisplayName::new("host").unwrap(),
                    passcode: None,
                    mute_mode: MuteMode::Allow,
                },
                &limits(10, 10),
                t(2)
            )
            .map(|_| ())
            .unwrap_err(),
            RoomServiceError::ServerAtCapacity { max: 2 }
        );

        // Ending a meeting releases its slot: the ceiling counts live rooms,
        // not rooms that ever existed.
        s.end(a.room_id.as_str(), &a.token).unwrap();
        create_id(&s, "third", None, None, &limits(10, 10), MuteMode::Allow, 3);
    }

    #[test]
    fn an_idle_room_releases_its_id_at_the_window_and_a_seated_one_never_does() {
        let s = RoomService::with_limits(
            Arc::new(MemoryRoomStore::default()),
            ServiceLimits {
                max_active_rooms: 10,
                idle_timeout: Duration::from_secs(60),
            },
        )
        .unwrap();
        let room = create_id(&s, "quiet", None, None, &limits(10, 10), MuteMode::Allow, 0);
        // Seated: the window does not run, however long the room sits there.
        assert!(s.tick(t(10_000), Duration::ZERO).is_empty());
        assert_eq!(
            s.roster("quiet").map(|(state, _)| state),
            Some(RoomState::Active)
        );

        s.leave("quiet", &room.token, t(10_000)).unwrap();
        // One second short of the window: still live, and the ID is still taken.
        assert!(s.tick(t(10_059), Duration::ZERO).is_empty());
        assert!(matches!(
            s.create(
                NewRoom {
                    id: RoomId::new("quiet"),
                    created_by: None,
                    host_name: DisplayName::new("next").unwrap(),
                    passcode: None,
                    mute_mode: MuteMode::Allow,
                },
                &limits(10, 10),
                t(10_059)
            ),
            Err(RoomServiceError::RoomIdInUse)
        ));

        let events = s.tick(t(10_060), Duration::ZERO);
        assert!(
            matches!(
                events.as_slice(),
                [RoomEvent::Ended {
                    reason: EndReason::Idle,
                    ..
                }]
            ),
            "got {events:?}"
        );
        // And the ID is free again, with no trace of the old meeting's seats.
        let again = create_id(
            &s,
            "quiet",
            None,
            None,
            &limits(10, 10),
            MuteMode::Allow,
            10_061,
        );
        assert_ne!(again.token.expose(), room.token.expose());
        let (_, roster) = s.roster("quiet").unwrap();
        assert_eq!(roster.len(), 1);
    }

    #[test]
    fn the_idle_clock_survives_a_restart_and_legacy_stores_read_as_seated() {
        let (store, path) = temp_store("idle-clock");
        let s = RoomService::with_limits(
            Arc::new(store),
            ServiceLimits {
                max_active_rooms: 10,
                idle_timeout: Duration::from_secs(60),
            },
        )
        .unwrap();
        let room = create_id(&s, "gone", None, None, &limits(10, 10), MuteMode::Allow, 0);
        s.leave("gone", &room.token, t(100)).unwrap();

        // A fresh process loads the same store: the clock it reads is the
        // clock that was saved, anchored to the real leave, not to the restart.
        let again = RoomService::with_limits(
            Arc::new(JsonRoomStore::new(&path)),
            ServiceLimits {
                max_active_rooms: 10,
                idle_timeout: Duration::from_secs(60),
            },
        )
        .unwrap();
        assert!(again.tick(t(159), Duration::ZERO).is_empty());
        assert!(matches!(
            again.tick(t(160), Duration::ZERO).as_slice(),
            [RoomEvent::Ended {
                reason: EndReason::Idle,
                ..
            }]
        ));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn the_hosts_credential_is_not_in_the_store_only_its_digest() {
        let (store, path) = temp_store("digest");
        let s = RoomService::with_store(Arc::new(store)).unwrap();
        let room = create(&s, Some("host"), None, &limits(10, 10), MuteMode::Allow, 0);
        join(&s, room.room_id.as_str(), "guest", None, 1);
        let raw = std::fs::read_to_string(&path).unwrap();

        // The plaintext token is nowhere in the file…
        assert!(
            !raw.contains(room.token.expose()),
            "the store must never hold a credential"
        );
        // …its digest is, because that is what a reconnecting client is
        // checked against.
        assert!(raw.contains(&room.token.hash().to_hex()));
        // And the same holds for every guest seat.
        let roster = s.roster(room.room_id.as_str()).unwrap().1;
        assert!(
            roster.iter().all(|p| raw.contains(&p.token.to_hex())),
            "every seat is stored as a digest"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn every_join_mints_a_fresh_id_and_a_fresh_secret() {
        let s = svc();
        let room = create(&s, Some("host"), None, &limits(10, 10), MuteMode::Allow, 0);
        let (id1, tok1) = join(&s, room.room_id.as_str(), "a", None, 1);
        let (id2, tok2) = join(&s, room.room_id.as_str(), "b", None, 2);
        assert_ne!(id1, id2);
        assert_ne!(tok1.expose(), tok2.expose());
        assert_ne!(tok1.hash(), tok2.hash());
        // 128 bits each, hex-encoded.
        assert_eq!(id1.as_str().len(), 32);
        assert_eq!(tok1.expose().len(), 32);
    }

    #[test]
    fn the_hosts_public_id_is_not_a_credential() {
        let s = svc();
        let room = create(&s, Some("host"), None, &limits(10, 10), MuteMode::Strict, 0);
        // Presenting the host's *public id* as if it were a token resolves to
        // nothing: the id is broadcast, so it cannot be the proof.
        let forged = ParticipantToken::new(room.participant_id.as_str()).unwrap();
        assert_eq!(
            s.participant_of(room.room_id.as_str(), &forged),
            None,
            "a public id must not authenticate"
        );
        assert!(matches!(
            s.attach(room.room_id.as_str(), &forged, t(1)),
            Err(RoomServiceError::UnknownCredential)
        ));
        // The real credential does resolve, to the host's public id.
        assert_eq!(
            s.participant_of(room.room_id.as_str(), &room.token),
            Some(room.participant_id.clone())
        );
    }

    #[test]
    fn passcode_is_required_and_verified() {
        let s = svc();
        let room = create(
            &s,
            Some("host"),
            Some("zebra-1234"),
            &limits(10, 10),
            MuteMode::Strict,
            0,
        );
        let id = room.room_id.as_str();

        // No passcode → refused, wrong passcode → refused.
        assert!(matches!(
            s.issue(id, DisplayName::new("g").unwrap(), None, None, t(1)),
            Err(RoomServiceError::Domain(RoomError::Refused))
        ));
        assert!(matches!(
            s.issue(
                id,
                DisplayName::new("g").unwrap(),
                Some("wrong"),
                None,
                t(1)
            ),
            Err(RoomServiceError::Domain(RoomError::Refused))
        ));
        join(&s, id, "g", Some("zebra-1234"), 1);
    }

    #[test]
    fn a_free_hosts_room_refuses_the_101st_even_if_the_joiner_has_the_add_on() {
        // Replaces the old `the_entitlement_add_on_admits_the_101st`, which
        // asserted the joiner's plan set the cap — the rule ADR-0015 reverses.
        // The host's plan is 100 seats (the host included); there is
        // no parameter a large-plan joiner could pass that would change that,
        // and the absent argument is the proof: RoomService::issue does not
        // take limits.
        let s = svc();
        let room = create(
            &s,
            Some("host"),
            None,
            &limits(100, 10),
            MuteMode::Strict,
            0,
        );
        for i in 0..99u32 {
            join(&s, room.room_id.as_str(), &format!("u{i}"), None, 1);
        }
        assert!(matches!(
            s.issue(
                room.room_id.as_str(),
                DisplayName::new("u99").unwrap(),
                None,
                None,
                t(2)
            )
            .and_then(|ticket| s.attach(room.room_id.as_str(), &ticket.token, t(2))),
            Err(RoomServiceError::Domain(RoomError::RoomFull { cap: 100 }))
        ));
        assert_eq!(s.roster(room.room_id.as_str()).unwrap().1.len(), 100);
    }

    #[test]
    fn a_twenty_seat_room_admits_the_twentieth_and_refuses_the_twenty_first() {
        // A 20-seat room, the host included. The cap is the plan's, not the
        // code's — the same rule as the 100-seat room above and the shipped
        // 50-seat room below, at a smaller number.
        let s = svc();
        let room = create(&s, Some("host"), None, &limits(20, 10), MuteMode::Strict, 0);
        for i in 0..19u32 {
            join(&s, room.room_id.as_str(), &format!("u{i}"), None, 1);
        }
        // 19 guests plus the host = 20: the room is exactly full.
        assert_eq!(s.roster(room.room_id.as_str()).unwrap().1.len(), 20);
        assert!(matches!(
            s.issue(
                room.room_id.as_str(),
                DisplayName::new("u19").unwrap(),
                None,
                None,
                t(2)
            )
            .and_then(|ticket| s.attach(room.room_id.as_str(), &ticket.token, t(2))),
            Err(RoomServiceError::Domain(RoomError::RoomFull { cap: 20 }))
        ));
        assert_eq!(s.roster(room.room_id.as_str()).unwrap().1.len(), 20);
    }

    #[test]
    fn a_fifty_seat_room_admits_fifty_and_refuses_the_fifty_first() {
        // The shipped default plan's seat count (openroomd.toml.example):
        // 50 seats including the host. The 51st join is refused with the cap
        // named, and the first 50 stay seated. Join latency is measured and
        // reported (visible with --nocapture) and bounded only generously:
        // the bound catches a pathological blow-up, it is not a perf gate.
        let s = svc();
        let room = create(&s, Some("host"), None, &limits(50, 10), MuteMode::Strict, 0);
        let mut seated = vec![room.participant_id.clone()];
        let started = std::time::Instant::now();
        for i in 0..49u32 {
            let (id, _) = join(&s, room.room_id.as_str(), &format!("u{i}"), None, 1);
            seated.push(id);
        }
        let elapsed = started.elapsed();
        eprintln!(
            "50-seat room: {} joins in {elapsed:?} ({:.3} ms/join)",
            seated.len(),
            elapsed.as_secs_f64() * 1000.0 / seated.len() as f64
        );
        assert!(
            elapsed < Duration::from_secs(30),
            "49 joins took {elapsed:?}, expected at most seconds"
        );
        assert_eq!(
            s.roster(room.room_id.as_str()).unwrap().0,
            RoomState::Active
        );
        assert_eq!(s.roster(room.room_id.as_str()).unwrap().1.len(), 50);
        assert!(matches!(
            s.issue(
                room.room_id.as_str(),
                DisplayName::new("u49").unwrap(),
                None,
                None,
                t(2)
            )
            .and_then(|ticket| s.attach(room.room_id.as_str(), &ticket.token, t(2))),
            Err(RoomServiceError::Domain(RoomError::RoomFull { cap: 50 }))
        ));
        let (_, roster) = s.roster(room.room_id.as_str()).unwrap();
        assert_eq!(roster.len(), 50, "the refused 51st join displaced nobody");
        assert!(
            seated.iter().all(|id| roster.iter().any(|p| &p.id == id)),
            "every one of the first 50 is still seated"
        );
    }

    #[test]
    fn a_host_with_the_add_on_opens_a_room_the_101st_can_enter() {
        // Same acceptance criterion, correct side of the rule: the add-on
        // works through the *host's* plan at creation time.
        let s = svc();
        let room = create(
            &s,
            Some("host"),
            None,
            &limits(500, 10),
            MuteMode::Strict,
            0,
        );
        for i in 0..100u32 {
            join(&s, room.room_id.as_str(), &format!("u{i}"), None, 1);
        }
        assert_eq!(s.roster(room.room_id.as_str()).unwrap().1.len(), 101);
    }

    #[test]
    fn a_free_plan_guest_joins_a_large_room_while_seats_remain() {
        // The joiner's own plan is irrelevant to admission: a free-plan user
        // is not capped at their own plan's seat count when the meeting they
        // join was opened with more seats. (Structurally true — issue() takes
        // no limits — but the behaviour is pinned anyway.)
        let s = svc();
        let room = create(
            &s,
            Some("host"),
            None,
            &limits(500, 10),
            MuteMode::Strict,
            0,
        );
        let (id, _) = join(&s, room.room_id.as_str(), "free-guest", None, 1);
        let (_, roster) = s.roster(room.room_id.as_str()).unwrap();
        assert_eq!(roster.len(), 2, "the host and the guest");
        assert!(roster.iter().any(|p| p.id == id));
    }

    #[test]
    fn join_leave_end_produce_events() {
        let s = svc();
        let room = create(&s, Some("host"), None, &limits(10, 10), MuteMode::Strict, 0);
        let id = room.room_id.as_str();

        let (guest, guest_token) = join(&s, id, "guest", None, 1);
        match s.leave(id, &guest_token, t(2)).unwrap() {
            RoomEvent::Left {
                participant,
                room_empty,
                ..
            } => {
                assert_eq!(participant, guest);
                assert!(!room_empty, "host is still in");
            }
            other => panic!("wrong event: {other:?}"),
        }
        // The guest's credential outlived the seat: after a leave it has no
        // seat and no ticket, so it cannot re-attach without joining again.
        assert!(matches!(
            s.attach(id, &guest_token, t(2)),
            Err(RoomServiceError::UnknownCredential)
        ));

        match s.leave(id, &room.token, t(3)).unwrap() {
            RoomEvent::Left { room_empty, .. } => assert!(room_empty, "the host left too"),
            other => panic!("wrong event: {other:?}"),
        }
        assert!(matches!(
            s.end(id, &guest_token),
            Err(RoomServiceError::Domain(RoomError::Refused))
        ));
        match s.end(id, &room.token).unwrap() {
            RoomEvent::Ended {
                reason: EndReason::Host,
                ..
            } => {}
            other => panic!("wrong event: {other:?}"),
        }
    }

    #[test]
    fn a_join_ticket_is_single_use_and_expires() {
        let s = svc();
        let room = create(&s, Some("host"), None, &limits(10, 10), MuteMode::Strict, 0);
        let id = room.room_id.as_str();
        let ticket = s
            .issue(id, DisplayName::new("guest").unwrap(), None, None, t(1))
            .unwrap();
        s.attach(id, &ticket.token, t(1)).unwrap();
        // The ticket is spent: a second attach has no ticket and no seat for a
        // second identity… but the seat it created *is* this credential's, so
        // this is a re-attach and must still work. What must not work is a
        // credential that was never attached.
        assert_eq!(
            s.attach(id, &ticket.token, t(2)).unwrap(),
            ticket.participant_id
        );

        let stale = s
            .issue(id, DisplayName::new("late").unwrap(), None, None, t(3))
            .unwrap();
        assert!(
            matches!(
                s.attach(id, &stale.token, t(3) + TICKET_TTL + Duration::from_secs(1)),
                Err(RoomServiceError::UnknownCredential)
            ),
            "an abandoned ticket must not stay a key forever"
        );
    }

    #[test]
    fn a_ticket_is_bound_to_the_room_it_was_issued_for() {
        let s = svc();
        let a = create(&s, Some("host"), None, &limits(10, 10), MuteMode::Strict, 0);
        let b = create(&s, Some("host"), None, &limits(10, 10), MuteMode::Strict, 1);
        let ticket = s
            .issue(
                a.room_id.as_str(),
                DisplayName::new("guest").unwrap(),
                None,
                None,
                t(2),
            )
            .unwrap();
        assert!(matches!(
            s.attach(b.room_id.as_str(), &ticket.token, t(2)),
            Err(RoomServiceError::UnknownCredential)
        ));
        // The right room still honours it.
        assert!(s.attach(a.room_id.as_str(), &ticket.token, t(2)).is_ok());
    }

    #[test]
    fn a_removed_credential_is_refused_at_both_steps() {
        let s = svc();
        let room = create(&s, Some("host"), None, &limits(10, 10), MuteMode::Strict, 0);
        let id = room.room_id.as_str();
        let (guest, guest_token) = join(&s, id, "guest", None, 1);
        s.remove(id, &room.token, &guest).unwrap();

        // The socket path (attach) and the join path (issue) both refuse this
        // credential: a removed tab keeps its token and would retry with it.
        assert!(matches!(
            s.attach(id, &guest_token, t(2)),
            Err(RoomServiceError::Domain(RoomError::Removed))
        ));
        assert!(matches!(
            s.issue(
                id,
                DisplayName::new("guest").unwrap(),
                None,
                Some(&guest_token),
                t(3)
            ),
            Err(RoomServiceError::Domain(RoomError::Removed))
        ));
        // The host's allow-back clears the tombstone: the door reopens for
        // this credential, and the join it is now allowed to make gives it a
        // fresh seat (the removal ended the old one — ADR-0016's rule). The
        // credential is not a key to a seat it no longer holds, so the reopen
        // is proved on the join path, which is the only admission path a
        // client has.
        s.allow_back(id, &room.token, &guest).unwrap();
        let ticket = s
            .issue(
                id,
                DisplayName::new("guest").unwrap(),
                None,
                Some(&guest_token),
                t(4),
            )
            .expect("the tombstone is gone");
        let back = s.attach(id, &ticket.token, t(4)).unwrap();
        assert_eq!(back, ticket.participant_id);
        assert_ne!(
            back, guest,
            "a fresh seat under a fresh credential, not the old seat back"
        );
        assert_eq!(
            s.roster(id).unwrap().1.len(),
            2,
            "host and the returning guest"
        );
    }

    #[test]
    fn media_state_only_for_members() {
        let s = svc();
        let room = create(&s, Some("host"), None, &limits(10, 10), MuteMode::Strict, 0);
        let id = room.room_id.as_str();
        let stranger = ParticipantToken::new("0".repeat(32)).unwrap();
        assert!(
            matches!(
                s.set_media_state(
                    id,
                    &stranger,
                    MediaState {
                        mic_muted: true,
                        camera_off: false
                    }
                ),
                Err(RoomServiceError::Domain(RoomError::NotJoined))
            ),
            "not a member"
        );
        assert!(matches!(
            s.set_media_state(
                id,
                &room.token,
                MediaState {
                    mic_muted: true,
                    camera_off: false
                }
            ),
            Ok(RoomEvent::MediaState { .. })
        ));
        let (state, roster) = s.roster(id).unwrap();
        assert_eq!(state, RoomState::Active);
        assert!(roster[0].media.mic_muted);
    }

    // -- hand, speaking and chat --------------------------------------------

    #[test]
    fn hand_and_speaking_are_tracked_and_only_changes_are_events() {
        let (s, room, guest, _guest_token) = room_with_party();
        let id = room.room_id.as_str();

        // A fresh seat: hand down, not speaking.
        let g = s
            .roster(id)
            .unwrap()
            .1
            .into_iter()
            .find(|p| p.id == guest)
            .unwrap();
        assert!(!g.hand_raised && !g.speaking);

        assert_eq!(
            s.set_hand(id, &guest, true).unwrap(),
            Some(RoomEvent::HandRaised {
                room_id: id.to_string(),
                participant: guest.clone(),
                raised: true,
            })
        );
        // Repeating the value is not news.
        assert_eq!(s.set_hand(id, &guest, true).unwrap(), None);
        assert!(
            s.roster(id)
                .unwrap()
                .1
                .iter()
                .find(|p| p.id == guest)
                .unwrap()
                .hand_raised
        );

        assert_eq!(
            s.set_speaking(id, &guest, true).unwrap(),
            Some(RoomEvent::Speaking {
                room_id: id.to_string(),
                participant: guest.clone(),
                speaking: true,
            })
        );
        assert_eq!(s.set_speaking(id, &guest, true).unwrap(), None);

        // An unknown participant is a clean no-op, not an error.
        let ghost = ParticipantId::new("ghost");
        assert_eq!(s.set_hand(id, &ghost, true).unwrap(), None);
        assert_eq!(s.set_speaking(id, &ghost, true).unwrap(), None);

        // A host mute forces `speaking` down, and a later claim is refused.
        s.mute(id, &room.token, &guest).unwrap();
        let g = s
            .roster(id)
            .unwrap()
            .1
            .into_iter()
            .find(|p| p.id == guest)
            .unwrap();
        assert!(g.media.mic_muted);
        assert!(!g.speaking, "a muted mic is not speaking");
        assert_eq!(s.set_speaking(id, &guest, true).unwrap(), None);
    }

    #[test]
    fn chat_is_stored_and_ring_bounded() {
        let (s, room, guest, _guest_token) = room_with_party();
        let id = room.room_id.as_str();
        assert!(s.chat_history(id).unwrap().is_empty());

        match s.chat_send(id, &guest, "hello".to_string(), t(10)).unwrap() {
            RoomEvent::Chat { line, .. } => {
                assert_eq!(line.sender_id, guest);
                assert_eq!(line.sender_name.as_str(), "guest");
                assert_eq!(line.text, "hello");
                assert_eq!(line.sent_at_ms, 1_700_000_010_000);
                assert_eq!(line.msg_id, "m1");
            }
            other => panic!("wrong event: {other:?}"),
        }
        assert_eq!(s.chat_history(id).unwrap().len(), 1);

        // A sender with no seat cannot post: there is nobody to post as.
        let ghost = ParticipantId::new("ghost");
        assert!(matches!(
            s.chat_send(id, &ghost, "nope".to_string(), t(11)),
            Err(RoomServiceError::Domain(RoomError::NotJoined))
        ));
        assert_eq!(s.chat_history(id).unwrap().len(), 1);

        // The ring is bounded: the oldest lines fall off as newer ones land.
        for i in 0..(CHAT_CAP + 5) {
            s.chat_send(id, &guest, format!("m{i}"), t(100 + i as u64))
                .unwrap();
        }
        let history = s.chat_history(id).unwrap();
        assert_eq!(history.len(), CHAT_CAP);
        assert_eq!(history.last().unwrap().text, format!("m{}", CHAT_CAP + 4));
    }

    #[test]
    fn chat_and_participant_state_survive_a_restart() {
        let (store, path) = temp_store("chat");
        let svc1 = RoomService::with_store(Arc::new(store)).unwrap();
        let room = create(
            &svc1,
            Some("host"),
            None,
            &limits(10, 10),
            MuteMode::Strict,
            0,
        );
        let id = room.room_id.as_str().to_string();
        let (guest, _guest_token) = join(&svc1, &id, "guest", None, 1);
        svc1.set_hand(&id, &guest, true).unwrap();
        svc1.set_speaking(&id, &guest, true).unwrap();
        svc1.chat_send(&id, &guest, "before".to_string(), t(2))
            .unwrap();
        drop(svc1);

        let svc2 = RoomService::with_store(Arc::new(JsonRoomStore::new(&path))).unwrap();
        let g = svc2
            .roster(&id)
            .unwrap()
            .1
            .into_iter()
            .find(|p| p.id == guest)
            .unwrap();
        assert!(g.hand_raised && g.speaking);
        let history = svc2.chat_history(&id).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].text, "before");
        assert_eq!(history[0].sender_id, guest);
        // The next line continues the sequence rather than reusing m1.
        let line = match svc2
            .chat_send(&id, &guest, "after".to_string(), t(3))
            .unwrap()
        {
            RoomEvent::Chat { line, .. } => line,
            other => panic!("wrong event: {other:?}"),
        };
        assert_ne!(line.msg_id, "m1");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_room_id_is_whatever_the_host_typed() {
        // IDs are not minted any more (ADR-0019): the service stores the
        // parsed ID it is handed, so two rooms can share a shape and only the
        // text matters. Validity is the domain's policy, at the adapter.
        let s = svc();
        let room = create_id(
            &s,
            "Phòng-Họp-2026!",
            None,
            None,
            &limits(10, 10),
            MuteMode::Strict,
            0,
        );
        assert_eq!(room.room_id.as_str(), "Phòng-Họp-2026!");
        assert_eq!(s.roster("Phòng-Họp-2026!").unwrap().1.len(), 1);
        assert!(!s.room_exists("Phòng-Họp"));
    }

    // -- the clock -----------------------------------------------------------

    #[test]
    fn the_clock_warns_once_then_ends_the_room() {
        let s = svc();
        let room = create(
            &s,
            Some("host"),
            None,
            &timed(10, 30 * 3600),
            MuteMode::Strict,
            0,
        );
        let id = room.room_id.as_str();

        let warn = Duration::from_secs(600);
        // 29h50m = 10 minutes left: inside the window, one warning.
        let events = s.tick(t(29 * 3600 + 50 * 60), warn);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            RoomEvent::ExpiryWarning { seconds_left, .. } if *seconds_left <= 600
        ));
        // Another tick in the window: no repeat.
        assert!(s.tick(t(29 * 3600 + 51 * 60), warn).is_empty());
        // Deadline: expired, once.
        let events = s.tick(t(30 * 3600), warn);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            RoomEvent::Ended {
                reason: EndReason::Expired,
                ..
            }
        ));
        assert_eq!(s.roster(id).unwrap().0, RoomState::Ended);
        assert!(s.tick(t(30 * 3600 + 60), warn).is_empty());
        // And nobody can join after the fact.
        assert!(matches!(
            s.issue(
                id,
                DisplayName::new("late").unwrap(),
                None,
                None,
                t(30 * 3600 + 120)
            ),
            Err(RoomServiceError::Domain(RoomError::RoomEnded))
        ));
    }

    #[test]
    fn a_thirty_hour_room_is_alive_one_second_before_and_expired_at_the_deadline() {
        // The shipped free plan's duration (108000 s), at second precision:
        // alive at 29h59m59s, ended Expired at exactly 30h00m00s, and the
        // expiry warning emitted exactly once, before the end.
        let s = svc();
        let room = create(
            &s,
            Some("host"),
            None,
            &timed(10, 108_000),
            MuteMode::Strict,
            0,
        );
        let id = room.room_id.as_str();
        let warn = Duration::from_secs(600);
        let mut warnings = 0u64;

        // 29h50m00s: 600 s left, inside the warning window — the one warning.
        let events = s.tick(t(29 * 3600 + 50 * 60), warn);
        for event in &events {
            if matches!(event, RoomEvent::ExpiryWarning { .. }) {
                warnings += 1;
            }
        }
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            RoomEvent::ExpiryWarning { seconds_left, .. } if *seconds_left == 600
        ));

        // 29h59m59s: one second left. Still active, and no second warning.
        let events = s.tick(t(29 * 3600 + 59 * 60 + 59), warn);
        for event in &events {
            if matches!(event, RoomEvent::ExpiryWarning { .. }) {
                warnings += 1;
            }
        }
        assert!(
            events.is_empty(),
            "an early end or a second warning at 29h59m59s: {events:?}"
        );
        assert_eq!(s.roster(id).unwrap().0, RoomState::Active);

        // 30h00m00s exactly: the deadline. Expired, once.
        let events = s.tick(t(30 * 3600), warn);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            RoomEvent::Ended {
                reason: EndReason::Expired,
                ..
            }
        ));
        assert_eq!(s.roster(id).unwrap().0, RoomState::Ended);
        assert_eq!(warnings, 1, "the warning was not emitted exactly once");

        // And it stays ended: no further warning or end after the deadline.
        assert!(s.tick(t(30 * 3600 + 1), warn).is_empty());
    }

    #[test]
    fn a_plan_without_a_duration_is_never_warned_or_ended() {
        let s = svc();
        let room = create(&s, Some("h"), None, &limits(10, 10), MuteMode::Strict, 0);
        assert!(
            s.tick(t(10 * 365 * 24 * 3600), Duration::from_secs(600))
                .is_empty()
        );
        assert_eq!(
            s.roster(room.room_id.as_str()).unwrap().0,
            RoomState::Active
        );
    }

    // -- persistence and restart recovery ------------------------------------

    fn temp_store(name: &str) -> (JsonRoomStore, PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "openroom-rooms-{name}-{}-{}.json",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        (JsonRoomStore::new(&path), path)
    }

    #[test]
    fn a_restart_keeps_members_roles_lock_and_deadline() {
        let (store, path) = temp_store("restart");
        let svc1 = RoomService::with_store(Arc::new(store)).unwrap();
        let room = create(
            &svc1,
            Some("host"),
            None,
            &timed(10, 3600),
            MuteMode::Strict,
            0,
        );
        let id = room.room_id.as_str().to_string();
        let (guest, guest_token) = join(&svc1, &id, "guest", None, 1);
        svc1.set_co_host(&id, &room.token, &guest, true).unwrap();
        svc1.set_locked(&id, &room.token, true).unwrap();
        drop(svc1);

        let svc2 = RoomService::with_store(Arc::new(JsonRoomStore::new(&path))).unwrap();
        let (state, roster) = svc2.roster(&id).unwrap();
        assert_eq!(state, RoomState::Active);
        assert_eq!(roster.len(), 2);
        assert_eq!(
            roster.iter().find(|p| p.id == guest).unwrap().role,
            Role::CoHost
        );
        let (deadline, locked, _) = svc2.schedule(&id).unwrap();
        assert_eq!(deadline, Some(t(3600)), "deadline anchored to creation");
        assert!(locked);
        // The lock survives: a stranger is still refused.
        assert!(matches!(
            svc2.issue(
                &id,
                DisplayName::new("stranger").unwrap(),
                None,
                None,
                t(10)
            ),
            Err(RoomServiceError::Domain(RoomError::Locked))
        ));
        // The guest's credential still resolves to the restored seat: the
        // digest survived, which is the whole reason it is what we store.
        assert_eq!(svc2.participant_of(&id, &guest_token), Some(guest));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn the_mute_mode_survives_a_restart_and_legacy_stores_keep_strict() {
        let (store, path) = temp_store("mutemode");
        let svc1 = RoomService::with_store(Arc::new(store)).unwrap();
        let room = create(
            &svc1,
            Some("host"),
            None,
            &timed(10, 3600),
            MuteMode::Allow,
            0,
        );
        drop(svc1);
        let svc2 = RoomService::with_store(Arc::new(JsonRoomStore::new(&path))).unwrap();
        assert_eq!(svc2.mute_mode(room.room_id.as_str()), Some(MuteMode::Allow));
        let _ = std::fs::remove_file(path);

        // A store written before the field existed keeps the rule it ran under
        // (strict). It is a migration rule, not the product default: new rooms
        // default to allow (ADR-0018).
        let (_store, path) = temp_store("legacy-mute");
        std::fs::write(
            &path,
            serde_json::json!({
                "rooms": [{
                    "id": "r", "host": "pid-host", "host_token": "aa".repeat(32),
                    "passcode_phc": null,
                    "participants": [
                        {"id":"pid-host","token":"aa".repeat(32),"name":"a","role":"host","mic_muted":false,"camera_off":false,"joined_at_ms":0}
                    ],
                    "state": "active", "created_at_ms": 0, "deadline_ms": null,
                    "cap": 100, "locked": false, "ended_by": null
                }]
            })
            .to_string(),
        )
        .unwrap();
        let svc = RoomService::with_store(Arc::new(JsonRoomStore::new(&path))).unwrap();
        assert_eq!(svc.mute_mode("r"), Some(MuteMode::Strict));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_room_that_ran_out_while_the_server_was_down_is_ended_on_the_first_tick() {
        let (store, path) = temp_store("overdue");
        let svc1 = RoomService::with_store(Arc::new(store)).unwrap();
        let room = create(
            &svc1,
            Some("host"),
            None,
            &timed(10, 30 * 3600),
            MuteMode::Strict,
            0,
        );
        drop(svc1);

        // "Restart" 31 hours later.
        let svc2 = RoomService::with_store(Arc::new(JsonRoomStore::new(&path))).unwrap();
        assert_eq!(
            svc2.roster(room.room_id.as_str()).unwrap().0,
            RoomState::Active,
            "restored as recorded"
        );
        let events = svc2.tick(t(31 * 3600), Duration::from_secs(600));
        assert!(matches!(
            events.as_slice(),
            [RoomEvent::Ended {
                reason: EndReason::Expired,
                ..
            }]
        ));
        assert_eq!(
            svc2.roster(room.room_id.as_str()).unwrap().0,
            RoomState::Ended
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_corrupt_or_inconsistent_store_is_refused_not_trusted() {
        let (_store, path) = temp_store("corrupt");
        std::fs::write(&path, "{not json").unwrap();
        assert!(matches!(
            RoomService::with_store(Arc::new(JsonRoomStore::new(&path))),
            Err(RoomServiceError::Store(_))
        ));

        let seat = |id: &str, token: &str, role: &str| {
            serde_json::json!({
                "id": id, "token": token, "name": id, "role": role,
                "mic_muted": false, "camera_off": false, "joined_at_ms": 0
            })
        };

        // Two seated hosts: refused.
        std::fs::write(
            &path,
            serde_json::json!({
                "rooms": [{
                    "id": "r", "host": "a", "host_token": "aa".repeat(32),
                    "passcode_phc": null,
                    "participants": [
                        seat("a", &"aa".repeat(32), "host"),
                        seat("b", &"bb".repeat(32), "host"),
                    ],
                    "state": "active", "created_at_ms": 0, "deadline_ms": null,
                    "cap": 100, "locked": false, "ended_by": null
                }]
            })
            .to_string(),
        )
        .unwrap();
        assert!(matches!(
            RoomService::with_store(Arc::new(JsonRoomStore::new(&path))),
            Err(RoomServiceError::Store(e)) if e.contains("2 hosts")
        ));

        // Two seats under one public id: refused — a moderation target would
        // be ambiguous.
        std::fs::write(
            &path,
            serde_json::json!({
                "rooms": [{
                    "id": "r", "host": "a", "host_token": "aa".repeat(32),
                    "passcode_phc": null,
                    "participants": [
                        seat("a", &"aa".repeat(32), "host"),
                        seat("a", &"bb".repeat(32), "guest"),
                    ],
                    "state": "active", "created_at_ms": 0, "deadline_ms": null,
                    "cap": 100, "locked": false, "ended_by": null
                }]
            })
            .to_string(),
        )
        .unwrap();
        assert!(matches!(
            RoomService::with_store(Arc::new(JsonRoomStore::new(&path))),
            Err(RoomServiceError::Store(e)) if e.contains("two seats with id")
        ));

        // Two seats under one credential digest: refused.
        std::fs::write(
            &path,
            serde_json::json!({
                "rooms": [{
                    "id": "r", "host": "a", "host_token": "aa".repeat(32),
                    "passcode_phc": null,
                    "participants": [
                        seat("a", &"aa".repeat(32), "host"),
                        seat("b", &"aa".repeat(32), "guest"),
                    ],
                    "state": "active", "created_at_ms": 0, "deadline_ms": null,
                    "cap": 100, "locked": false, "ended_by": null
                }]
            })
            .to_string(),
        )
        .unwrap();
        assert!(matches!(
            RoomService::with_store(Arc::new(JsonRoomStore::new(&path))),
            Err(RoomServiceError::Store(e)) if e.contains("share a credential")
        ));

        // Capacity zero: refused — no room can seat nobody by design.
        std::fs::write(
            &path,
            serde_json::json!({
                "rooms": [{
                    "id": "r", "host": "a", "host_token": "aa".repeat(32),
                    "passcode_phc": null,
                    "participants": [],
                    "state": "active", "created_at_ms": 0, "deadline_ms": null,
                    "cap": 0, "locked": false, "ended_by": null
                }]
            })
            .to_string(),
        )
        .unwrap();
        assert!(matches!(
            RoomService::with_store(Arc::new(JsonRoomStore::new(&path))),
            Err(RoomServiceError::Store(e)) if e.contains("capacity 0")
        ));
        let _ = std::fs::remove_file(path);
    }

    // -- moderation at the service boundary ---------------------------------

    fn room_with_party() -> (RoomService, RoomCreation, ParticipantId, ParticipantToken) {
        let s = svc();
        let room = create(&s, Some("host"), None, &limits(10, 10), MuteMode::Strict, 0);
        let (guest, guest_token) = join(&s, room.room_id.as_str(), "guest", None, 1);
        (s, room, guest, guest_token)
    }

    #[test]
    fn moderation_permissions_survive_the_service_boundary() {
        let (s, room, guest, guest_token) = room_with_party();
        let id = room.room_id.as_str();
        // Guest trying to lock: refused by the domain, surfaced unchanged.
        assert!(matches!(
            s.set_locked(id, &guest_token, true),
            Err(RoomServiceError::Domain(RoomError::NotPermitted {
                action: "lock"
            }))
        ));
        // Host locking: allowed, event describes the new state.
        assert_eq!(
            s.set_locked(id, &room.token, true).unwrap(),
            RoomEvent::Locked {
                room_id: id.to_string(),
                locked: true
            }
        );
        // Unknown room: named as such, not as a permission failure.
        assert_eq!(
            s.set_locked("no-such-room", &room.token, true),
            Err(RoomServiceError::NoSuchRoom)
        );
        // Removing a non-member is distinguishable from an unauthorised try.
        assert!(matches!(
            s.remove(id, &room.token, &ParticipantId::new("ghost")),
            Err(RoomServiceError::Domain(RoomError::NoSuchParticipant))
        ));
        // And a credential with no seat has no role to act with.
        let stranger = ParticipantToken::new("0".repeat(32)).unwrap();
        assert!(matches!(
            s.mute(id, &stranger, &guest),
            Err(RoomServiceError::Domain(RoomError::NotJoined))
        ));
    }

    #[test]
    fn mute_remove_transfer_and_co_host_produce_events() {
        let (s, room, guest, guest_token) = room_with_party();
        let id = room.room_id.as_str();
        assert_eq!(
            s.mute(id, &room.token, &guest).unwrap(),
            RoomEvent::Muted {
                room_id: id.to_string(),
                participant: guest.clone()
            }
        );
        // The release is a moderation action too, and its event names the same
        // participant with the opposite meaning (ADR-0018).
        assert_eq!(
            s.release(id, &room.token, &guest).unwrap(),
            RoomEvent::Released {
                room_id: id.to_string(),
                participant: guest.clone()
            }
        );
        assert_eq!(
            s.set_co_host(id, &room.token, &guest, true).unwrap(),
            RoomEvent::CoHostChanged {
                room_id: id.to_string(),
                participant: guest.clone(),
                co_host: true
            }
        );
        assert_eq!(
            s.transfer_host(id, &room.token, &guest).unwrap(),
            RoomEvent::HostChanged {
                room_id: id.to_string(),
                host: guest.clone()
            }
        );
        // The new host may remove the old one (now a co-host); the event says
        // who left, and the roster agrees.
        assert_eq!(
            s.remove(id, &guest_token, &room.participant_id).unwrap(),
            RoomEvent::Removed {
                room_id: id.to_string(),
                participant: room.participant_id.clone(),
                was_presenter: false,
            }
        );
        assert_eq!(s.roster(id).unwrap().1.len(), 1);
    }

    // -- screen share -------------------------------------------------

    #[test]
    fn starting_stopping_and_restricting_a_share_produce_events() {
        let (s, room, guest, guest_token) = room_with_party();
        let id = room.room_id.as_str().to_string();

        assert_eq!(
            s.start_share(&id, &guest_token).unwrap(),
            RoomEvent::ShareStarted {
                room_id: id.clone(),
                participant: guest.clone(),
                changed: true,
            }
        );
        assert_eq!(
            s.share_state(&id),
            Some((SharePolicy::All, Some(guest.clone())))
        );

        assert_eq!(
            s.set_share_policy(&id, &room.token, SharePolicy::HostOnly)
                .unwrap(),
            RoomEvent::SharePolicyChanged {
                room_id: id.clone(),
                policy: SharePolicy::HostOnly,
            }
        );

        assert_eq!(
            s.stop_share(&id, &guest_token, &guest).unwrap(),
            RoomEvent::ShareStopped {
                room_id: id.clone(),
                participant: guest.clone(),
            }
        );
        assert_eq!(s.share_state(&id), Some((SharePolicy::HostOnly, None)));
    }

    #[test]
    fn a_stage_change_is_reported_only_when_it_happens() {
        let (s, room, _guest, guest_token) = room_with_party();
        let id = room.room_id.as_str().to_string();

        // The first claim moves the Stage; the retry does not.
        assert!(matches!(
            s.start_share(&id, &guest_token).unwrap(),
            RoomEvent::ShareStarted { changed: true, .. }
        ));
        assert!(matches!(
            s.start_share(&id, &guest_token).unwrap(),
            RoomEvent::ShareStarted { changed: false, .. }
        ));

        // The presenter leaving says so in the leave event itself — the flag a
        // caller's fan-out reads, rather than a second lock that could race.
        match s.leave(&id, &guest_token, t(2)).unwrap() {
            RoomEvent::Left { was_presenter, .. } => assert!(was_presenter),
            other => panic!("wrong event: {other:?}"),
        }

        // A seat leaving without the Stage is not a stage change.
        let (_guest2, guest2_token) = join(&s, &id, "guest2", None, 3);
        match s.leave(&id, &guest2_token, t(4)).unwrap() {
            RoomEvent::Left { was_presenter, .. } => assert!(!was_presenter),
            other => panic!("wrong event: {other:?}"),
        }

        // The same flag rides the removal event.
        let (guest3, guest3_token) = join(&s, &id, "guest3", None, 5);
        s.start_share(&id, &guest3_token).unwrap();
        match s.remove(&id, &room.token, &guest3).unwrap() {
            RoomEvent::Removed { was_presenter, .. } => assert!(was_presenter),
            other => panic!("wrong event: {other:?}"),
        }
        let (guest4, _guest4_token) = join(&s, &id, "guest4", None, 6);
        match s.remove(&id, &room.token, &guest4).unwrap() {
            RoomEvent::Removed { was_presenter, .. } => assert!(!was_presenter),
            other => panic!("wrong event: {other:?}"),
        }
    }

    #[test]
    fn a_second_presenter_is_refused_with_the_holders_name() {
        let (s, room, _guest, guest_token) = room_with_party();
        let id = room.room_id.as_str();
        // The host shares; the guest may not preempt them.
        s.start_share(id, &room.token).unwrap();
        let err = s.start_share(id, &guest_token).unwrap_err();
        assert!(
            matches!(
                err,
                RoomServiceError::Domain(RoomError::PresenterBusy { ref name }) if name == "host"
            ),
            "{err:?}"
        );
    }

    #[test]
    fn a_guest_cannot_change_policy_or_stop_another_presenter() {
        let (s, room, _guest, guest_token) = room_with_party();
        let id = room.room_id.as_str();
        assert!(matches!(
            s.set_share_policy(id, &guest_token, SharePolicy::HostOnly),
            Err(RoomServiceError::Domain(RoomError::NotPermitted {
                action: "change share policy"
            }))
        ));
        // The host is presenting; the guest may not stop the host.
        s.start_share(id, &room.token).unwrap();
        assert!(matches!(
            s.stop_share(id, &guest_token, &room.participant_id),
            Err(RoomServiceError::Domain(RoomError::NotPermitted {
                action: "stop screen share"
            }))
        ));
    }

    #[test]
    fn share_policy_and_presenter_survive_a_restart() {
        let (store, path) = temp_store("share");
        let svc1 = RoomService::with_store(Arc::new(store)).unwrap();
        let room = create(
            &svc1,
            Some("host"),
            None,
            &limits(10, 10),
            MuteMode::Strict,
            0,
        );
        let id = room.room_id.as_str().to_string();
        let (_guest, guest_token) = join(&svc1, &id, "guest", None, 1);
        // Host shares, then narrows the room.
        svc1.start_share(&id, &room.token).unwrap();
        svc1.set_share_policy(&id, &room.token, SharePolicy::HostOnly)
            .unwrap();
        drop(svc1);

        let svc2 = RoomService::with_store(Arc::new(JsonRoomStore::new(&path))).unwrap();
        assert_eq!(
            svc2.share_state(&id),
            Some((SharePolicy::HostOnly, Some(room.participant_id.clone())))
        );
        // The guest is still blocked by the reloaded policy.
        assert!(matches!(
            svc2.start_share(&id, &guest_token),
            Err(RoomServiceError::Domain(RoomError::NotPermitted {
                action: "share screen"
            }))
        ));
        let _ = std::fs::remove_file(path);
    }
}
