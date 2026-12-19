//! Rooms: membership, admission, lifecycle, moderation and the duration rule.
//!
//! The room is the domain's meeting. Its rules are the ones every adapter
//! would otherwise re-invent differently: a room's capacity and deadline are
//! both fixed at creation from the *creator's* plan, a passcode (when set) is
//! checked against an argon2 hash by openroom-app (the domain marks the check
//! done), membership is per human, the room ends once and only once, and every
//! moderation action is answered here — an adapter that forgot to check a role
//! cannot grant one.
//!
//! Two decisions worth stating, because they are policy and not mechanics:
//!
//! * **The deadline and the capacity are fixed at creation** from the
//!   *creator's* plan and never recomputed. A joiner's own plan has no say in
//!   either: `join` does not even receive limits, so no call site can leak
//!   them in (ADR-0015). A plan change mid-meeting must not retroactively
//!   extend, truncate or re-seat a meeting that people are in. `None` means
//!   the plan sets no server-side time cap. The host-mute policy is fixed the
//!   same way (ADR-0018): what a host mute means cannot change under the
//!   people who are already under it.
//! * **Host transfer demotes the previous host to co-host**, so the meeting
//!   always has exactly one host and the person who just handed over keeps the
//!   controls they had a second ago.

use std::collections::VecDeque;
use std::time::{Duration, SystemTime};

use unicode_normalization::UnicodeNormalization;

use crate::entitle::Limits;
use crate::participant::{ParticipantId, TokenHash};
use crate::user::{DisplayName, PasswordHash, UserId};

#[derive(Clone, Debug)]
pub struct RoomId(pub String);

impl RoomId {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Parse a room ID a person typed, under a deployment's policy.
    ///
    /// The ID is NFC-normalised first and compared exactly afterwards: two
    /// spellings that render the same but normalise differently ("e" + U+0301
    /// vs U+00E9) are one ID, and the stored form is the normalised one. This
    /// has to happen here rather than in an adapter, because "the same ID"
    /// is an identity rule — an adapter that forgot to normalise would create
    /// a second room with the same-looking ID.
    ///
    /// What is allowed: anything printable — letters, digits, symbols,
    /// punctuation, any script. An ID is a name a person chose and will read
    /// out loud, and it no longer has to survive unescaped in a URL: the
    /// invite link percent-encodes it and joining posts a body. What is
    /// refused is what cannot be read or compared honestly: whitespace,
    /// control characters, bidi controls, and invisible format characters
    /// (Unicode Cf) that let two different IDs render identically.
    pub fn parse(raw: &str, policy: &RoomIdPolicy) -> Result<Self, InvalidRoomId> {
        let normalized: String = raw.nfc().collect();
        let chars: Vec<char> = normalized.chars().collect();
        if chars.is_empty() {
            return Err(InvalidRoomId::Empty);
        }
        if chars.len() < policy.min_len {
            return Err(InvalidRoomId::TooShort {
                min: policy.min_len,
            });
        }
        if chars.len() > policy.max_len {
            return Err(InvalidRoomId::TooLong {
                max: policy.max_len,
            });
        }
        let mut has_letter = false;
        let mut has_digit = false;
        let mut has_other = false;
        for c in &chars {
            if is_bidi_control(*c) {
                // Before anything else: an invisible override lets one ID
                // display as another ID entirely.
                return Err(InvalidRoomId::BidiControl);
            }
            if c.is_whitespace() || c.is_control() || is_format_char(*c) {
                return Err(InvalidRoomId::BadCharacter(*c));
            }
            if c.is_alphabetic() {
                has_letter = true;
            } else if c.is_numeric() {
                has_digit = true;
            } else {
                has_other = true;
            }
        }
        if policy.require_all_classes && !(has_letter && has_digit && has_other) {
            return Err(InvalidRoomId::NeedsAllClasses);
        }
        Ok(Self(normalized))
    }
}

/// Unicode bidi controls: embeddings, overrides, isolates and the marks. An ID
/// is displayed to someone deciding whether to share it; invisible direction
/// controls let one ID paint itself as another.
///
/// Shared with `DisplayName` (both are identity rules), hence `pub(crate)`.
pub(crate) fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Unicode general category Cf: formatting characters with no width — zero
/// width space, zero width joiner and non-joiner, BOM, soft hyphen, the tag
/// characters. They are neither whitespace nor control characters, so the
/// checks above miss them, and they let two different IDs display the same.
pub(crate) fn is_format_char(c: char) -> bool {
    use unicode_general_category::{GeneralCategory, get_general_category};
    get_general_category(c) == GeneralCategory::Format
}

/// A deployment's room-ID policy. Lengths are characters after
/// normalisation, not bytes: a 4-character ID in Vietnamese is still 4.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomIdPolicy {
    pub min_len: usize,
    pub max_len: usize,
    /// Require at least one letter, one digit and one special character.
    pub require_all_classes: bool,
}

impl Default for RoomIdPolicy {
    fn default() -> Self {
        Self {
            min_len: 4,
            max_len: 64,
            require_all_classes: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InvalidRoomId {
    Empty,
    TooShort { min: usize },
    TooLong { max: usize },
    BadCharacter(char),
    BidiControl,
    NeedsAllClasses,
}

impl std::fmt::Display for InvalidRoomId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("room ID must not be empty"),
            Self::TooShort { min } => write!(f, "room ID must be at least {min} characters"),
            Self::TooLong { max } => write!(f, "room ID must be at most {max} characters"),
            Self::BadCharacter(c) => write!(
                f,
                "room ID must not contain {c:?}: no spaces, control characters or invisible format characters"
            ),
            Self::BidiControl => f.write_str("room ID must not contain bidi control characters"),
            Self::NeedsAllClasses => f.write_str(
                "room ID must contain at least one letter, one digit and one special character",
            ),
        }
    }
}

impl std::error::Error for InvalidRoomId {}

/// How many chat lines a room keeps. Bounded on purpose: chat is fanned out to
/// everyone and replayed to every joiner, so an unbounded history would be an
/// unbounded broadcast and an unbounded store. 200 lines is enough that a late
/// joiner sees the conversation they missed and small enough to send in one
/// frame.
pub const CHAT_CAP: usize = 200;

/// One chat message as the room stores it: a server-assigned id, the author's
/// public id and display name, a server timestamp, and the body.
///
/// The author fields are filled by the room from the seat that posted, never
/// from anything in the frame, so a client cannot post as someone else.
/// `sent_at_ms` is milliseconds since the Unix epoch, from the server clock.
/// The wire shape lives in `openroom-proto`; the domain keeps its own so it stays
/// transport-free.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatLine {
    pub msg_id: String,
    pub sender_id: ParticipantId,
    pub sender_name: DisplayName,
    pub sent_at_ms: u64,
    pub text: String,
}

/// A person inside a room.
///
/// Membership is keyed by the *digest* of the credential the person holds
/// ([`Participant::token`]), never by the public id: the id is what everyone
/// sees, the digest is what proves the seat is yours. See
/// [`crate::participant`] for why those are two different values.
#[derive(Clone, Debug)]
pub struct Participant {
    /// The public label: in rosters, in events, and the target a moderator
    /// names. Knowing it grants nothing.
    pub id: ParticipantId,
    /// SHA-256 of the bearer token. This is what the room remembers across a
    /// restart; the token itself is never stored.
    pub token: TokenHash,
    pub name: DisplayName,
    pub role: Role,
    /// Media *presence* state — what the roster shows. The media plane
    /// (openroom-media) owns the actual tracks; this is what participants see
    /// about each other and what the UI renders.
    pub media: MediaState,
    /// A host forced this participant's mic down. Their own media-state
    /// updates cannot clear it (a client that ignores the mute message must
    /// not be able to talk its way out either); only leaving the room or the
    /// host releasing it ([`Room::release`]) resets it. What actually
    /// silences the audio is the media-plane gate this flag drives.
    pub host_muted: bool,
    /// The participant raised their hand (a request to speak). Presence state,
    /// like `media`: the server owns it and the roster shows it.
    pub hand_raised: bool,
    /// The participant's mic is producing speech right now, as their own client
    /// last reported it. Never true while `media.mic_muted` — a muted mic is
    /// silent, so [`Room::set_speaking`] forces it down and
    /// [`Room::set_media_state`] / [`Room::mute`] clear it.
    pub speaking: bool,
    pub joined_at: SystemTime,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    /// Exactly one per room. May do everything a co-host may, plus end the
    /// meeting, transfer host and appoint co-hosts.
    Host,
    /// Appointed by the host. May moderate guests (mute, remove, lock), not
    /// the host or another co-host.
    CoHost,
    Guest,
}

impl Role {
    pub fn is_host(self) -> bool {
        self == Self::Host
    }

    /// Roles that may moderate someone else at all. The matrix of *whom* they
    /// may moderate is in [`Room::may_moderate`].
    pub fn may_moderate(self) -> bool {
        matches!(self, Self::Host | Self::CoHost)
    }

    /// The wire label (the roster JSON the browser already consumes).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::CoHost => "cohost",
            Self::Guest => "guest",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct MediaState {
    pub mic_muted: bool,
    pub camera_off: bool,
}

/// What a host mute means for the muted participant's own mic button.
///
/// `Allow` is the default (the usual meeting-app behaviour): the host's mute
/// reports the mic down and gates the audio, but the participant may take
/// their mic back, and their unmute clears the host-mute flag. `Strict` is
/// the opt-in enforcement rule: the mute holds until the participant leaves
/// or the host's action is undone, and the participant's own `media_state`
/// update cannot clear it (ADR-0018). Fixed at creation like the cap, so a
/// policy change on the server cannot flip the meaning of a mute mid-meeting.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum MuteMode {
    #[default]
    Allow,
    Strict,
}

impl MuteMode {
    /// The wire label (persisted and sent to clients).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Allow => "allow",
        }
    }
}

/// Who may start a screen share in a room.
///
/// `All` is the product default and ships that way: every participant may
/// share, one at a time. A host or co-host may narrow the room to `HostOnly`
/// and reopen it again; unlike [`MuteMode`] this is *not* fixed at creation,
/// because narrowing sharing is a live moderation action rather than a
/// property of the meeting's identity. Narrowing does not evict a share that
/// is already in progress — the host stops that explicitly, so the presenter
/// is never silently cut off by a policy change.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SharePolicy {
    #[default]
    All,
    HostOnly,
}

impl SharePolicy {
    /// The wire label (persisted and sent to clients).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::HostOnly => "host_only",
        }
    }

    /// Parse a persisted or wire label. `None` for anything else, so a store
    /// hand-edited to a typo is refused at the boundary rather than guessed.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "all" => Some(Self::All),
            "host_only" => Some(Self::HostOnly),
            _ => None,
        }
    }
}

/// Set by openroom-app when the passcode has been verified against the room's
/// argon2 hash. The domain itself never sees plaintext passcodes.
#[derive(Clone, Debug)]
pub struct PasscodeVerified;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RoomState {
    Active,
    Ended,
}

