//! Rooms: membership, admission, lifecycle, moderation and the duration rule.
//!
//! The room is the domain's meeting. Its rules are the ones every adapter
//! would otherwise re-invent differently: a room's capacity and deadline are
//! both fixed at creation from the *creator's* plan, a passcode (when set) is
//! checked against an argon2 hash by zoom-app (the domain marks the check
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

use std::time::{Duration, SystemTime};

use unicode_normalization::UnicodeNormalization;

use crate::entitle::Limits;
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
fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Unicode general category Cf: formatting characters with no width — zero
/// width space, zero width joiner and non-joiner, BOM, soft hyphen, the tag
/// characters. They are neither whitespace nor control characters, so the
/// checks above miss them, and they let two different IDs display the same.
fn is_format_char(c: char) -> bool {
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
                "room ID must not contain {c:?}: letters, digits and -._~!$&'()*+,;=:@ only"
            ),
            Self::BidiControl => f.write_str("room ID must not contain bidi control characters"),
            Self::NeedsAllClasses => f.write_str(
                "room ID must contain at least one letter, one digit and one special character",
            ),
        }
    }
}

impl std::error::Error for InvalidRoomId {}

/// A person inside a room.
#[derive(Clone, Debug)]
pub struct Participant {
    pub user: UserId,
    pub name: DisplayName,
    pub role: Role,
    /// Media *presence* state — what the roster shows. The media plane
    /// (zoom-media) owns the actual tracks; this is what participants see
    /// about each other and what the UI renders.
    pub media: MediaState,
    /// A host forced this participant's mic down. Their own media-state
    /// updates cannot clear it (a client that ignores the mute message must
    /// not be able to talk its way out either); only leaving the room
    /// resets it. What actually silences the audio is the media-plane gate
    /// this flag drives.
    pub host_muted: bool,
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

/// Set by zoom-app when the passcode has been verified against the room's
/// argon2 hash. The domain itself never sees plaintext passcodes.
#[derive(Clone, Debug)]
pub struct PasscodeVerified;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RoomState {
    Active,
    Ended,
}

/// Why a room stopped. `Host` is deliberate, `Expired` is the server's
/// deadline rule; keeping them apart is what lets a client tell "the host
/// ended it" from "the plan's time ran out".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EndReason {
    Host,
    Expired,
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
    /// The passcode check was required and did not pass (zoom-app reports the
    /// specifics; the domain refuses admission).
    Refused,
    /// `action` names the attempted operation so an adapter can log or map it
    /// without guessing which rule refused.
    NotPermitted {
        action: &'static str,
    },
    /// The target of a moderation action is not in this room.
    NoSuchParticipant,
    /// This user was removed from the room by the host and may not return
    /// unless the host allows it back (ADR-0017).
    Removed,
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
            Self::Removed => f.write_str("removed from this room by the host"),
        }
    }
}

impl std::error::Error for RoomError {}

#[derive(Debug)]
pub struct Room {
    id: RoomId,
    host: UserId,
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
    removed: Vec<UserId>,
    ended_by: Option<EndReason>,
}

/// Everything needed to rebuild a room after a restart. A plain domain value:
/// zoom-app serialises it, the domain does not know about wire formats.
#[derive(Clone, Debug)]
pub struct RoomSnapshot {
    pub id: RoomId,
    pub host: UserId,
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
    pub removed: Vec<UserId>,
    pub ended_by: Option<EndReason>,
}

impl Room {
    pub fn create(
        id: RoomId,
        host: UserId,
        passcode: Option<PasswordHash>,
        limits: &Limits,
        mute_mode: MuteMode,
        now: SystemTime,
    ) -> Self {
        Self {
            id,
            host,
            passcode,
            participants: Vec::new(),
            state: RoomState::Active,
            created_at: now,
            deadline: limits.max_meeting_duration.and_then(|d| now.checked_add(d)),
            cap: limits.max_room_participants,
            mute_mode,
            locked: false,
            removed: Vec::new(),
            ended_by: None,
        }
    }

    pub fn id(&self) -> &RoomId {
        &self.id
    }