/// Why a room stopped. `Host` is deliberate, `Expired` is the server's
/// deadline rule, `Idle` is the server releasing an ID nobody is using;
/// keeping them apart is what lets a client tell "the host ended it" from
/// "the plan's time ran out" from "everyone left for too long".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EndReason {
    Host,
    Expired,
    Idle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoomError {
    AlreadyJoined,
    NotJoined,
    RoomFull {
        cap: u32,
    },
    RoomEnded,
    /// The room is locked and this user may not enter it.
    Locked,
    /// The passcode check was required and did not pass (openroom-app reports the
    /// specifics; the domain refuses admission).
    Refused,
    /// `action` names the attempted operation so an adapter can log or map it
    /// without guessing which rule refused.
    NotPermitted {
        action: &'static str,
    },
    /// The target of a moderation action is not in this room.
    NoSuchParticipant,
    /// Two different credentials claim the same public id. The server mints
    /// ids, so this is an invariant guard rather than a path a client can
    /// reach; it refuses instead of quietly listing one id twice.
    IdentityInUse,
    /// This user was removed from the room by the host and may not return
    /// unless the host allows it back (ADR-0017).
    Removed,
    /// Someone is already presenting their screen and the room holds one
    /// presenter at a time ( Sequence §6.10). The server refuses cleanly
    /// rather than preempting; `name` is the current presenter's display name so
    /// the message can say who. Carried as a string so the domain stays
    /// transport-free.
    PresenterBusy {
        name: String,
    },
}

impl std::fmt::Display for RoomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyJoined => f.write_str("already in the room"),
            Self::NotJoined => f.write_str("not in the room"),
            Self::RoomFull { cap } => write!(f, "room is full (capacity {cap})"),
            Self::RoomEnded => f.write_str("room has ended"),
            Self::Locked => f.write_str("room is locked"),
            Self::Refused => f.write_str("admission refused"),
            Self::NotPermitted { action } => write!(f, "not permitted: {action}"),
            Self::NoSuchParticipant => f.write_str("no such participant"),
            Self::IdentityInUse => f.write_str("participant id is already seated"),
            Self::Removed => f.write_str("removed from this room by the host"),
            Self::PresenterBusy { name } => write!(f, "{name} is already sharing screen"),
        }
    }
}

impl std::error::Error for RoomError {}

/// One removal (ADR-0017): the public id is what the host names when allowing
/// the person back, the digest is what re-entry is refused by. Both are kept
/// because the seat is gone by the time anyone asks — the digest cannot be
/// looked up from the id any more.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removal {
    pub id: ParticipantId,
    pub token: TokenHash,
}

#[derive(Debug)]
pub struct Room {
    id: RoomId,
    /// The host's public id — the label the roster and the events carry.
    host: ParticipantId,
    /// The host's credential digest. The Host *role* is decided by this and
    /// nothing else; `host` is broadcast to every member and must not.
    host_token: TokenHash,
    /// Argon2 PHC hash of the join passcode, `None` = open room.
    passcode: Option<PasswordHash>,
    participants: Vec<Participant>,
    state: RoomState,
    /// When the room was created — the anchor for the duration rule.
    created_at: SystemTime,
    /// Fixed at creation from the creator's plan (see the module comment).
    deadline: Option<SystemTime>,
    /// Fixed at creation from the creator's plan (ADR-0015). The seat count
    /// the meeting was opened with; joiners' plans never touch it.
    cap: u32,
    /// What a host mute means here, fixed at creation (ADR-0018).
    mute_mode: MuteMode,
    /// Locked rooms refuse new joins; the host may always re-enter.
    locked: bool,
    /// Members the host removed (ADR-0017): refused re-entry until the host
    /// allows them back. Dies with the room; not a ban on the account.
    removed: Vec<Removal>,
    /// The account that created the room, when there was one (accounts mode).
    /// The live-room quota is per creator, so it is room state that must
    /// survive a restart — but it is *not* the host's identity, which is the
    /// credential.
    created_by: Option<UserId>,
    ended_by: Option<EndReason>,
    /// When the last seat left, or `None` while someone is seated. This is what
    /// the service's idle rule reads before it releases an abandoned ID.
    empty_since: Option<SystemTime>,
    /// Who may start a screen share. Live moderation state, unlike the
    /// creation-time `mute_mode`.
    share_policy: SharePolicy,
    /// The participant presenting their screen, if any. At most one:
    /// the SFU forwards one dedicated screen stream and the Stage shows one.
    presenter: Option<ParticipantId>,
    /// The room's recent chat, oldest at the front and newest at the back,
    /// capped at [`CHAT_CAP`] lines. A ring rather than a log: an hours-long
    /// meeting has a bounded ceiling, and a late joiner is served the recent
    /// conversation rather than everything ever said.
    chat: VecDeque<ChatLine>,
    /// The last chat id assigned in this room. Monotonic, so two lines never
    /// share an id even as the ring drops the oldest.
    chat_seq: u64,
    /// This room is a breakout child of a live session. Children are ephemeral
    /// (their session state is memory-only), so the room store never persists
    /// one: a restored child would be an ordinary room admitting direct joins.
    breakout_child: bool,
}

/// Everything needed to rebuild a room after a restart. A plain domain value:
/// openroom-app serialises it, the domain does not know about wire formats.
#[derive(Clone, Debug)]
pub struct RoomSnapshot {
    pub id: RoomId,
    /// The host's public id (a label; the credential digest is `host_token`).
    pub host: ParticipantId,
    pub host_token: TokenHash,
    pub passcode: Option<PasswordHash>,
    pub participants: Vec<Participant>,
    pub state: RoomState,
    pub created_at: SystemTime,
    pub deadline: Option<SystemTime>,
    /// The meeting's seat count, fixed at creation (ADR-0015).
    pub cap: u32,
    /// How a host mute is treated for the muted participant, fixed at
    /// creation (ADR-0018).
    pub mute_mode: MuteMode,
    pub locked: bool,
    /// Members removed by the host (ADR-0017), persisted with the room.
    pub removed: Vec<Removal>,
    /// The account that created the room, when one did (accounts mode).
    pub created_by: Option<UserId>,
    pub ended_by: Option<EndReason>,
    /// When the last seat left (`None` = someone is seated, or the store
    /// predates the field). Persisted: an abandoned room must stay abandoned
    /// across a restart, not get a fresh idle window.
    pub empty_since: Option<SystemTime>,
    /// Who may start a screen share here.
    pub share_policy: SharePolicy,
    /// The participant presenting their screen, if any.
    pub presenter: Option<ParticipantId>,
    /// The room's recent chat, oldest first. Persisted so a restart does not
    /// silently drop the conversation; a store written before the field reads
    /// as no chat.
    pub chat: VecDeque<ChatLine>,
    /// The last chat id assigned, persisted with the history so a restart
    /// continues the sequence instead of reusing ids.
    pub chat_seq: u64,
}

/// The host's seat at creation: the public id, the credential digest and the
/// name they typed. Grouped because they are one person — and because a
/// constructor that takes them apart is a constructor with too many strings
/// to get in the wrong order.
pub struct HostSeat {
    pub id: ParticipantId,
    pub token: TokenHash,
    pub name: DisplayName,
}

impl Room {
    /// Create a room and seat its host.
    ///
    /// The host is a participant from the first instant: they created the
    /// meeting, they hold its key, and a room with no host seat is a room
    /// nobody can manage until the first socket arrives. Their seat counts
    /// against the cap like every other person's.
    pub fn create(
        id: RoomId,
        host: HostSeat,
        passcode: Option<PasswordHash>,
        limits: &Limits,
        mute_mode: MuteMode,
        now: SystemTime,
    ) -> Self {
        let HostSeat {
            id: host_id,
            token: host_token,
            name: host_name,
        } = host;
        let seated_host = Participant {
            id: host_id.clone(),
            token: host_token,
            name: host_name,
            role: Role::Host,
            media: MediaState::default(),
            host_muted: false,
            hand_raised: false,
            speaking: false,
            joined_at: now,
        };
        Self {
            id,
            host: host_id,
            host_token: seated_host.token,
            passcode,
            participants: vec![seated_host],
            state: RoomState::Active,
            created_at: now,
            deadline: limits.max_meeting_duration.and_then(|d| now.checked_add(d)),
            cap: limits.max_room_participants,
            mute_mode,
            locked: false,
            removed: Vec::new(),
            created_by: None,
            ended_by: None,
            empty_since: None,
            share_policy: SharePolicy::All,
            presenter: None,
            chat: VecDeque::new(),
            chat_seq: 0,
            breakout_child: false,
        }
    }

    /// Create a child breakout room: open for entry only through a transition
    /// grant, with no seat pre-filled. The parent host's identity and digest
    /// are remembered for role checks, but the host is seated only when they
    /// actually move into the room. `cap` and `deadline` are already clamped to
    /// the parent's, so a child can never outgrow or outlive its meeting.
    pub fn create_child(
        id: RoomId,
        host: HostSeat,
        cap: u32,
        deadline: Option<SystemTime>,
        mute_mode: MuteMode,
        now: SystemTime,
    ) -> Self {
        Self {
            id,
            host: host.id,
            host_token: host.token,
            passcode: None,
            participants: Vec::new(),
            state: RoomState::Active,
            created_at: now,
            deadline,
            cap,
            mute_mode,
            locked: false,
            removed: Vec::new(),
            created_by: None,
            ended_by: None,
            // Not idle-abandoned: the breakout session owns this room's life.
            empty_since: None,
            share_policy: SharePolicy::All,
            presenter: None,
            chat: VecDeque::new(),
            chat_seq: 0,
            breakout_child: true,
        }
    }

    /// Whether this room is a breakout child (see [`Room::create_child`]).
    pub fn is_breakout_child(&self) -> bool {
        self.breakout_child
    }

    /// Re-anchor a child room's deadline after the host extends the session
    /// (already clamped to the parent deadline by the caller).
    pub fn set_deadline(&mut self, deadline: Option<SystemTime>) {
        self.deadline = deadline;
    }

    /// End the room from the server clock or parent teardown, independent of a
    /// host credential (a child room is closed by the meeting tree, not by a
    /// participant presenting a token).
    pub fn end_by_server(&mut self, reason: EndReason) {
        if self.state == RoomState::Active {
            self.state = RoomState::Ended;
            self.ended_by = Some(reason);
        }
    }

    /// The account that created this room, when the deployment had accounts
    /// (the live-room quota is per creator).
    pub fn created_by(&self) -> Option<&UserId> {
        self.created_by.as_ref()
    }

    /// Set once, by the service that created the room. Not part of admission,
    /// so it is a setter rather than a `create` argument.
    pub fn set_created_by(&mut self, account: Option<UserId>) {
        self.created_by = account;
    }

    pub fn id(&self) -> &RoomId {
        &self.id
    }

    pub fn host(&self) -> &ParticipantId {
        &self.host
    }

    pub fn state(&self) -> RoomState {
        self.state
    }

    pub fn created_at(&self) -> SystemTime {
        self.created_at
    }

    /// The instant the server will end this room, if the plan set one.
    pub fn deadline(&self) -> Option<SystemTime> {
        self.deadline
    }

    /// The seat count this meeting was opened with (ADR-0015). Fixed at
    /// creation; a joiner's plan cannot raise or lower it.
    pub fn cap(&self) -> u32 {
        self.cap
    }

    /// What a host mute means here (ADR-0018), fixed at creation.
    pub fn mute_mode(&self) -> MuteMode {
        self.mute_mode
    }

    /// Time left before the deadline; `None` = no deadline. Zeros out rather
    /// than going negative once the deadline has passed.
    pub fn time_left(&self, now: SystemTime) -> Option<Duration> {
        self.deadline
            .map(|d| d.duration_since(now).unwrap_or(Duration::ZERO))
    }

    pub fn locked(&self) -> bool {
        self.locked
    }

    pub fn ended_by(&self) -> Option<EndReason> {
        self.ended_by
    }