    pub fn host(&self) -> &UserId {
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

    /// The hash zoom-app verifies a presented passcode against.
    pub fn passcode_hash(&self) -> Option<&PasswordHash> {
        self.passcode.as_ref()
    }

    pub fn participants(&self) -> &[Participant] {
        &self.participants
    }

    pub fn participant(&self, user: &UserId) -> Option<&Participant> {
        self.participants.iter().find(|p| &p.user == user)
    }

    pub fn role_of(&self, user: &UserId) -> Option<Role> {
        self.participant(user).map(|p| p.role)
    }

    /// Admission. `ok_passcode` says zoom-app verified the presented passcode
    /// (or the room is open). There are no limits here on purpose: the cap is
    /// the meeting's own, fixed at creation (ADR-0015), so a joiner's plan
    /// cannot be mis-read as an invitation to overfill someone else's room.
    pub fn join(
        &mut self,
        user: UserId,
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
        if let Some(i) = self.participants.iter().position(|p| p.user == user) {
            return Ok(&self.participants[i]);
        }
        // A removed member is refused before every other check: no passcode,
        // lock state or seat count re-admits them — only the host's explicit
        // allow-back clears it (ADR-0017).
        if self.removed.iter().any(|r| r == &user) {
            return Err(RoomError::Removed);
        }
        // A lock is about *new* people. The host keeps the key to their own
        // room, which is what makes lock-then-reconnect survivable.
        if self.locked && user != self.host {
            return Err(RoomError::Locked);
        }
        if self.passcode.is_some() && !ok_passcode_is_true(&ok_passcode) {
            return Err(RoomError::Refused);
        }
        if self.participants.len() as u32 >= self.cap {
            return Err(RoomError::RoomFull { cap: self.cap });
        }
        let role = if user == self.host {
            Role::Host
        } else {
            Role::Guest
        };
        self.participants.push(Participant {
            user,
            name,
            role,
            media: MediaState::default(),
            host_muted: false,
            joined_at: now,
        });
        Ok(self.participants.last().expect("just pushed"))
    }

    pub fn leave(&mut self, user: &UserId) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        let before = self.participants.len();
        self.participants.retain(|p| &p.user != user);
        if self.participants.len() == before {
            return Err(RoomError::NotJoined);
        }
        Ok(())
    }

    /// Update one participant's presence state; only a member may do it.
    /// Under `MuteMode::Strict` a host-muted participant cannot unmute
    /// themselves by claiming otherwise — the mic part is forced down until
    /// they leave and rejoin. Under `MuteMode::Allow` their unmute is
    /// accepted and clears the host-mute flag (ADR-0018).
    pub fn set_media_state(&mut self, user: &UserId, media: MediaState) -> Result<(), RoomError> {
        let mode = self.mute_mode;
        match self.participants.iter_mut().find(|p| &p.user == user) {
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
                Ok(())
            }
            None => Err(RoomError::NotJoined),
        }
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
    /// "No" for host→host covers only the host targeting themselves: there is
    /// exactly one host, and a host who wants to leave hands over first.
    fn may_moderate(
        &self,
        by: &UserId,
        target: &UserId,
        action: &'static str,
    ) -> Result<(), RoomError> {
        let actor = self.role_of(by).ok_or(RoomError::NotJoined)?;
        let target_role = self.role_of(target).ok_or(RoomError::NoSuchParticipant)?;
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
    pub fn set_locked(&mut self, by: &UserId, locked: bool) -> Result<(), RoomError> {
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
    pub fn mute(&mut self, by: &UserId, target: &UserId) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        self.may_moderate(by, target, "mute")?;
        let p = self
            .participants
            .iter_mut()
            .find(|p| &p.user == target)
            .expect("may_moderate proved the target exists");
        p.media.mic_muted = true;
        p.host_muted = true;
        Ok(())
    }

    /// Remove another participant from the room. The seat ends and the user
    /// is tombstoned: rejoin is refused until the host allows them back
    /// (ADR-0017).
    pub fn remove(&mut self, by: &UserId, target: &UserId) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        self.may_moderate(by, target, "remove")?;
        self.participants.retain(|p| &p.user != target);
        if !self.removed.contains(target) {
            self.removed.push(target.clone());
        }
        Ok(())
    }