    pub fn has_passcode(&self) -> bool {
        self.passcode.is_some()
    }

    /// The hash openroom-app verifies a presented passcode against.
    pub fn passcode_hash(&self) -> Option<&PasswordHash> {
        self.passcode.as_ref()
    }

    /// Whether this credential is tombstoned (ADR-0017). Used on the path that
    /// issues a new credential, before there is a seat to ask about.
    pub fn is_removed(&self, token: &TokenHash) -> bool {
        self.removed.iter().any(|r| &r.token == token)
    }

    /// Whether this credential is the host's. Used for the one rule that
    /// distinguishes new people from the keyholder on a locked room.
    pub fn is_host_token(&self, token: &TokenHash) -> bool {
        &self.host_token == token
    }

    pub fn participants(&self) -> &[Participant] {
        &self.participants
    }

    pub fn participant(&self, id: &ParticipantId) -> Option<&Participant> {
        self.participants.iter().find(|p| &p.id == id)
    }

    /// The seat a credential holds, if any.
    pub fn participant_by_token(&self, token: &TokenHash) -> Option<&Participant> {
        self.participants.iter().find(|p| &p.token == token)
    }

    /// What this credential may do. The host's credential is the host even
    /// between reconnects — the room remembers its key, not just the socket —
    /// and every other role comes from the seat it occupies. The public id
    /// plays no part: it is broadcast, this is not.
    pub fn role_of(&self, token: &TokenHash) -> Option<Role> {
        if *token == self.host_token {
            return Some(Role::Host);
        }
        self.participant_by_token(token).map(|p| p.role)
    }

    // -- screen share -------------------------------------------------

    /// Who may start a share here.
    pub fn share_policy(&self) -> SharePolicy {
        self.share_policy
    }

    /// The participant presenting their screen, if any.
    pub fn presenter(&self) -> Option<&ParticipantId> {
        self.presenter.as_ref()
    }

    /// Whether this credential may start a share under the room's policy and
    /// current presenter. `false` for a spectator of a full stage, a guest in a
    /// host-only room, and any credential that is not seated.
    pub fn may_share(&self, by: &TokenHash) -> bool {
        let Some(actor) = self.role_of(by) else {
            return false;
        };
        if self.presenter.is_some() {
            return false;
        }
        actor.may_moderate() || self.share_policy == SharePolicy::All
    }