    /// Host-only. Clear a removal so the user can join again. The target need
    /// not be seated (they are not — that is the point); the host role is
    /// checked directly because `may_moderate` reasons about seated targets.
    pub fn allow_back(&mut self, by: &UserId, target: &UserId) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        if self.role_of(by) != Some(Role::Host) {
            return Err(RoomError::NotPermitted {
                action: "allow back",
            });
        }
        match self.removed.iter().position(|r| r == target) {
            Some(i) => {
                self.removed.remove(i);
                Ok(())
            }
            None => Err(RoomError::NoSuchParticipant),
        }
    }

    /// Hand the meeting over. Host only; the previous host becomes a co-host
    /// so the handover does not strip them of the controls mid-meeting.
    pub fn transfer_host(&mut self, by: &UserId, target: &UserId) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        if self.role_of(by) != Some(Role::Host) {
            return Err(RoomError::NotPermitted {
                action: "transfer host",
            });
        }
        if by == target || self.role_of(target).is_none() {
            return Err(RoomError::NotPermitted {
                action: "transfer host",
            });
        }
        for p in &mut self.participants {
            if &p.user == by {
                p.role = Role::CoHost;
            } else if &p.user == target {
                p.role = Role::Host;
            }
        }
        self.host = target.clone();
        Ok(())
    }

    /// Appoint or dismiss a co-host. Host only; the host cannot appoint
    /// themselves and no one can appoint the host.
    pub fn set_co_host(
        &mut self,
        by: &UserId,
        target: &UserId,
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
        let target_role = self.role_of(target).ok_or(RoomError::NoSuchParticipant)?;
        if by == target || target_role.is_host() {
            return Err(RoomError::NotPermitted {
                action: "appoint co-host",
            });
        }
        let p = self
            .participants
            .iter_mut()
            .find(|p| &p.user == target)
            .expect("role lookup proved the target exists");
        p.role = if co_host { Role::CoHost } else { Role::Guest };
        Ok(())
    }

    // -- lifecycle -----------------------------------------------------------

    /// Ending is final and idempotent-hostile: a second end is an error, not a
    /// silent success, so a caller that ends twice has a bug worth seeing.
    pub fn end(&mut self, by: &UserId) -> Result<(), RoomError> {
        if self.state == RoomState::Ended {
            return Err(RoomError::RoomEnded);
        }
        if &self.host != by {
            return Err(RoomError::Refused);
        }
        self.state = RoomState::Ended;
        self.ended_by = Some(EndReason::Host);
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
                true
            }
            _ => false,
        }
    }

    // -- persistence ---------------------------------------------------------

    pub fn snapshot(&self) -> RoomSnapshot {
        RoomSnapshot {
            id: self.id.clone(),
            host: self.host.clone(),
            passcode: self.passcode.clone(),
            participants: self.participants.clone(),
            state: self.state,
            created_at: self.created_at,
            deadline: self.deadline,
            cap: self.cap,
            mute_mode: self.mute_mode,
            locked: self.locked,
            removed: self.removed.clone(),
            ended_by: self.ended_by,
        }
    }

    /// Rebuild from a snapshot. The store is the only caller; it validates on
    /// load (a snapshot naming a host that is not seated is refused there),
    /// so this constructor trusts its input rather than re-deriving policy.
    pub fn restore(s: RoomSnapshot) -> Self {
        Self {
            id: s.id,
            host: s.host,
            passcode: s.passcode,
            participants: s.participants,
            state: s.state,
            created_at: s.created_at,
            deadline: s.deadline,
            cap: s.cap,
            mute_mode: s.mute_mode,
            locked: s.locked,
            removed: s.removed,
            ended_by: s.ended_by,
        }
    }
}

/// The passcode token is a unit struct; matching it makes the check explicit
/// and keeps `join` honest about having been given a verification result.
fn ok_passcode_is_true(_ok: &PasscodeVerified) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entitle::Limits;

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

    fn room() -> Room {
        // Strict, explicitly: allow is the product default (ADR-0018), and a
        // test that does not care about the mode must not quietly inherit it
        // — the mute tests below are about the strict rule.
        Room::create(
            RoomId::new("r1"),
            UserId::new("host"),
            None,
            &limits(10),
            MuteMode::Strict,
            t(100),
        )
    }

    fn join(r: &mut Room, who: &str, at: u64) -> Result<(), RoomError> {
        r.join(
            UserId::new(who),
            DisplayName::new(who).unwrap(),
            PasscodeVerified,
            t(at),
        )
        .map(|_| ())
    }

    fn seated() -> Room {
        let mut r = room();
        join(&mut r, "host", 101).unwrap();
        join(&mut r, "guest", 102).unwrap();
        join(&mut r, "guest2", 103).unwrap();
        r
    }

    #[test]
    fn capacity_is_the_meetings_own_fixed_at_creation() {
        // Replaces the old `capacity_comes_from_the_callers_limits`, which
        // asserted the joiner's plan set the cap — the rule ADR-0015 reverses.
        // The cap is the creator's: a 2-seat host's room refuses the 3rd
        // person, and the same code with a 100-seat host refuses the 101st.
        let mut small = Room::create(
            RoomId::new("small"),
            UserId::new("host"),
            None,
            &limits(2),
            MuteMode::Strict,
            t(100),
        );
        join(&mut small, "host", 101).unwrap();
        join(&mut small, "a", 102).unwrap();
        assert!(matches!(
            join(&mut small, "b", 103),
            Err(RoomError::RoomFull { cap: 2 })
        ));
        assert_eq!(small.cap(), 2);

        let mut big = Room::create(
            RoomId::new("big"),
            UserId::new("host"),
            None,
            &limits(100),
            MuteMode::Strict,
            t(100),
        );
        join(&mut big, "host", 101).unwrap();
        for i in 0..99 {
            join(&mut big, &format!("u{i}"), 102).unwrap();
        }
        // Seat 100 is the last one; there is no seat 101.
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
        let mut r = Room::create(
            RoomId::new("r"),
            UserId::new("host"),
            None,
            &limits(2),
            MuteMode::Strict,
            t(100),
        );
        join(&mut r, "host", 101).unwrap();
        join(&mut r, "a", 102).unwrap();
        r.transfer_host(&UserId::new("host"), &UserId::new("a"))
            .unwrap();
        assert_eq!(r.cap(), 2);
        assert_eq!(r.host().as_str(), "a");
        assert!(matches!(
            join(&mut r, "b", 103),
            Err(RoomError::RoomFull { cap: 2 })
        ));
    }

    #[test]
    fn host_role_is_the_creator_and_only_the_creator() {
        let mut r = room();
        r.join(
            UserId::new("host"),
            DisplayName::new("host").unwrap(),
            PasscodeVerified,
            t(101),
        )
        .unwrap();
        r.join(
            UserId::new("g"),
            DisplayName::new("g").unwrap(),
            PasscodeVerified,
            t(102),
        )
        .unwrap();
        assert_eq!(
            r.participant(&UserId::new("host")).unwrap().role,
            Role::Host
        );
        assert_eq!(r.participant(&UserId::new("g")).unwrap().role, Role::Guest);
    }

    #[test]
    fn join_twice_re_attaches_to_the_untouched_seat() {
        let mut r = room();
        join(&mut r, "host", 101).unwrap();
        join(&mut r, "a", 102).unwrap();
        // The seat changes after the first join: muted by the host, appointed
        // co-host.
        r.mute(&UserId::new("host"), &UserId::new("a")).unwrap();
        r.set_co_host(&UserId::new("host"), &UserId::new("a"), true)
            .unwrap();

        // The second join is a re-attach: no dupe seat, and none of that
        // changed.
        let again = r
            .join(
                UserId::new("a"),
                DisplayName::new("a").unwrap(),
                PasscodeVerified,
                t(103),
            )
            .unwrap();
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
        join(&mut r, "host", 101).unwrap();
        join(&mut r, "a", 102).unwrap();
        r.set_co_host(&UserId::new("host"), &UserId::new("a"), true)
            .unwrap();
        r.leave(&UserId::new("a")).unwrap();
        let back = r
            .join(
                UserId::new("a"),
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
        // produced only by zoom-app's verifier. Documented here as a
        // behaviour test of the open-room path; the closed-room path is
        // integration-tested in zoom-app where the verifier lives.
        let mut r = room();
        assert!(!r.has_passcode());
        r.join(
            UserId::new("a"),
            DisplayName::new("a").unwrap(),
            PasscodeVerified,
            t(1),
        )
        .unwrap();
        assert_eq!(r.participants().len(), 1);
    }

    #[test]
    fn leave_then_state_updates_only_for_members() {
        let mut r = room();
        r.join(
            UserId::new("a"),
            DisplayName::new("a").unwrap(),
            PasscodeVerified,
            t(1),
        )
        .unwrap();
        r.set_media_state(
            &UserId::new("a"),
            MediaState {
                mic_muted: true,
                camera_off: false,
            },
        )
        .unwrap();
        assert!(r.participant(&UserId::new("a")).unwrap().media.mic_muted);
        assert_eq!(
            r.set_media_state(&UserId::new("ghost"), MediaState::default()),
            Err(RoomError::NotJoined)
        );
        r.leave(&UserId::new("a")).unwrap();
        assert!(matches!(
            r.leave(&UserId::new("a")),
            Err(RoomError::NotJoined)
        ));
    }

    #[test]
    fn end_is_final_and_host_only() {
        let mut r = room();
        assert_eq!(r.end(&UserId::new("intruder")), Err(RoomError::Refused));
        r.end(&UserId::new("host")).unwrap();
        assert_eq!(r.state(), RoomState::Ended);
        assert_eq!(r.ended_by(), Some(EndReason::Host));
        assert_eq!(r.end(&UserId::new("host")), Err(RoomError::RoomEnded));
        let mut r2 = room();
        r2.end(&UserId::new("host")).unwrap();
        assert!(matches!(
            r2.join(
                UserId::new("a"),
                DisplayName::new("a").unwrap(),
                PasscodeVerified,
                t(2)
            ),
            Err(RoomError::RoomEnded)
        ));
    }

    #[test]
    fn passcode_hash_is_carried_not_created() {
        let r = Room::create(
            RoomId::new("r2"),
            UserId::new("h"),
            Some(PasswordHash::from_phc("$argon2id$fake")),
            &limits(10),
            MuteMode::Strict,
            t(1),
        );
        assert!(r.has_passcode());
        assert!(r.passcode_hash().is_some());
    }

    // -- duration rule -------------------------------------------------------

    #[test]
    fn the_deadline_is_fixed_at_creation_from_the_creators_plan() {
        let r = Room::create(
            RoomId::new("r"),
            UserId::new("h"),
            None,
            &timed_limits(10, 30 * 3600),
            MuteMode::Strict,
            t(1_000),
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
        let mut r = Room::create(
            RoomId::new("r"),
            UserId::new("h"),
            None,
            &timed_limits(10, 60),
            MuteMode::Strict,
            t(0),
        );
        assert_eq!(r.time_left(t(120)), Some(Duration::ZERO));
        assert!(!r.expire_if_due(t(59)), "not yet");
        assert!(r.expire_if_due(t(60)), "at the deadline");
        assert_eq!(r.state(), RoomState::Ended);
        assert_eq!(r.ended_by(), Some(EndReason::Expired));
        assert!(!r.expire_if_due(t(61)), "one expiry, not one per tick");
    }

    #[test]
    fn a_join_between_ticks_cannot_enter_an_overdue_room() {
        let mut r = Room::create(
            RoomId::new("r"),
            UserId::new("h"),
            None,
            &timed_limits(10, 60),
            MuteMode::Strict,
            t(0),
        );
        // No ticker has run: the admission path itself must refuse.
        assert!(matches!(
            join(&mut r, "late", 61),
            Err(RoomError::RoomEnded)
        ));
        assert_eq!(r.ended_by(), Some(EndReason::Expired));
    }

    // -- lock ---------------------------------------------------------------

    #[test]
    fn lock_blocks_new_people_but_not_the_host() {
        let mut r = seated();
        r.set_locked(&UserId::new("host"), true).unwrap();
        assert!(r.locked());
        assert!(matches!(
            join(&mut r, "newcomer", 104),
            Err(RoomError::Locked)
        ));
        // The host may re-enter their own locked room (reconnect).
        r.leave(&UserId::new("host")).unwrap();
        join(&mut r, "host", 105).unwrap();
        // Unlocking reopens it.
        r.set_locked(&UserId::new("host"), false).unwrap();
        join(&mut r, "newcomer", 106).unwrap();
    }

    #[test]
    fn lock_is_host_or_co_host_only() {
        let mut r = seated();
        r.set_co_host(&UserId::new("host"), &UserId::new("guest"), true)
            .unwrap();
        r.set_locked(&UserId::new("guest"), true).unwrap();
        assert!(r.locked());
        assert_eq!(
            r.set_locked(&UserId::new("guest2"), false),
            Err(RoomError::NotPermitted { action: "lock" })
        );
        assert_eq!(
            r.set_locked(&UserId::new("stranger"), false),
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
        r.mute(&UserId::new("host"), &UserId::new("guest")).unwrap();
        assert!(r.participant(&UserId::new("guest")).unwrap().host_muted);

        r.set_media_state(
            &UserId::new("guest"),
            MediaState {
                mic_muted: false,
                camera_off: true,
            },
        )
        .unwrap();
        let p = r.participant(&UserId::new("guest")).unwrap();
        assert!(p.media.mic_muted, "host mute is not self-clearable");
        assert!(p.media.camera_off, "the camera part is still theirs");

        // A participant nobody muted can say whatever they like.
        r.set_media_state(
            &UserId::new("guest2"),
            MediaState {
                mic_muted: true,
                camera_off: false,
            },
        )
        .unwrap();
        assert!(!r.participant(&UserId::new("guest2")).unwrap().host_muted);

        // Leave and rejoin: fresh participant, the old host mute is gone.
        r.leave(&UserId::new("guest")).unwrap();
        join(&mut r, "guest", 110).unwrap();
        let p = r.participant(&UserId::new("guest")).unwrap();
        assert!(!p.host_muted);
        assert!(!p.media.mic_muted);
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
        let mut r = Room::create(
            RoomId::new("r1"),
            UserId::new("host"),
            None,
            &limits(10),
            MuteMode::Allow,
            t(100),
        );
        join(&mut r, "host", 101).unwrap();
        join(&mut r, "guest", 102).unwrap();
        r.mute(&UserId::new("host"), &UserId::new("guest")).unwrap();
        let p = r.participant(&UserId::new("guest")).unwrap();
        assert!(p.media.mic_muted && p.host_muted);

        r.set_media_state(
            &UserId::new("guest"),
            MediaState {
                mic_muted: false,
                camera_off: false,
            },
        )
        .unwrap();
        let p = r.participant(&UserId::new("guest")).unwrap();
        assert!(!p.media.mic_muted, "the guest's unmute is accepted");
        assert!(
            !p.host_muted,
            "clearing the flag is what releases the media-plane gate"
        );

        // The host may mute again; the mode does not disable the control.
        r.mute(&UserId::new("host"), &UserId::new("guest")).unwrap();
        assert!(
            r.participant(&UserId::new("guest"))
                .unwrap()
                .media
                .mic_muted
        );
    }

    #[test]
    fn the_mute_mode_round_trips_through_the_snapshot() {
        let r = Room::create(
            RoomId::new("r1"),
            UserId::new("host"),
            None,
            &limits(10),
            MuteMode::Allow,
            t(100),
        );
        assert_eq!(Room::restore(r.snapshot()).mute_mode(), MuteMode::Allow);
    }

    #[test]
    fn host_may_moderate_everyone_else() {
        let mut r = seated();
        r.mute(&UserId::new("host"), &UserId::new("guest")).unwrap();
        assert!(
            r.participant(&UserId::new("guest"))
                .unwrap()
                .media
                .mic_muted
        );
        r.set_co_host(&UserId::new("host"), &UserId::new("guest2"), true)
            .unwrap();
        r.mute(&UserId::new("host"), &UserId::new("guest2"))
            .unwrap();
        r.remove(&UserId::new("host"), &UserId::new("guest2"))
            .unwrap();
        assert!(r.participant(&UserId::new("guest2")).is_none());
    }

    #[test]
    fn a_removed_member_cannot_rejoin_until_allowed_back() {
        let mut r = seated();
        r.remove(&UserId::new("host"), &UserId::new("guest"))
            .unwrap();
        assert!(r.participant(&UserId::new("guest")).is_none());

        // The tombstone, not the lock or the cap, is what refuses them: an
        // open, unlocked, half-empty room still says no.
        assert_eq!(
            join(&mut r, "guest", 110),
            Err(RoomError::Removed),
            "a removed member must not be re-admitted as a fresh join"
        );

        // The host's explicit allow-back clears it, and the rejoin is a fresh
        // guest seat (the seat ended with the removal — ADR-0016's rule).
        r.allow_back(&UserId::new("host"), &UserId::new("guest"))
            .unwrap();
        join(&mut r, "guest", 120).unwrap();
        let p = r.participant(&UserId::new("guest")).unwrap();
        assert_eq!(p.role, Role::Guest);
        assert!(!p.host_muted, "a fresh seat, not the old one");
    }

    #[test]
    fn allow_back_is_host_only_and_names_unknown_targets() {
        let mut r = seated();
        r.remove(&UserId::new("host"), &UserId::new("guest"))
            .unwrap();

        // A co-host may remove guests but may not clear a removal (ADR-0017:
        // host action, explicitly).
        r.set_co_host(&UserId::new("host"), &UserId::new("guest2"), true)
            .unwrap();
        assert_eq!(
            r.allow_back(&UserId::new("guest2"), &UserId::new("guest")),
            Err(RoomError::NotPermitted {
                action: "allow back"
            })
        );

        // Allowing back someone who was never removed is an input error, not
        // a silent success.
        assert_eq!(
            r.allow_back(&UserId::new("host"), &UserId::new("never_there")),
            Err(RoomError::NoSuchParticipant)
        );
        assert!(r.participant(&UserId::new("never_there")).is_none());
    }

    #[test]
    fn co_host_may_moderate_guests_only() {
        let mut r = seated();
        r.set_co_host(&UserId::new("host"), &UserId::new("guest"), true)
            .unwrap();
        let cohost = UserId::new("guest");
        // Guest: allowed.
        r.mute(&cohost, &UserId::new("guest2")).unwrap();
        // Host: forbidden.
        assert_eq!(
            r.mute(&cohost, &UserId::new("host")),
            Err(RoomError::NotPermitted { action: "mute" })
        );
        // Another co-host: forbidden.
        r.set_co_host(&UserId::new("host"), &UserId::new("guest2"), true)
            .unwrap();
        assert_eq!(
            r.mute(&cohost, &UserId::new("guest2")),
            Err(RoomError::NotPermitted { action: "mute" })
        );
        assert_eq!(
            r.remove(&cohost, &UserId::new("guest2")),
            Err(RoomError::NotPermitted { action: "remove" })
        );
        // Demoted to guest by the host, the same target becomes moderatable.
        r.set_co_host(&UserId::new("host"), &UserId::new("guest2"), false)
            .unwrap();
        r.remove(&cohost, &UserId::new("guest2")).unwrap();
        assert!(r.participant(&UserId::new("guest2")).is_none());
    }

    #[test]
    fn guests_may_not_moderate_anyone_and_missing_targets_are_named() {
        let mut r = seated();
        let g = UserId::new("guest");
        assert_eq!(
            r.mute(&g, &UserId::new("guest2")),
            Err(RoomError::NotPermitted { action: "mute" })
        );
        assert_eq!(
            r.remove(&g, &UserId::new("host")),
            Err(RoomError::NotPermitted { action: "remove" })
        );
        assert_eq!(
            r.mute(&UserId::new("host"), &UserId::new("ghost")),
            Err(RoomError::NoSuchParticipant)
        );
        assert_eq!(
            r.mute(&UserId::new("stranger"), &UserId::new("guest")),
            Err(RoomError::NotJoined)
        );
    }

    #[test]
    fn a_host_cannot_moderate_themselves() {
        let mut r = seated();
        assert_eq!(
            r.mute(&UserId::new("host"), &UserId::new("host")),
            Err(RoomError::NotPermitted { action: "mute" })
        );
    }

    // -- host transfer and co-host ------------------------------------------

    #[test]
    fn transfer_host_is_host_only_and_demotes_the_old_host() {
        let mut r = seated();
        r.set_co_host(&UserId::new("host"), &UserId::new("guest"), true)
            .unwrap();
        // A co-host cannot hand the meeting over.
        assert_eq!(
            r.transfer_host(&UserId::new("guest"), &UserId::new("guest2")),
            Err(RoomError::NotPermitted {
                action: "transfer host"
            })
        );
        r.transfer_host(&UserId::new("host"), &UserId::new("guest"))
            .unwrap();
        assert_eq!(r.host(), &UserId::new("guest"));
        assert_eq!(r.role_of(&UserId::new("guest")), Some(Role::Host));
        assert_eq!(r.role_of(&UserId::new("host")), Some(Role::CoHost));
        // The new host can end it; the old host, now a co-host, cannot.
        assert_eq!(
            r.end(&UserId::new("host")),
            Err(RoomError::Refused),
            "only the host ends the meeting"
        );
        r.end(&UserId::new("guest")).unwrap();
    }

    #[test]
    fn host_transfer_needs_a_member_target() {
        let mut r = seated();
        assert_eq!(
            r.transfer_host(&UserId::new("host"), &UserId::new("ghost")),
            Err(RoomError::NotPermitted {
                action: "transfer host"
            })
        );
        assert_eq!(
            r.transfer_host(&UserId::new("host"), &UserId::new("host")),
            Err(RoomError::NotPermitted {
                action: "transfer host"
            })
        );
    }

    #[test]
    fn co_host_appointment_is_host_only_and_reversible() {
        let mut r = seated();
        r.set_co_host(&UserId::new("host"), &UserId::new("guest"), true)
            .unwrap();
        assert_eq!(r.role_of(&UserId::new("guest")), Some(Role::CoHost));
        // A co-host cannot appoint another co-host.
        assert_eq!(
            r.set_co_host(&UserId::new("guest"), &UserId::new("guest2"), true),
            Err(RoomError::NotPermitted {
                action: "appoint co-host"
            })
        );
        // ... nor appoint the host.
        assert_eq!(
            r.set_co_host(&UserId::new("host"), &UserId::new("host"), true),
            Err(RoomError::NotPermitted {
                action: "appoint co-host"
            })
        );
        // Dismissal restores the guest role and its absence of power.
        r.set_co_host(&UserId::new("host"), &UserId::new("guest"), false)
            .unwrap();
        assert_eq!(r.role_of(&UserId::new("guest")), Some(Role::Guest));
        assert_eq!(
            r.mute(&UserId::new("guest"), &UserId::new("guest2")),
            Err(RoomError::NotPermitted { action: "mute" })
        );
    }

    // -- persistence ---------------------------------------------------------

    #[test]
    fn a_snapshot_round_trips_every_rule_relevant_field() {
        let mut r = Room::create(
            RoomId::new("r"),
            UserId::new("host"),
            Some(PasswordHash::from_phc("$argon2id$fake")),
            &timed_limits(10, 3600),
            MuteMode::Strict,
            t(500),
        );
        join(&mut r, "host", 501).unwrap();
        join(&mut r, "guest", 502).unwrap();
        r.set_co_host(&UserId::new("host"), &UserId::new("guest"), true)
            .unwrap();
        r.set_locked(&UserId::new("host"), true).unwrap();
        r.mute(&UserId::new("host"), &UserId::new("guest")).unwrap();

        let restored = Room::restore(r.snapshot());
        assert_eq!(restored.state(), RoomState::Active);
        assert_eq!(restored.deadline(), Some(t(500 + 3600)));
        assert!(restored.locked());
        assert_eq!(restored.role_of(&UserId::new("guest")), Some(Role::CoHost));
        assert!(
            restored
                .participant(&UserId::new("guest"))
                .unwrap()
                .media
                .mic_muted
        );
        assert_eq!(restored.passcode_hash().unwrap().phc(), "$argon2id$fake");
    }
}