    /// Claim the single presenter slot.
    ///
    /// The permission rule is the room's policy ([`SharePolicy`]), not the
    /// moderation matrix: a guest may share in an `All` room. A second share is
    /// refused with the presenter's name rather than preempting them — the
    /// server never starts or ends a share on someone else's behalf without an
    /// explicit stop, so two clients racing for the slot end with one winner and
    /// one honest refusal.
    pub fn start_share(&mut self, by: &TokenHash) -> Result<ParticipantId, RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        let actor = self.role_of(by).ok_or(RoomError::NotJoined)?;
        let me = self
            .participant_by_token(by)
            .map(|p| p.id.clone())
            .ok_or(RoomError::NotJoined)?;
        // Retrying one's own start is idempotent, and checked *before* the
        // policy: a host may narrow the room to `host_only` while a guest is
        // presenting (narrowing does not evict), and that guest's lost-response
        // retry must land on their own slot rather than be refused by the rule
        // they already passed.
        if self.presenter.as_ref() == Some(&me) {
            return Ok(me);
        }
        if actor == Role::Guest && self.share_policy == SharePolicy::HostOnly {
            return Err(RoomError::NotPermitted {
                action: "share screen",
            });
        }
        match &self.presenter {
            Some(current) => {
                let name = self
                    .participant(current)
                    .map(|p| p.name.as_str().to_string())
                    .unwrap_or_else(|| "someone else".to_string());
                Err(RoomError::PresenterBusy { name })
            }
            None => {
                self.presenter = Some(me.clone());
                Ok(me)
            }
        }
    }

    /// End a share. The presenter may always stop their own; a host may stop
    /// anyone; a co-host may stop a guest but never the host or another
    /// co-host; a guest may stop no one but themselves.
    ///
    /// `target` must be the current presenter. A stop that names anyone else —
    /// including when nobody is presenting — is refused as "no such
    /// participant" (404), a stale target rather than a permission problem:
    /// the client should drop the roster entry, not retry with more rights. A
    /// caller with no permission while a *different* participant is presenting
    /// is refused as not-permitted.
    pub fn stop_share(&mut self, by: &TokenHash, target: &ParticipantId) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        let Some(current) = self.presenter.clone() else {
            return Err(RoomError::NoSuchParticipant);
        };
        if &current != target {
            return Err(RoomError::NoSuchParticipant);
        }
        let actor = self.role_of(by).ok_or(RoomError::NotJoined)?;
        let me = self.participant_by_token(by).map(|p| p.id.clone());
        let target_role = self
            .participant(target)
            .map(|p| p.role)
            .ok_or(RoomError::NoSuchParticipant)?;
        let self_stop = me.as_ref() == Some(target);
        let allowed = self_stop
            || match actor {
                Role::Host => true,
                Role::CoHost => target_role == Role::Guest,
                Role::Guest => false,
            };
        if !allowed {
            return Err(RoomError::NotPermitted {
                action: "stop screen share",
            });
        }
        self.presenter = None;
        Ok(())
    }

    /// Narrow or reopen who may share. Host or co-host only.
    pub fn set_share_policy(
        &mut self,
        by: &TokenHash,
        policy: SharePolicy,
    ) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        match self.role_of(by) {
            Some(Role::Host | Role::CoHost) => {}
            Some(Role::Guest) | None => {
                return Err(RoomError::NotPermitted {
                    action: "change share policy",
                });
            }
        }
        self.share_policy = policy;
        Ok(())
    }

    /// Drop the presenter slot when its holder is no longer seated. The
    /// lifecycle paths (leave, remove, end) call this so a share never outlives
    /// the person who started it.
    fn clear_presenter_if_gone(&mut self) {
        if let Some(id) = &self.presenter
            && !self.participants.iter().any(|p| &p.id == id)
        {
            self.presenter = None;
        }
    }

    /// Admission. `ok_passcode` says openroom-app verified the presented passcode
    /// (or the room is open). There are no limits here on purpose: the cap is
    /// the meeting's own, fixed at creation (ADR-0015), so a joiner's plan
    /// cannot be mis-read as an invitation to overfill someone else's room.
    ///
    /// `id` is only used for a *new* guest seat — the server mints it. A
    /// credential that is already seated re-attaches to its own seat with the
    /// id it was given then, and the host's credential always lands on the
    /// room's host seat, so no presented id can adopt an existing one.
    pub fn join(
        &mut self,
        token: TokenHash,
        id: ParticipantId,
        name: DisplayName,
        ok_passcode: PasscodeVerified,
        now: SystemTime,
    ) -> Result<&Participant, RoomError> {
        // An overdue room is ended on the admission path itself, so a join
        // arriving between ticks cannot slip into a room that should be over.
        self.expire_if_due(now);
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        // Already seated: re-attach to the existing seat, untouched. The seat
        // is the membership, not the socket — a normal disconnect runs
        // `leave` and gives it up, so this branch is the seat that outlived
        // its socket: a crashed-and-restarted server restoring members from
        // the store (their roles, media and host-mute survive with it), or a
        // second view onto the same seat. It is not a dupe and not a fresh
        // join: the lock below is about *new* people, and this person is not
        // new.
        if let Some(i) = self.participants.iter().position(|p| p.token == token) {
            return Ok(&self.participants[i]);
        }
        // A removed member is refused before every other check: no passcode,
        // lock state or seat count re-admits them — only the host's explicit
        // allow-back clears it (ADR-0017). The tombstone holds the digest,
        // which is what a rejoining client still presents.
        if self.removed.iter().any(|r| r.token == token) {
            return Err(RoomError::Removed);
        }
        let is_host = token == self.host_token;
        // A lock is about *new* people. The host keeps the key to their own
        // room, which is what makes lock-then-reconnect survivable.
        if self.locked && !is_host {
            return Err(RoomError::Locked);
        }
        if self.passcode.is_some() && !ok_passcode_is_true(&ok_passcode) {
            return Err(RoomError::Refused);
        }
        if self.participants.len() as u32 >= self.cap {
            return Err(RoomError::RoomFull { cap: self.cap });
        }
        // The host returns to the room's own host seat; a guest takes the id
        // it was issued. Either way the id must be free: two seats under one
        // public label would make a moderation target ambiguous.
        let id = if is_host { self.host.clone() } else { id };
        if self.participants.iter().any(|p| p.id == id) {
            return Err(RoomError::IdentityInUse);
        }
        let role = if is_host { Role::Host } else { Role::Guest };
        self.empty_since = None;
        self.participants.push(Participant {
            id,
            token,
            name,
            role,
            media: MediaState::default(),
            host_muted: false,
            hand_raised: false,
            speaking: false,
            joined_at: now,
        });
        Ok(self.participants.last().expect("just pushed"))
    }

    /// Re-anchor the host credential to a freshly minted token for the same
    /// host identity. Breakout transitions issue a new token; without this the
    /// returning host would be seated as a guest in its own room.
    pub fn adopt_host_token(&mut self, token: TokenHash) {
        self.host_token = token;
    }

    /// Give up a seat. The last seat leaving marks the room empty, which is
    /// what the service's idle rule counts from — a room nobody is in may not
    /// hold its ID forever.
    pub fn leave(&mut self, token: &TokenHash, now: SystemTime) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        let before = self.participants.len();
        self.participants.retain(|p| &p.token != token);
        if self.participants.len() == before {
            return Err(RoomError::NotJoined);
        }
        self.clear_presenter_if_gone();
        if self.participants.is_empty() {
            self.empty_since = Some(now);
        }
        Ok(())
    }

    /// The instant the last seat left, if the room is empty.
    pub fn empty_since(&self) -> Option<SystemTime> {
        self.empty_since
    }

    /// Update one participant's presence state; only a member may do it.
    /// Under `MuteMode::Strict` a host-muted participant cannot unmute
    /// themselves by claiming otherwise — the mic part is forced down until
    /// they leave and rejoin. Under `MuteMode::Allow` their unmute is
    /// accepted and clears the host-mute flag (ADR-0018).
    pub fn set_media_state(
        &mut self,
        token: &TokenHash,
        media: MediaState,
    ) -> Result<(), RoomError> {
        let mode = self.mute_mode;
        match self.participants.iter_mut().find(|p| &p.token == token) {
            Some(p) => {
                let mut media = media;
                if p.host_muted && !media.mic_muted {
                    if mode == MuteMode::Allow {
                        p.host_muted = false;
                    } else {
                        media.mic_muted = true;
                    }
                }
                p.media = media;
                // A muted microphone is never speaking; clearing it here keeps
                // the invariant "speaking implies an open mic" whatever the
                // client last reported.
                if p.media.mic_muted {
                    p.speaking = false;
                }
                Ok(())
            }
            None => Err(RoomError::NotJoined),
        }
    }

    /// Raise or lower a participant's hand. Returns whether the state changed:
    /// a repeated frame is not news, so the fan-out can stay silent, and an
    /// unknown id is a clean no-op rather than an error (a socket can race its
    /// own removal).
    pub fn set_hand(&mut self, id: &ParticipantId, raised: bool) -> bool {
        match self.participants.iter_mut().find(|p| &p.id == id) {
            Some(p) if p.hand_raised != raised => {
                p.hand_raised = raised;
                true
            }
            _ => false,
        }
    }

    /// Report a participant's speech activity. Returns whether it changed.
    ///
    /// A muted microphone is never speaking: the media gate is closed, so a
    /// client that claims otherwise is forced down rather than trusted. An
    /// unknown id is a clean no-op, like [`set_hand`](Self::set_hand).
    pub fn set_speaking(&mut self, id: &ParticipantId, speaking: bool) -> bool {
        match self.participants.iter_mut().find(|p| &p.id == id) {
            Some(p) => {
                let speaking = speaking && !p.media.mic_muted;
                if p.speaking != speaking {
                    p.speaking = speaking;
                    true
                } else {
                    false
                }
            }
            None => false,
        }
    }

    /// Append one chat message from a seated participant, assign its id and
    /// timestamp, and return the stored line.
    ///
    /// The author fields come from the seat ([Self::participant]), never from
    /// anything a caller passed as text: the server decides who spoke, so a
    /// client cannot post as someone else. The history is a ring — once
    /// [`CHAT_CAP`] lines are held, the oldest is dropped as the new one lands
    /// — so a long meeting has bounded memory and a late joiner still gets the
    /// recent conversation.
    pub fn push_chat(&mut self, sender: &ParticipantId, text: String, at: SystemTime) -> ChatLine {
        let sender_name = self
            .participant(sender)
            .map(|p| p.name.clone())
            .expect("the caller proved the sender is seated");
        self.chat_seq += 1;
        let line = ChatLine {
            msg_id: format!("m{}", self.chat_seq),
            sender_id: sender.clone(),
            sender_name,
            sent_at_ms: epoch_ms(at),
            text,
        };
        if self.chat.len() >= CHAT_CAP {
            self.chat.pop_front();
        }
        self.chat.push_back(line.clone());
        line
    }

    /// The room's recent chat, oldest first, for a joiner's `ChatHistory`.
    pub fn chat_history(&self) -> Vec<ChatLine> {
        self.chat.iter().cloned().collect()
    }

    // -- moderation ----------------------------------------------------------

    /// The permission matrix, in one place so every action shares it.
    ///
    /// | actor \ target | host | co-host | guest |
    /// |----------------|------|---------|-------|
    /// | host           |  no  |   yes   |  yes  |
    /// | co-host        |  no  |   no    |  yes  |
    /// | guest          |  no  |   no    |  no   |
    ///
    /// The actor is a credential digest, the target a public id — the one the
    /// roster broadcasts. "No" for host→host covers only the host targeting
    /// themselves: there is exactly one host, and a host who wants to leave
    /// hands over first.
    fn may_moderate(
        &self,
        by: &TokenHash,
        target: &ParticipantId,
        action: &'static str,
    ) -> Result<(), RoomError> {
        let actor = self.role_of(by).ok_or(RoomError::NotJoined)?;
        let target_role = self
            .participant(target)
            .map(|p| p.role)
            .ok_or(RoomError::NoSuchParticipant)?;
        let allowed = match actor {
            Role::Host => !target_role.is_host(),
            Role::CoHost => target_role == Role::Guest,
            Role::Guest => false,
        };
        if allowed {
            Ok(())
        } else {
            Err(RoomError::NotPermitted { action })
        }
    }

    /// Lock or unlock the room. Host and co-host may; a guest may not.
    pub fn set_locked(&mut self, by: &TokenHash, locked: bool) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        if !self.role_of(by).is_some_and(Role::may_moderate) {
            return Err(RoomError::NotPermitted { action: "lock" });
        }
        self.locked = locked;
        Ok(())
    }

    /// Force-mute another participant. The roster reports the mic down, and
    /// the participant's own later updates cannot raise it again (`host_muted`
    /// gates `set_media_state`); the audio itself is silenced by the
    /// media-plane gate this state drives.
    pub fn mute(&mut self, by: &TokenHash, target: &ParticipantId) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        self.may_moderate(by, target, "mute")?;
        let p = self
            .participants
            .iter_mut()
            .find(|p| &p.id == target)
            .expect("may_moderate proved the target exists");
        p.media.mic_muted = true;
        p.host_muted = true;
        // A muted microphone is never speaking.
        p.speaking = false;
        Ok(())
    }

    /// Release a host mute (ADR-0018: "the host releases it"). The host's mute
    /// is the only thing a strict room holds against a self-unmute, so this is
    /// what lets a strict-mode participant speak again without leaving the
    /// meeting.
    ///
    /// It clears **only** `host_muted`. The roster's `mic_muted` flag stays
    /// down and the participant unmutes themselves: a host action may silence a
    /// participant, but it must never open their microphone for them (ADR-0018's
    /// consent rule — the far end must not start hearing someone the instant a
    /// host clicks). Clearing `host_muted` is exactly what lets the
    /// participant's own later self-unmute through
    /// [`set_media_state`](Self::set_media_state): under strict mode that flag
    /// was the one thing forcing the mic back down.
    ///
    /// Like [`mute`](Self::mute) it is a moderation action, so it uses the same
    /// permission matrix and the same "no action on an ended room" rule.
    pub fn release(&mut self, by: &TokenHash, target: &ParticipantId) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        self.may_moderate(by, target, "release")?;
        let p = self
            .participants
            .iter_mut()
            .find(|p| &p.id == target)
            .expect("may_moderate proved the target exists");
        p.host_muted = false;
        Ok(())
    }

    /// Remove another participant from the room. The seat ends and the person
    /// is tombstoned: rejoin is refused until the host allows them back
    /// (ADR-0017). The tombstone keeps the seat's public id (what allow-back
    /// names) and its credential digest (what a rejoin presents).
    pub fn remove(&mut self, by: &TokenHash, target: &ParticipantId) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        self.may_moderate(by, target, "remove")?;
        let i = self
            .participants
            .iter()
            .position(|p| &p.id == target)
            .expect("may_moderate proved the target exists");
        let gone = self.participants.remove(i);
        if !self.removed.iter().any(|r| r.token == gone.token) {
            self.removed.push(Removal {
                id: gone.id,
                token: gone.token,
            });
        }
        self.clear_presenter_if_gone();
        Ok(())
    }

    /// Host-only. Clear a removal so the person can join again. The target need
    /// not be seated (they are not — that is the point); the host role is
    /// checked directly because `may_moderate` reasons about seated targets.
    ///
    /// The cleared entry is gone for good: the next join mints a new
    /// credential, and that is the one the room will hold.
    pub fn allow_back(&mut self, by: &TokenHash, target: &ParticipantId) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        if self.role_of(by) != Some(Role::Host) {
            return Err(RoomError::NotPermitted {
                action: "allow back",
            });
        }
        match self.removed.iter().position(|r| &r.id == target) {
            Some(i) => {
                self.removed.remove(i);
                Ok(())
            }
            None => Err(RoomError::NoSuchParticipant),
        }
    }

    /// Hand the meeting over. Host only; the previous host becomes a co-host
    /// so the handover does not strip them of the controls mid-meeting — and
    /// the host *credential* moves with the role, or the old key would still
    /// open the room.
    pub fn transfer_host(
        &mut self,
        by: &TokenHash,
        target: &ParticipantId,
    ) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        if self.role_of(by) != Some(Role::Host) {
            return Err(RoomError::NotPermitted {
                action: "transfer host",
            });
        }
        let target_token = self
            .participant(target)
            .map(|p| p.token)
            .ok_or(RoomError::NoSuchParticipant)?;
        if &target_token == by {
            return Err(RoomError::NotPermitted {
                action: "transfer host",
            });
        }
        for p in &mut self.participants {
            if &p.token == by {
                p.role = Role::CoHost;
            } else if p.token == target_token {
                p.role = Role::Host;
            }
        }
        self.host = target.clone();
        self.host_token = target_token;
        Ok(())
    }

    /// Appoint or dismiss a co-host. Host only; the host cannot appoint
    /// themselves and no one can appoint the host.
    pub fn set_co_host(
        &mut self,
        by: &TokenHash,
        target: &ParticipantId,
        co_host: bool,
    ) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        if self.role_of(by) != Some(Role::Host) {
            return Err(RoomError::NotPermitted {
                action: "appoint co-host",
            });
        }
        let target_role = self
            .participant(target)
            .map(|p| p.role)
            .ok_or(RoomError::NoSuchParticipant)?;
        if target_role.is_host() {
            return Err(RoomError::NotPermitted {
                action: "appoint co-host",
            });
        }
        let p = self
            .participants
            .iter_mut()
            .find(|p| &p.id == target)
            .expect("role lookup proved the target exists");
        p.role = if co_host { Role::CoHost } else { Role::Guest };
        Ok(())
    }

    // -- lifecycle -----------------------------------------------------------

    /// Ending is final and idempotent-hostile: a second end is an error, not a
    /// silent success, so a caller that ends twice has a bug worth seeing.
    pub fn end(&mut self, by: &TokenHash) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        if self.role_of(by) != Some(Role::Host) {
            return Err(RoomError::Refused);
        }
        self.state = RoomState::Ended;
        self.ended_by = Some(EndReason::Host);
        self.presenter = None;
        Ok(())
    }

    /// The server's deadline rule: end the room if its deadline has passed.
    /// Idempotent — the ticker and the admission path may both call it.
    pub fn expire_if_due(&mut self, now: SystemTime) -> bool {
        if self.state != RoomState::Active {
            return false;
        }
        match self.deadline {
            Some(d) if now >= d => {
                self.state = RoomState::Ended;
                self.ended_by = Some(EndReason::Expired);
                self.presenter = None;
                true
            }
            _ => false,
        }
    }

    /// The server's idle rule: a room nobody has been in for `idle` ends, so an
    /// abandoned ID becomes available again. `idle` of zero means "never" —
    /// the ID is then held until the deadline or the host ends the meeting.
    ///
    /// Idempotent, like `expire_if_due`: the ticker and the creation path may
    /// both call it.
    pub fn expire_if_idle(&mut self, now: SystemTime, idle: Duration) -> bool {
        if self.state != RoomState::Active || idle.is_zero() {
            return false;
        }
        let Some(empty_since) = self.empty_since else {
            return false;
        };
        if now.duration_since(empty_since).unwrap_or(Duration::ZERO) >= idle {
            self.state = RoomState::Ended;
            self.ended_by = Some(EndReason::Idle);
            self.presenter = None;
            return true;
        }
        false
    }

    // -- persistence ---------------------------------------------------------

    pub fn snapshot(&self) -> RoomSnapshot {
        RoomSnapshot {
            id: self.id.clone(),
            host: self.host.clone(),
            host_token: self.host_token,
            passcode: self.passcode.clone(),
            participants: self.participants.clone(),
            state: self.state,
            created_at: self.created_at,
            deadline: self.deadline,
            cap: self.cap,
            mute_mode: self.mute_mode,
            locked: self.locked,
            removed: self.removed.clone(),
            created_by: self.created_by.clone(),
            ended_by: self.ended_by,
            empty_since: self.empty_since,
            share_policy: self.share_policy,
            presenter: self.presenter.clone(),
            chat: self.chat.clone(),
            chat_seq: self.chat_seq,
        }
    }

    /// Rebuild from a snapshot. The store is the only caller; it validates on
    /// load (a snapshot naming a host that is not seated is refused there),
    /// so this constructor trusts its input rather than re-deriving policy.
    pub fn restore(s: RoomSnapshot) -> Self {
        let mut room = Self {
            id: s.id,
            host: s.host,
            host_token: s.host_token,
            passcode: s.passcode,
            participants: s.participants,
            state: s.state,
            created_at: s.created_at,
            deadline: s.deadline,
            cap: s.cap,
            mute_mode: s.mute_mode,
            locked: s.locked,
            removed: s.removed,
            created_by: s.created_by,
            ended_by: s.ended_by,
            empty_since: s.empty_since,
            share_policy: s.share_policy,
            presenter: s.presenter,
            chat: s.chat,
            chat_seq: s.chat_seq,
            // A snapshot never carries a breakout child (they are not
            // persisted); a restored room is an ordinary one.
            breakout_child: false,
        };
        // The single-presenter invariant is a *domain* rule, not a store detail:
        // a snapshot that names a presenter who is no longer seated (a hand-edited
        // store, or a crash between the seat removal and the next write) restores
        // as "nobody sharing" rather than carrying a phantom Stage.
        room.clear_presenter_if_gone();
        // A stored `speaking` while the mic is down is not a state the room can
        // hold (the live paths clear it), so a hand-edited store is normalised
        // rather than carried as a contradiction; the ring is trimmed to its cap
        // in case the file held more.
        for p in &mut room.participants {
            if p.media.mic_muted {
                p.speaking = false;
            }
        }
        while room.chat.len() > CHAT_CAP {
            room.chat.pop_front();
        }
        room
    }
}

/// The passcode token is a unit struct; matching it makes the check explicit
/// and keeps `join` honest about having been given a verification result.
fn ok_passcode_is_true(_ok: &PasscodeVerified) -> bool {
    true
}

/// Milliseconds since the Unix epoch, for the wire. A clock before the epoch is
/// not a real clock for a server, so it folds to 0 rather than panicking in a
/// handler.
fn epoch_ms(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entitle::Limits;
    use crate::participant::ParticipantToken;

    // -- room ID policy --------------------------------------------------------

    #[test]
    fn a_room_id_accepts_letters_digits_and_printable_symbols() {
        let p = RoomIdPolicy::default();
        for ok in [
            "team4",
            "Plan-B.2026",
            "a_b~c!d$e&f'g(h)i*j+k,l;m=n:o@p",
            "Rust-Sync#2026!@node",
            "a/b#c?d&e%f^",
            "Phòng-Họp",
            "会议-2026",
            "room🎉",
        ] {
            let id = RoomId::parse(ok, &p).unwrap_or_else(|e| panic!("{ok:?} must parse: {e}"));
            assert_eq!(id.as_str(), ok);
        }
    }

    #[test]
    fn a_room_id_is_nfc_normalised_before_anything_else() {
        let p = RoomIdPolicy::default();
        // "e" + combining acute and the precomposed "é" are the same ID.
        let decomposed = RoomId::parse("cafe\u{301}", &p).unwrap();
        let composed = RoomId::parse("caf\u{e9}", &p).unwrap();
        assert_eq!(decomposed.as_str(), composed.as_str());
        assert_eq!(decomposed.as_str(), "caf\u{e9}");
        // And the length rule counts normalised characters, not raw ones:
        // four raw scalars here fold into three, so the ID is too short.
        assert!(RoomId::parse("a\u{301}\u{301}\u{301}", &p).is_err());
    }

    #[test]
    fn a_room_id_rejects_what_cannot_be_read_or_compared() {
        let p = RoomIdPolicy::default();
        for (bad, why) in [
            ("ab cd", "whitespace"),
            ("ab\tcd", "tab"),
            ("ab\u{0}cd", "control"),
            ("ab\u{7}cd", "bell"),
            ("ab\u{200B}cd", "zero width space (Cf)"),
            ("ab\u{200D}cd", "zero width joiner (Cf)"),
            ("ab\u{FEFF}cd", "BOM (Cf)"),
            ("ab\u{00AD}cd", "soft hyphen (Cf)"),
            ("ab\u{202E}cd", "right-to-left override"),
            ("ab\u{2066}cd", "left-to-right isolate"),
        ] {
            assert!(
                RoomId::parse(bad, &p).is_err(),
                "{bad:?} ({why}) must be refused"
            );
        }
    }

    #[test]
    fn room_id_length_bounds_are_characters_not_bytes() {
        let p = RoomIdPolicy::default();
        assert!(
            RoomId::parse("abc", &p).is_err(),
            "3 is under the default 4"
        );
        assert!(RoomId::parse("abcd", &p).is_ok());
        assert!(RoomId::parse(&"a".repeat(64), &p).is_ok());
        assert!(RoomId::parse(&"a".repeat(65), &p).is_err());
        // Four Vietnamese characters are 4, not 12 bytes.
        assert_eq!("Phòng".chars().count(), 5);
        assert!(RoomId::parse("Phòng", &p).is_ok());
    }

    #[test]
    fn the_all_classes_flag_is_opt_in() {
        let strict = RoomIdPolicy {
            require_all_classes: true,
            ..RoomIdPolicy::default()
        };
        assert!(
            RoomId::parse("abcdefgh", &strict).is_err(),
            "no digit/special"
        );
        assert!(RoomId::parse("abcd1234", &strict).is_err(), "no special");
        assert!(RoomId::parse("abcd123!", &strict).is_ok());
        assert!(
            RoomId::parse("abcdefgh", &RoomIdPolicy::default()).is_ok(),
            "the default policy does not demand classes"
        );
    }

    // -- identity ------------------------------------------------------------

    /// A deterministic credential for a named test participant: the hex of the
    /// name, padded past the 16-character minimum the type enforces.
    fn tok(who: &str) -> ParticipantToken {
        let mut s: String = who.bytes().map(|b| format!("{b:02x}")).collect();
        while s.len() < 16 {
            s.push('0');
        }
        ParticipantToken::new(s).expect("test token")
    }

    fn pid(who: &str) -> ParticipantId {
        ParticipantId::new(format!("pid-{who}"))
    }

    fn hash(who: &str) -> TokenHash {
        tok(who).hash()
    }

    fn limits(cap: u32) -> Limits {
        Limits {
            max_room_participants: cap,
            max_live_rooms_per_user: u32::MAX,
            max_meeting_duration: None,
        }
    }

    fn timed_limits(cap: u32, secs: u64) -> Limits {
        Limits {
            max_room_participants: cap,
            max_live_rooms_per_user: u32::MAX,
            max_meeting_duration: Some(Duration::from_secs(secs)),
        }
    }

    fn t(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn create(
        id: &str,
        host: &str,
        passcode: Option<PasswordHash>,
        limits: &Limits,
        mute_mode: MuteMode,
        at: u64,
    ) -> Room {
        Room::create(
            RoomId::new(id),
            HostSeat {
                id: pid(host),
                token: hash(host),
                name: DisplayName::new(host).unwrap(),
            },
            passcode,
            limits,
            mute_mode,
            t(at),
        )
    }

    fn room() -> Room {
        // Strict, explicitly: allow is the product default (ADR-0018), and a
        // test that does not care about the mode must not quietly inherit it
        // — the mute tests below are about the strict rule.
        create("r1", "host", None, &limits(10), MuteMode::Strict, 100)
    }

    fn join(r: &mut Room, who: &str, at: u64) -> Result<(), RoomError> {
        join_as(r, who, &format!("pid-{who}"), at)
    }

    fn join_as(r: &mut Room, who: &str, public_id: &str, at: u64) -> Result<(), RoomError> {
        r.join(
            hash(who),
            ParticipantId::new(public_id),
            DisplayName::new(who).unwrap(),
            PasscodeVerified,
            t(at),
        )
        .map(|_| ())
    }

    fn seated() -> Room {
        // The host is seated by `create`; these are the two guests.
        let mut r = room();
        join(&mut r, "guest", 102).unwrap();
        join(&mut r, "guest2", 103).unwrap();
        r
    }

    #[test]
    fn the_host_is_seated_by_creation_and_never_by_the_same_id_twice() {
        let r = room();
        assert_eq!(r.participants().len(), 1);
        assert_eq!(r.role_of(&hash("host")), Some(Role::Host));
        assert_eq!(r.participant(&pid("host")).unwrap().role, Role::Host);
    }

    #[test]
    fn the_host_role_is_the_credential_not_the_public_id() {
        let mut r = room();
        let guest = tok("guest");
        r.join(
            guest.hash(),
            pid("guest"),
            DisplayName::new("g").unwrap(),
            PasscodeVerified,
            t(102),
        )
        .unwrap();

        // Everybody in the room can read the host's public id. None of them
        // can act as the host with it.
        assert_eq!(r.role_of(&guest.hash()), Some(Role::Guest));
        assert_eq!(
            r.set_locked(&guest.hash(), true),
            Err(RoomError::NotPermitted { action: "lock" })
        );
        assert_eq!(r.end(&guest.hash()), Err(RoomError::Refused));

        // Nor can a new credential adopt the host's public id: one label, one
        // seat.
        let other = tok("other");
        assert!(matches!(
            r.join(
                other.hash(),
                pid("host"),
                DisplayName::new("x").unwrap(),
                PasscodeVerified,
                t(103)
            ),
            Err(RoomError::IdentityInUse)
        ));
        // And an unknown credential has no role at all.
        assert_eq!(r.role_of(&other.hash()), None);
    }

    #[test]
    fn room_state_holds_digests_and_never_the_token() {
        let mut r = room();
        join(&mut r, "guest", 102).unwrap();
        let secret = tok("guest").expose().to_string();
        // The room's own `Debug` is what a log line or a failing assertion
        // prints. The credential must not be reachable from it.
        let rendered = format!("{r:?}");
        assert!(
            !rendered.contains(&secret),
            "the plaintext token must not exist in room state"
        );
        // The digest does, because that is what the store keeps.
        assert!(rendered.contains(&hash("guest").to_hex()));
    }

    #[test]
    fn capacity_is_the_meetings_own_fixed_at_creation() {
        // Replaces the old `capacity_comes_from_the_callers_limits`, which
        // asserted the joiner's plan set the cap — the rule ADR-0015 reverses.
        // The cap is the creator's: a 2-seat host's room refuses the 3rd
        // person, and the same code with a 100-seat host refuses the 101st.
        let mut small = create("small", "host", None, &limits(2), MuteMode::Strict, 100);
        join(&mut small, "a", 102).unwrap();
        assert!(matches!(
            join(&mut small, "b", 103),
            Err(RoomError::RoomFull { cap: 2 })
        ));
        assert_eq!(small.cap(), 2);

        let mut big = create("big", "host", None, &limits(100), MuteMode::Strict, 100);
        for i in 0..99 {
            join(&mut big, &format!("u{i}"), 102).unwrap();
        }
        // Seats 1..=100 are the host's and the 99 guests'; there is no 101st.
        assert!(matches!(
            join(&mut big, "u100", 103),
            Err(RoomError::RoomFull { cap: 100 })
        ));
        assert_eq!(big.participants().len(), 100);
    }

    #[test]
    fn host_transfer_keeps_the_meetings_cap() {
        // ADR-0015's default: the cap belongs to the meeting, not to whoever
        // is host at the moment. Handing the meeting to a guest with a
        // different plan cannot resize the room, because nothing re-reads a
        // plan after creation — but the test pins it anyway.
        let mut r = create("r", "host", None, &limits(2), MuteMode::Strict, 100);
        join(&mut r, "a", 102).unwrap();
        r.transfer_host(&hash("host"), &pid("a")).unwrap();
        assert_eq!(r.cap(), 2);
        assert_eq!(r.host(), &pid("a"));
        assert!(matches!(
            join(&mut r, "b", 103),
            Err(RoomError::RoomFull { cap: 2 })
        ));
    }

    #[test]
    fn join_twice_re_attaches_to_the_untouched_seat() {
        let mut r = room();
        join(&mut r, "a", 102).unwrap();
        // The seat changes after the first join: muted by the host, appointed
        // co-host.
        r.mute(&hash("host"), &pid("a")).unwrap();
        r.set_co_host(&hash("host"), &pid("a"), true).unwrap();

        // The second join is a re-attach: no dupe seat, and none of that
        // changed. A presented id that differs is ignored — the credential
        // decides which seat is yours.
        let again = r
            .join(
                hash("a"),
                pid("someone-else"),
                DisplayName::new("a").unwrap(),
                PasscodeVerified,
                t(103),
            )
            .unwrap();
        assert_eq!(again.id, pid("a"), "the credential, not the presented id");
        let role = again.role;
        let mic = again.media.mic_muted;
        let host_muted = again.host_muted;
        let joined_at = again.joined_at;
        assert_eq!(r.participants().len(), 2, "no dupe seat");
        assert_eq!(role, Role::CoHost, "the appointment survives");
        assert!(mic, "the host mute survives");
        assert!(host_muted);
        assert_eq!(
            joined_at,
            t(102),
            "the seat is the original, not a fresh join"
        );
    }

    #[test]
    fn a_re_join_after_leave_is_a_fresh_guest_seat() {
        // Leaving gives the seat up: a member who left and came back is not
        // re-attaching — the appointment and the host mute ended with the
        // leave.
        let mut r = room();
        join(&mut r, "a", 102).unwrap();
        r.set_co_host(&hash("host"), &pid("a"), true).unwrap();
        r.leave(&hash("a"), t(103)).unwrap();
        let back = r
            .join(
                hash("a"),
                pid("a"),
                DisplayName::new("a").unwrap(),
                PasscodeVerified,
                t(103),
            )
            .unwrap();
        assert_eq!(back.role, Role::Guest, "a real leave ends the appointment");
        assert_eq!(back.joined_at, t(103));
    }

    #[test]
    fn open_room_needs_no_passcode_check_room_with_passcode_requires_the_token() {
        // In this domain model, a caller that has not verified a passcode must
        // not be able to forge admission: the `PasscodeVerified` token is
        // produced only by openroom-app's verifier. Documented here as a
        // behaviour test of the open-room path; the closed-room path is
        // integration-tested in openroom-app where the verifier lives.
        let mut r = room();
        assert!(!r.has_passcode());
        join(&mut r, "a", 1).unwrap();
        assert_eq!(r.participants().len(), 2, "the host is already seated");
    }

    #[test]
    fn leave_then_state_updates_only_for_members() {
        let mut r = room();
        join(&mut r, "a", 1).unwrap();
        r.set_media_state(
            &hash("a"),
            MediaState {
                mic_muted: true,
                camera_off: false,
            },
        )
        .unwrap();
        assert!(r.participant(&pid("a")).unwrap().media.mic_muted);
        assert_eq!(
            r.set_media_state(&hash("ghost"), MediaState::default()),
            Err(RoomError::NotJoined)
        );
        r.leave(&hash("a"), t(104)).unwrap();
        assert!(matches!(
            r.leave(&hash("a"), t(104)),
            Err(RoomError::NotJoined)
        ));
    }

    #[test]
    fn end_is_final_and_host_only() {
        let mut r = room();
        assert_eq!(r.end(&hash("intruder")), Err(RoomError::Refused));
        r.end(&hash("host")).unwrap();
        assert_eq!(r.state(), RoomState::Ended);
        assert_eq!(r.ended_by(), Some(EndReason::Host));
        assert_eq!(r.end(&hash("host")), Err(RoomError::RoomEnded));
        let mut r2 = room();
        r2.end(&hash("host")).unwrap();
        assert!(matches!(
            r2.join(
                hash("a"),
                pid("a"),
                DisplayName::new("a").unwrap(),
                PasscodeVerified,
                t(2)
            ),
            Err(RoomError::RoomEnded)
        ));
    }

    #[test]
    fn passcode_hash_is_carried_not_created() {
        let r = create(
            "r2",
            "h",
            Some(PasswordHash::from_phc("$argon2id$fake")),
            &limits(10),
            MuteMode::Strict,
            1,
        );
        assert!(r.has_passcode());
        assert!(r.passcode_hash().is_some());
    }

    // -- duration rule -------------------------------------------------------

    #[test]
    fn the_deadline_is_fixed_at_creation_from_the_creators_plan() {
        let r = create(
            "r",
            "h",
            None,
            &timed_limits(10, 30 * 3600),
            MuteMode::Strict,
            1_000,
        );
        assert_eq!(r.deadline(), Some(t(1_000 + 30 * 3600)));
        assert_eq!(
            r.time_left(t(1_000 + 3600)),
            Some(Duration::from_secs(29 * 3600))
        );
        // A plan without a duration means no server-side cap at all.
        let open = room();
        assert_eq!(open.deadline(), None);
        assert_eq!(open.time_left(t(9_999_999)), None);
    }

    #[test]
    fn time_left_floors_at_zero_and_expiry_is_idempotent() {
        let mut r = create("r", "h", None, &timed_limits(10, 60), MuteMode::Strict, 0);
        assert_eq!(r.time_left(t(120)), Some(Duration::ZERO));
        assert!(!r.expire_if_due(t(59)), "not yet");
        assert!(r.expire_if_due(t(60)), "at the deadline");
        assert_eq!(r.state(), RoomState::Ended);
        assert_eq!(r.ended_by(), Some(EndReason::Expired));
        assert!(!r.expire_if_due(t(61)), "one expiry, not one per tick");
    }

    #[test]
    fn a_join_between_ticks_cannot_enter_an_overdue_room() {
        let mut r = create("r", "h", None, &timed_limits(10, 60), MuteMode::Strict, 0);
        // No ticker has run: the admission path itself must refuse.
        assert!(matches!(
            join(&mut r, "late", 61),
            Err(RoomError::RoomEnded)
        ));
        assert_eq!(r.ended_by(), Some(EndReason::Expired));
    }

    #[test]
    fn an_abandoned_room_ends_after_the_idle_time_and_a_seated_one_does_not() {
        let mut r = room();
        join(&mut r, "guest", 110).unwrap();
        // Seats present: the idle rule is about emptiness, not silence.
        assert!(!r.expire_if_idle(t(10 * 3600), Duration::from_secs(3600)));
        assert_eq!(r.empty_since(), None);

        r.leave(&hash("host"), t(200)).unwrap();
        r.leave(&hash("guest"), t(210)).unwrap();
        assert_eq!(r.empty_since(), Some(t(210)));
        assert!(
            !r.expire_if_idle(t(210 + 3599), Duration::from_secs(3600)),
            "one second short of the window"
        );
        assert!(r.expire_if_idle(t(210 + 3600), Duration::from_secs(3600)));
        assert_eq!(r.ended_by(), Some(EndReason::Idle));
        // Idempotent, and a zero window means "never".
        assert!(!r.expire_if_idle(t(999_999), Duration::from_secs(3600)));

        let mut never = room();
        never.leave(&hash("host"), t(0)).unwrap();
        assert!(!never.expire_if_idle(t(10_000_000), Duration::ZERO));

        // Someone coming back clears the clock rather than inheriting it.
        let mut back = room();
        back.leave(&hash("host"), t(0)).unwrap();
        join(&mut back, "host", 500).unwrap();
        assert_eq!(back.empty_since(), None);
    }

    // -- lock ---------------------------------------------------------------

    #[test]
    fn lock_blocks_new_people_but_not_the_host() {
        let mut r = seated();
        r.set_locked(&hash("host"), true).unwrap();
        assert!(r.locked());
        assert!(matches!(
            join(&mut r, "newcomer", 104),
            Err(RoomError::Locked)
        ));
        // The host may re-enter their own locked room (reconnect).
        r.leave(&hash("host"), t(105)).unwrap();
        join(&mut r, "host", 105).unwrap();
        assert_eq!(r.role_of(&hash("host")), Some(Role::Host));
        // Unlocking reopens it.
        r.set_locked(&hash("host"), false).unwrap();
        join(&mut r, "newcomer", 106).unwrap();
    }

    #[test]
    fn lock_is_host_or_co_host_only() {
        let mut r = seated();
        r.set_co_host(&hash("host"), &pid("guest"), true).unwrap();
        r.set_locked(&hash("guest"), true).unwrap();
        assert!(r.locked());
        assert_eq!(
            r.set_locked(&hash("guest2"), false),
            Err(RoomError::NotPermitted { action: "lock" })
        );
        assert_eq!(
            r.set_locked(&hash("stranger"), false),
            Err(RoomError::NotPermitted { action: "lock" })
        );
    }

    // -- moderation matrix ---------------------------------------------------

    #[test]
    fn a_host_mute_survives_the_participants_own_media_update() {
        // The mute is enforced, not advisory: the muted client's own
        // MediaState update (the path a client that ignored the mute message
        // would take) cannot raise the mic again. Leaving the room is the
        // reset — a rejoin starts fresh.
        let mut r = seated();
        r.mute(&hash("host"), &pid("guest")).unwrap();
        assert!(r.participant(&pid("guest")).unwrap().host_muted);

        r.set_media_state(
            &hash("guest"),
            MediaState {
                mic_muted: false,
                camera_off: true,
            },
        )
        .unwrap();
        let p = r.participant(&pid("guest")).unwrap();
        assert!(p.media.mic_muted, "host mute is not self-clearable");
        assert!(p.media.camera_off, "the camera part is still theirs");

        // A participant nobody muted can say whatever they like.
        r.set_media_state(
            &hash("guest2"),
            MediaState {
                mic_muted: true,
                camera_off: false,
            },
        )
        .unwrap();
        assert!(!r.participant(&pid("guest2")).unwrap().host_muted);

        // Leave and rejoin: fresh participant, the old host mute is gone.
        r.leave(&hash("guest"), t(110)).unwrap();
        join(&mut r, "guest", 110).unwrap();
        let p = r.participant(&pid("guest")).unwrap();
        assert!(!p.host_muted);
        assert!(!p.media.mic_muted);
    }

    #[test]
    fn the_host_can_release_a_mute_and_the_permission_matrix_still_applies() {
        // ADR-0018 names "the host releases it" as the way a strict mute ends;
        // this is that release. It clears only the host flag: the roster's mic
        // flag stays down and the guest unmutes themselves, because a host
        // action must not open someone's microphone for them (ADR-0018's
        // consent rule).
        let mut r = create("r1", "host", None, &limits(10), MuteMode::Strict, 100);
        join(&mut r, "guest", 102).unwrap();
        join(&mut r, "guest2", 103).unwrap();
        r.mute(&hash("host"), &pid("guest")).unwrap();
        assert!(r.participant(&pid("guest")).unwrap().host_muted);

        r.release(&hash("host"), &pid("guest")).unwrap();
        let p = r.participant(&pid("guest")).unwrap();
        assert!(!p.host_muted, "the host's mute was released");
        assert!(
            p.media.mic_muted,
            "the release left the mic down: the participant unmutes themselves"
        );
        // Now the guest's own state is theirs again, even in strict mode: the
        // self-unmute is what actually opens the mic.
        r.set_media_state(
            &hash("guest"),
            MediaState {
                mic_muted: false,
                camera_off: false,
            },
        )
        .unwrap();
        assert!(!r.participant(&pid("guest")).unwrap().media.mic_muted);

        // The matrix is the same one `mute` uses: a guest may not release, and a
        // co-host may act on a guest but not on the host.
        r.mute(&hash("host"), &pid("guest2")).unwrap();
        assert_eq!(
            r.release(&hash("guest"), &pid("guest2")),
            Err(RoomError::NotPermitted { action: "release" })
        );
        assert_eq!(
            r.release(&hash("guest"), &pid("host")),
            Err(RoomError::NotPermitted { action: "release" })
        );

        // An ended room refuses the action, like every other moderation call.
        r.end(&hash("host")).unwrap();
        assert_eq!(
            r.release(&hash("host"), &pid("guest2")),
            Err(RoomError::RoomEnded)
        );
    }

    #[test]
    fn allow_is_the_default_mute_mode() {
        // ADR-0018: the product default is the usual meeting-app rule; strict
        // is the opt-in. The HTTP layer's absent-field default is proved in
        // the smoke test; this pins the domain's own default.
        assert_eq!(MuteMode::default(), MuteMode::Allow);
        assert_eq!(MuteMode::default().as_str(), "allow");
    }

    #[test]
    fn an_allow_mode_room_accepts_the_participants_own_unmute() {
        // ADR-0018: the host's mute still lands — the roster says down and
        // the audio gate is on — but in allow mode the guest may take their
        // mic back, and the flag the gate follows is cleared with it.
        let mut r = create("r1", "host", None, &limits(10), MuteMode::Allow, 100);
        join(&mut r, "guest", 102).unwrap();
        r.mute(&hash("host"), &pid("guest")).unwrap();
        let p = r.participant(&pid("guest")).unwrap();
        assert!(p.media.mic_muted && p.host_muted);

        r.set_media_state(
            &hash("guest"),
            MediaState {
                mic_muted: false,
                camera_off: false,
            },
        )
        .unwrap();
        let p = r.participant(&pid("guest")).unwrap();
        assert!(!p.media.mic_muted, "the guest's unmute is accepted");
        assert!(
            !p.host_muted,
            "clearing the flag is what releases the media-plane gate"
        );

        // The host may mute again; the mode does not disable the control.
        r.mute(&hash("host"), &pid("guest")).unwrap();
        assert!(r.participant(&pid("guest")).unwrap().media.mic_muted);
    }

    #[test]
    fn the_mute_mode_round_trips_through_the_snapshot() {
        let r = create("r1", "host", None, &limits(10), MuteMode::Allow, 100);
        assert_eq!(Room::restore(r.snapshot()).mute_mode(), MuteMode::Allow);
    }

    #[test]
    fn host_may_moderate_everyone_else() {
        let mut r = seated();
        r.mute(&hash("host"), &pid("guest")).unwrap();
        assert!(r.participant(&pid("guest")).unwrap().media.mic_muted);
        r.set_co_host(&hash("host"), &pid("guest2"), true).unwrap();
        r.mute(&hash("host"), &pid("guest2")).unwrap();
        r.remove(&hash("host"), &pid("guest2")).unwrap();
        assert!(r.participant(&pid("guest2")).is_none());
    }

    #[test]
    fn a_removed_member_cannot_rejoin_until_allowed_back() {
        let mut r = seated();
        r.remove(&hash("host"), &pid("guest")).unwrap();
        assert!(r.participant(&pid("guest")).is_none());

        // The tombstone, not the lock or the cap, is what refuses them: an
        // open, unlocked, half-empty room still says no.
        assert_eq!(
            join(&mut r, "guest", 110),
            Err(RoomError::Removed),
            "a removed member must not be re-admitted with the credential they were removed with"
        );

        // The host's explicit allow-back clears it, and the rejoin is a fresh
        // guest seat (the seat ended with the removal — ADR-0016's rule).
        r.allow_back(&hash("host"), &pid("guest")).unwrap();
        join(&mut r, "guest", 120).unwrap();
        let p = r.participant(&pid("guest")).unwrap();
        assert_eq!(p.role, Role::Guest);
        assert!(!p.host_muted, "a fresh seat, not the old one");
    }

    #[test]
    fn a_tombstone_is_a_credential_digest_so_a_new_token_is_a_new_person() {
        // The honest limit of anonymous mode, pinned so it cannot be mistaken
        // for a ban: removal refuses the credential that was removed. A client
        // that throws its token away and joins again is a new participant.
        // Account mode is what makes a removal stick to a person; this is on
        // the before-public list.
        let mut r = seated();
        r.remove(&hash("host"), &pid("guest")).unwrap();
        assert!(matches!(
            join(&mut r, "guest", 110),
            Err(RoomError::Removed)
        ));
        // A different credential under a different public id is admitted.
        join(&mut r, "guest-again", 111).unwrap();
        assert!(r.participant(&pid("guest-again")).is_some());
    }

    #[test]
    fn a_tombstone_survives_the_snapshot_and_carries_both_halves() {
        let mut r = seated();
        r.remove(&hash("host"), &pid("guest")).unwrap();
        let restored = Room::restore(r.snapshot());
        assert_eq!(restored.snapshot().removed.len(), 1);
        assert_eq!(restored.snapshot().removed[0].id, pid("guest"));
        assert_eq!(restored.snapshot().removed[0].token, hash("guest"));
        // The restored room still refuses that credential.
        let mut restored = restored;
        assert!(matches!(
            join(&mut restored, "guest", 110),
            Err(RoomError::Removed)
        ));
    }

    #[test]
    fn allow_back_is_host_only_and_names_unknown_targets() {
        let mut r = seated();
        r.remove(&hash("host"), &pid("guest")).unwrap();

        // A co-host may remove guests but may not clear a removal (ADR-0017:
        // host action, explicitly).
        r.set_co_host(&hash("host"), &pid("guest2"), true).unwrap();
        assert_eq!(
            r.allow_back(&hash("guest2"), &pid("guest")),
            Err(RoomError::NotPermitted {
                action: "allow back"
            })
        );

        // Allowing back someone who was never removed is an input error, not
        // a silent success.
        assert_eq!(
            r.allow_back(&hash("host"), &pid("never_there")),
            Err(RoomError::NoSuchParticipant)
        );
        assert!(r.participant(&pid("never_there")).is_none());
    }

    #[test]
    fn co_host_may_moderate_guests_only() {
        let mut r = seated();
        r.set_co_host(&hash("host"), &pid("guest"), true).unwrap();
        let cohost = hash("guest");
        // Guest: allowed.
        r.mute(&cohost, &pid("guest2")).unwrap();
        // Host: forbidden.
        assert_eq!(
            r.mute(&cohost, &pid("host")),
            Err(RoomError::NotPermitted { action: "mute" })
        );
        // Another co-host: forbidden.
        r.set_co_host(&hash("host"), &pid("guest2"), true).unwrap();
        assert_eq!(
            r.mute(&cohost, &pid("guest2")),
            Err(RoomError::NotPermitted { action: "mute" })
        );
        assert_eq!(
            r.remove(&cohost, &pid("guest2")),
            Err(RoomError::NotPermitted { action: "remove" })
        );
        // Demoted to guest by the host, the same target becomes moderatable.
        r.set_co_host(&hash("host"), &pid("guest2"), false).unwrap();
        r.remove(&cohost, &pid("guest2")).unwrap();
        assert!(r.participant(&pid("guest2")).is_none());
    }

    #[test]
    fn guests_may_not_moderate_anyone_and_missing_targets_are_named() {
        let mut r = seated();
        let g = hash("guest");
        assert_eq!(
            r.mute(&g, &pid("guest2")),
            Err(RoomError::NotPermitted { action: "mute" })
        );
        assert_eq!(
            r.remove(&g, &pid("host")),
            Err(RoomError::NotPermitted { action: "remove" })
        );
        assert_eq!(
            r.mute(&hash("host"), &pid("ghost")),
            Err(RoomError::NoSuchParticipant)
        );
        assert_eq!(
            r.mute(&hash("stranger"), &pid("guest")),
            Err(RoomError::NotJoined)
        );
    }

    // -- screen share -------------------------------------------------

    #[test]
    fn the_default_policy_lets_everyone_share_and_the_slot_is_single() {
        let mut r = seated();
        assert_eq!(r.share_policy(), SharePolicy::All);
        assert!(r.presenter().is_none());

        let guest = hash("guest");
        assert_eq!(r.start_share(&guest).unwrap(), pid("guest"));
        assert_eq!(r.presenter(), Some(&pid("guest")));
        // Retrying one's own start is idempotent, so a reload or a lost response
        // does not turn the presenter into their own conflict.
        assert_eq!(r.start_share(&guest).unwrap(), pid("guest"));

        // A second person is refused with the presenter's *name*, not preempted.
        let guest2 = hash("guest2");
        assert_eq!(
            r.start_share(&guest2),
            Err(RoomError::PresenterBusy {
                name: "guest".into()
            })
        );
        assert_eq!(r.presenter(), Some(&pid("guest")));

        // The presenter may always stop their own.
        r.stop_share(&guest, &pid("guest")).unwrap();
        assert!(r.presenter().is_none());
        // Stopping a share that is not there is refused as a stale target, not
        // reported as done.
        assert_eq!(
            r.stop_share(&guest2, &pid("guest")),
            Err(RoomError::NoSuchParticipant)
        );
    }

    #[test]
    fn a_host_only_policy_blocks_guests_but_not_the_host_or_a_cohost() {
        let mut r = seated();
        r.set_co_host(&hash("host"), &pid("guest"), true).unwrap();
        r.set_share_policy(&hash("host"), SharePolicy::HostOnly)
            .unwrap();
        assert_eq!(r.share_policy(), SharePolicy::HostOnly);

        assert!(!r.may_share(&hash("guest2")));
        assert_eq!(
            r.start_share(&hash("guest2")),
            Err(RoomError::NotPermitted {
                action: "share screen"
            })
        );
        // The host and a co-host are moderators and may still share.
        assert!(r.may_share(&hash("guest")));
        r.start_share(&hash("guest")).unwrap();
        assert_eq!(r.presenter(), Some(&pid("guest")));

        // Reopening the policy lets a guest share again once the slot is free.
        r.stop_share(&hash("guest"), &pid("guest")).unwrap();
        r.set_share_policy(&hash("host"), SharePolicy::All).unwrap();
        assert!(r.may_share(&hash("guest2")));
    }

    #[test]
    fn changing_the_policy_is_host_or_cohost_only() {
        let mut r = seated();
        assert_eq!(
            r.set_share_policy(&hash("guest"), SharePolicy::HostOnly),
            Err(RoomError::NotPermitted {
                action: "change share policy"
            })
        );
        r.set_co_host(&hash("host"), &pid("guest"), true).unwrap();
        r.set_share_policy(&hash("guest"), SharePolicy::HostOnly)
            .unwrap();
        assert_eq!(r.share_policy(), SharePolicy::HostOnly);
    }

    #[test]
    fn narrowing_the_policy_does_not_evict_the_presenter() {
        let mut r = seated();
        let guest = hash("guest");
        r.start_share(&guest).unwrap();
        // A guest is presenting; narrowing must not silently cut them off. The
        // host stops that explicitly, if they mean to.
        r.set_share_policy(&hash("host"), SharePolicy::HostOnly)
            .unwrap();
        assert_eq!(r.presenter(), Some(&pid("guest")));
    }

    #[test]
    fn a_presenter_keeps_the_slot_when_retrying_after_the_policy_narrows() {
        let mut r = seated();
        let guest = hash("guest");
        r.start_share(&guest).unwrap();
        r.set_share_policy(&hash("host"), SharePolicy::HostOnly)
            .unwrap();
        // The retry is checked before the policy: the guest already holds the
        // slot that narrowing did not take away, so a lost-response retry must
        // not be refused by the rule it already passed.
        assert_eq!(r.start_share(&guest).unwrap(), pid("guest"));
        assert_eq!(r.presenter(), Some(&pid("guest")));
    }

    #[test]
    fn stopping_someone_elses_share_follows_the_moderation_matrix() {
        let mut r = seated();
        r.set_co_host(&hash("host"), &pid("guest"), true).unwrap();
        let cohost = hash("guest");
        let guest2 = hash("guest2");

        // Co-host may stop a guest.
        r.start_share(&guest2).unwrap();
        r.stop_share(&cohost, &pid("guest2")).unwrap();
        assert!(r.presenter().is_none());

        // Co-host may not stop the host.
        r.start_share(&hash("host")).unwrap();
        assert_eq!(
            r.stop_share(&cohost, &pid("host")),
            Err(RoomError::NotPermitted {
                action: "stop screen share"
            })
        );

        // A guest may not stop anyone but themselves.
        r.stop_share(&hash("host"), &pid("host")).unwrap();
        r.start_share(&cohost).unwrap();
        assert_eq!(
            r.stop_share(&guest2, &pid("guest")),
            Err(RoomError::NotPermitted {
                action: "stop screen share"
            })
        );
        // Host may stop anyone.
        r.stop_share(&hash("host"), &pid("guest")).unwrap();
        assert!(r.presenter().is_none());
    }

    #[test]
    fn leaving_removing_or_ending_the_room_clears_the_presenter() {
        // Leave.
        let mut r = seated();
        r.start_share(&hash("guest")).unwrap();
        r.leave(&hash("guest"), t(110)).unwrap();
        assert!(r.presenter().is_none());

        // Remove.
        let mut r = seated();
        r.start_share(&hash("guest")).unwrap();
        r.remove(&hash("host"), &pid("guest")).unwrap();
        assert!(r.presenter().is_none());

        // End.
        let mut r = seated();
        r.start_share(&hash("guest")).unwrap();
        r.end(&hash("host")).unwrap();
        assert!(r.presenter().is_none());
    }

    #[test]
    fn share_state_round_trips_through_the_snapshot_and_heals_a_stale_presenter() {
        let mut r = seated();
        r.set_share_policy(&hash("host"), SharePolicy::HostOnly)
            .unwrap();
        r.start_share(&hash("host")).unwrap();
        let restored = Room::restore(r.snapshot());
        assert_eq!(restored.share_policy(), SharePolicy::HostOnly);
        assert_eq!(restored.presenter(), Some(&pid("host")));

        // A snapshot whose presenter is no longer seated loads as "nobody
        // sharing" rather than carrying a phantom Stage.
        let mut snap = r.snapshot();
        snap.participants.retain(|p| p.id != pid("host"));
        let healed = Room::restore(snap);
        assert!(healed.presenter().is_none());
    }

    #[test]
    fn a_host_cannot_moderate_themselves() {
        let mut r = seated();
        assert_eq!(
            r.mute(&hash("host"), &pid("host")),
            Err(RoomError::NotPermitted { action: "mute" })
        );
    }

    // -- host transfer and co-host ------------------------------------------

    #[test]
    fn transfer_host_is_host_only_and_demotes_the_old_host() {
        let mut r = seated();
        r.set_co_host(&hash("host"), &pid("guest"), true).unwrap();
        // A co-host cannot hand the meeting over.
        assert_eq!(
            r.transfer_host(&hash("guest"), &pid("guest2")),
            Err(RoomError::NotPermitted {
                action: "transfer host"
            })
        );
        r.transfer_host(&hash("host"), &pid("guest")).unwrap();
        assert_eq!(r.host(), &pid("guest"));
        assert_eq!(r.role_of(&hash("guest")), Some(Role::Host));
        assert_eq!(r.role_of(&hash("host")), Some(Role::CoHost));
        // The new host can end it; the old host, now a co-host, cannot.
        assert_eq!(
            r.end(&hash("host")),
            Err(RoomError::Refused),
            "only the host ends the meeting"
        );
        r.end(&hash("guest")).unwrap();
        // And the old credential is no longer the room's key: after a
        // transfer it cannot re-seat itself as host.
        assert_eq!(r.role_of(&hash("host")), Some(Role::CoHost));
    }

    #[test]
    fn host_transfer_needs_a_member_target() {
        let mut r = seated();
        assert_eq!(
            r.transfer_host(&hash("host"), &pid("ghost")),
            Err(RoomError::NoSuchParticipant)
        );
        assert_eq!(
            r.transfer_host(&hash("host"), &pid("host")),
            Err(RoomError::NotPermitted {
                action: "transfer host"
            })
        );
    }

    #[test]
    fn co_host_appointment_is_host_only_and_reversible() {
        let mut r = seated();
        r.set_co_host(&hash("host"), &pid("guest"), true).unwrap();
        assert_eq!(r.role_of(&hash("guest")), Some(Role::CoHost));
        // A co-host cannot appoint another co-host.
        assert_eq!(
            r.set_co_host(&hash("guest"), &pid("guest2"), true),
            Err(RoomError::NotPermitted {
                action: "appoint co-host"
            })
        );
        // ... nor appoint the host.
        assert_eq!(
            r.set_co_host(&hash("host"), &pid("host"), true),
            Err(RoomError::NotPermitted {
                action: "appoint co-host"
            })
        );
        // Dismissal restores the guest role and its absence of power.
        r.set_co_host(&hash("host"), &pid("guest"), false).unwrap();
        assert_eq!(r.role_of(&hash("guest")), Some(Role::Guest));
        assert_eq!(
            r.mute(&hash("guest"), &pid("guest2")),
            Err(RoomError::NotPermitted { action: "mute" })
        );
    }

    // -- persistence ---------------------------------------------------------

    #[test]
    fn a_snapshot_round_trips_every_rule_relevant_field() {
        let mut r = create(
            "r",
            "host",
            Some(PasswordHash::from_phc("$argon2id$fake")),
            &timed_limits(10, 3600),
            MuteMode::Strict,
            500,
        );
        join(&mut r, "guest", 502).unwrap();
        r.set_co_host(&hash("host"), &pid("guest"), true).unwrap();
        r.set_locked(&hash("host"), true).unwrap();
        r.mute(&hash("host"), &pid("guest")).unwrap();

        let restored = Room::restore(r.snapshot());
        assert_eq!(restored.state(), RoomState::Active);
        assert_eq!(restored.deadline(), Some(t(500 + 3600)));
        assert!(restored.locked());
        assert_eq!(restored.role_of(&hash("guest")), Some(Role::CoHost));
        assert!(restored.participant(&pid("guest")).unwrap().media.mic_muted);
        assert_eq!(restored.passcode_hash().unwrap().phc(), "$argon2id$fake");
    }

    // -- hand, speaking and chat --------------------------------------------

    #[test]
    fn hand_toggles_and_a_muted_mic_is_never_speaking() {
        let mut r = seated();
        // A fresh seat has its hand down and is not speaking.
        assert!(!r.participant(&pid("guest")).unwrap().hand_raised);
        assert!(!r.participant(&pid("guest")).unwrap().speaking);

        assert!(r.set_hand(&pid("guest"), true), "a change is news");
        assert!(r.participant(&pid("guest")).unwrap().hand_raised);
        assert!(!r.set_hand(&pid("guest"), true), "already up is not news");
        assert!(r.set_hand(&pid("guest"), false));

        assert!(r.set_speaking(&pid("guest"), true));
        assert!(r.participant(&pid("guest")).unwrap().speaking);

        // A host mute forces the flag down and refuses the client's claim: the
        // gate is closed, so the mic cannot be producing speech.
        r.mute(&hash("host"), &pid("guest")).unwrap();
        assert!(!r.participant(&pid("guest")).unwrap().speaking);
        assert!(
            !r.set_speaking(&pid("guest"), true),
            "a muted mic cannot be speaking"
        );

        // A self-mute through media state clears it too, and a later unmute can
        // speak again.
        assert!(r.set_speaking(&pid("guest2"), true));
        r.set_media_state(
            &hash("guest2"),
            MediaState {
                mic_muted: true,
                camera_off: false,
            },
        )
        .unwrap();
        assert!(!r.participant(&pid("guest2")).unwrap().speaking);
        r.set_media_state(
            &hash("guest2"),
            MediaState {
                mic_muted: false,
                camera_off: false,
            },
        )
        .unwrap();
        assert!(r.set_speaking(&pid("guest2"), true));

        // Unknown ids are a clean no-op, not an error.
        assert!(!r.set_hand(&pid("ghost"), true));
        assert!(!r.set_speaking(&pid("ghost"), true));
    }

    #[test]
    fn chat_uses_the_seat_for_the_author_and_the_ring_is_bounded() {
        let mut r = seated();
        assert!(r.chat_history().is_empty());

        let mut line = r.push_chat(&pid("guest"), "hello".to_string(), t(1000));
        assert_eq!(line.sender_id, pid("guest"));
        assert_eq!(line.sender_name.as_str(), "guest");
        assert_eq!(line.text, "hello");
        assert_eq!(line.sent_at_ms, 1_000_000, "t(1000) as ms");
        assert_eq!(line.msg_id, "m1");

        // Ids are monotonic even as the ring drops the oldest line.
        for i in 0..(CHAT_CAP + 5) {
            line = r.push_chat(&pid("guest"), format!("m{i}"), t(1001 + i as u64));
        }
        let history = r.chat_history();
        assert_eq!(history.len(), CHAT_CAP, "the ring is capped");
        assert_eq!(line.msg_id, "m206", "206 pushes, ids never reused");
        assert_eq!(history.last().unwrap().msg_id, line.msg_id);
        // 206 lines were pushed (hello + 205); the first six fell off, so the
        // oldest kept is "m5" and the first line is gone for good.
        assert_eq!(history.first().unwrap().text, "m5");
        assert!(history.iter().all(|l| l.text != "hello"));
        assert_eq!(history.last().unwrap().text, format!("m{}", CHAT_CAP + 4));
    }

    #[test]
    fn chat_and_participant_state_survive_the_snapshot() {
        let mut r = seated();
        r.set_hand(&pid("guest"), true);
        r.set_speaking(&pid("guest2"), true);
        r.push_chat(&pid("guest"), "persist me".to_string(), t(5));

        let restored = Room::restore(r.snapshot());
        assert!(restored.participant(&pid("guest")).unwrap().hand_raised);
        assert!(restored.participant(&pid("guest2")).unwrap().speaking);
        let history = restored.chat_history();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].text, "persist me");

        // A stored "speaking" while the mic is down is not a state the room can
        // hold: the reload normalises it. Mute first, then confirm the reloaded
        // room has cleared it.
        let mut muted = restored;
        muted.mute(&hash("host"), &pid("guest2")).unwrap();
        assert!(!muted.participant(&pid("guest2")).unwrap().speaking);
        let healed = Room::restore(muted.snapshot());
        assert!(
            !healed.participant(&pid("guest2")).unwrap().speaking,
            "a muted seat cannot stay speaking across a reload"
        );
    }
}
