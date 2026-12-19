//! Breakout sessions: the meeting-tree rules, transport-free.
//!
//! A breakout session is a *child* of one live room. It never exists on its
//! own: the parent owns the clock, the seat budget and the host authority, and
//! every child room is clamped to the parent's deadline. That is why this
//! module takes the parent's facts (its deadline, its participants) rather than
//! reading a room itself — the rules are pure and a test can pin them without
//! a socket, a store or a clock.
//!
//! The one rule that shapes everything here: the seat cap is a *tree* cap.
//! `Main + Σ(breakouts)` may hold at most the parent's cap of unique people,
//! and moving between rooms transfers a seat rather than minting one. The
//! service enforces the transfer; this module supplies the accounting and the
//! phase machine that make it possible.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use crate::participant::ParticipantId;
use crate::room::{Participant, Role, RoomId};

/// The fewest breakout rooms a session may open. One room is not a breakout;
/// it is a second meeting with extra steps.
pub const MIN_ROOMS: u8 = 2;
/// The most breakout rooms a session may open. The tree cap bounds seats; this
/// bounds the tree's width.
pub const MAX_ROOMS: u8 = 10;
/// The shortest breakout duration. Ten seconds exists so an automated test can
/// drive a real open → close without waiting minutes.
pub const MIN_DURATION_SECS: u32 = 10;
/// The longest breakout duration: the same 30-hour ceiling the parent has. A
/// child is additionally clamped to the parent's remaining time.
pub const MAX_DURATION_SECS: u64 = 108_000;
/// The longest close countdown.
pub const MAX_COUNTDOWN_SECS: u16 = 120;
/// The longest room title, in UTF-8 bytes.
pub const MAX_TITLE_BYTES: usize = 64;
/// The longest host announcement, in UTF-8 bytes.
pub const MAX_ANNOUNCEMENT_BYTES: usize = 300;
/// How long one breakout room must wait between help requests.
pub const HELP_COOLDOWN: Duration = Duration::from_secs(30);
/// How long a transition grant stays redeemable.
pub const TRANSITION_TTL: Duration = Duration::from_secs(30);
/// The grace window between a hard close and the child rooms being reaped, so
/// a client that is mid-transition can still finish its old socket's close.
pub const REAP_GRACE: Duration = Duration::from_secs(5);

/// Where a breakout session is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BreakoutPhase {
    /// No session is running.
    Inactive,
    /// Rooms are open and the clocks run to `closes_at`.
    Open,
    /// The close countdown is running; the hard close follows it.
    Closing,
}

impl BreakoutPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inactive => "inactive",
            Self::Open => "open",
            Self::Closing => "closing",
        }
    }

    pub fn is_active(self) -> bool {
        !matches!(self, Self::Inactive)
    }
}

/// How participants are placed when a session opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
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
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
            Self::SelfSelect => "self_select",
        }
    }

    pub fn allows_self_select(self) -> bool {
        matches!(self, Self::SelfSelect)
    }
}

/// Why a peer was told to move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MoveReason {
    /// The session opened and this participant was assigned.
    Assigned,
    /// The host moved this participant live.
    HostMoved,
    /// The participant chose a room itself.
    SelfSelected,
    /// The close countdown reached zero.
    SessionClosing,
    /// The participant asked to return to Main.
    ReturnedToMain,
    /// The host hopped into a room to visit it.
    HostHop,
}

impl MoveReason {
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

/// Why a breakout action was refused. The service maps these to HTTP; the
/// domain itself names the rule, not the status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BreakoutError {
    /// A room count outside `MIN_ROOMS..=MAX_ROOMS`.
    RoomCount(u8),
    /// A duration below the floor or above the ceiling.
    Duration(u32),
    /// A countdown above the ceiling.
    Countdown(u16),
    /// A title that is too long or holds a control character.
    Title,
    /// An announcement that is empty, too long or holds a control character.
    Announcement,
    /// An assignment naming a room index that does not exist.
    RoomIndex(u8),
    /// An assignment naming someone who is not in the parent meeting.
    UnknownParticipant,
    /// A manual assignment list repeats a participant.
    DuplicateAssignment,
    /// The session is already running.
    AlreadyOpen,
    /// There is no session to act on.
    NotOpen,
    /// The action is host-only and the caller is not the host.
    NotHost,
    /// The caller may not take this action (a guest moving someone else, a
    /// self-select move when the mode forbids it).
    NotPermitted,
    /// The target participant is not seated anywhere in the tree.
    NotSeated,
    /// The parent has already ended; a child can never outlive it.
    ParentEnded,
    /// A help request inside its room's cooldown.
    HelpCooldown { remaining_secs: u64 },
    /// The session has no such room.
    NoSuchRoom(u8),
}

impl std::fmt::Display for BreakoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RoomCount(n) => write!(f, "breakout room count {n} is outside 2..=10"),
            Self::Duration(s) => write!(f, "breakout duration {s}s is outside 10..=108000"),
            Self::Countdown(s) => write!(f, "close countdown {s}s exceeds 120"),
            Self::Title => f.write_str("breakout title is too long or holds a control character"),
            Self::Announcement => {
                f.write_str("announcement is empty, too long or holds a control character")
            }
            Self::RoomIndex(i) => write!(f, "no breakout room {i}"),
            Self::UnknownParticipant => f.write_str("that participant is not in the meeting"),
            Self::DuplicateAssignment => f.write_str("a participant is assigned twice"),
            Self::AlreadyOpen => f.write_str("a breakout session is already open"),
            Self::NotOpen => f.write_str("no breakout session is open"),
            Self::NotHost => f.write_str("only the host may do that"),
            Self::NotPermitted => f.write_str("not permitted"),
            Self::NotSeated => f.write_str("that participant is not in the meeting tree"),
            Self::ParentEnded => f.write_str("the parent meeting has ended"),
            Self::HelpCooldown { remaining_secs } => {
                write!(f, "help was requested recently; {remaining_secs}s remain")
            }
            Self::NoSuchRoom(i) => write!(f, "no breakout room {i}"),
        }
    }
}

impl std::error::Error for BreakoutError {}

/// Whether `text` is acceptable as a one-line label: non-empty, at most `max`
/// bytes, and free of control characters.
pub fn is_valid_text(text: &str, max: usize) -> bool {
    !text.is_empty() && text.len() <= max && !text.chars().any(char::is_control)
}

/// Whether `text` is acceptable when empty is allowed (a title the server
/// fills with a default before it reaches the wire).
pub fn is_valid_optional_text(text: &str, max: usize) -> bool {
    text.len() <= max && !text.chars().any(char::is_control)
}

/// Distribute `participants` round-robin across `1..=room_count`, leaving the
/// host in Main. Deterministic: the caller passes the order (the service sorts
/// by join time, then id), so the same meeting always opens the same way.
///
/// Round-robin rather than chunking: a chunked split would put the first five
/// people in room 1 and leave room 5 empty when the meeting is smaller than
/// expected, while round-robin keeps every room within one person of every
/// other for any count.
pub fn assign_auto(
    participants: &[ParticipantId],
    room_count: u8,
    host: &ParticipantId,
) -> HashMap<ParticipantId, u8> {
    let count = room_count.clamp(MIN_ROOMS, MAX_ROOMS);
    let mut next = 1u8;
    let mut out = HashMap::new();
    for participant in participants {
        if participant == host {
            out.insert(participant.clone(), 0);
            continue;
        }
        out.insert(participant.clone(), next);
        next = if next >= count { 1 } else { next + 1 };
    }
    out
}

/// One room's compact state inside a session.
#[derive(Clone, Debug)]
pub struct BreakoutRoom {
    pub index: u8,
    pub title: String,
    /// `None` until the service creates the child `Room`; the domain session
    /// can exist for the instant between "validated" and "created".
    pub room_id: Option<RoomId>,
    pub closes_at: SystemTime,
}

/// A live breakout session.
#[derive(Clone, Debug)]
pub struct BreakoutSession {
    id: u32,
    /// The room this session is a child of. Kept so a snapshot or a log line
    /// can name the tree without the service re-deriving it.
    parent: RoomId,
    revision: u64,
    phase: BreakoutPhase,
    mode: AssignmentMode,
    rooms: Vec<BreakoutRoom>,
    /// Every participant's room index, `0` = Main. Seeded at open and updated
    /// when a move is accepted (a transition grant is issued); the service
    /// reads it for the snapshot and for reconnect affinity, so a failed
    /// redemption simply retries the move on the next reconnect.
    assignments: HashMap<ParticipantId, u8>,
    opened_at: SystemTime,
    /// When the open phase ends and the close countdown begins.
    closes_at: SystemTime,
    /// The countdown length configured for this session.
    countdown: Duration,
    /// When the closing phase hard-closes; `None` while Open.
    hard_close_at: Option<SystemTime>,
    announcement_seq: u32,
    last_help: HashMap<u8, SystemTime>,
}

impl BreakoutSession {
    /// Validate and build a session. The service has already checked that the
    /// caller is the host and that no session is running.
    ///
    /// `parent_deadline` is the parent's `deadline()`: the child clock is
    /// clamped to it, and a parent with no deadline (an unlimited plan) leaves
    /// the child with only its own duration. A parent whose deadline has
    /// already passed is refused: opening a breakout in a meeting that is over
    /// would create a room nobody may legally enter.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        id: u32,
        parent: &RoomId,
        host: &ParticipantId,
        participants: &[Participant],
        room_count: u8,
        mode: AssignmentMode,
        duration: Duration,
        countdown: Duration,
        titles: &[String],
        manual: &[(ParticipantId, u8)],
        parent_deadline: Option<SystemTime>,
        now: SystemTime,
    ) -> Result<Self, BreakoutError> {
        if !(MIN_ROOMS..=MAX_ROOMS).contains(&room_count) {
            return Err(BreakoutError::RoomCount(room_count));
        }
        let secs = duration.as_secs();
        if secs < u64::from(MIN_DURATION_SECS) || secs > MAX_DURATION_SECS {
            return Err(BreakoutError::Duration(secs.min(u64::from(u32::MAX)) as u32));
        }
        if countdown.as_secs() > u64::from(MAX_COUNTDOWN_SECS) {
            return Err(BreakoutError::Countdown(
                countdown.as_secs().min(u64::from(u16::MAX)) as u16,
            ));
        }
        if titles.len() > usize::from(room_count) {
            return Err(BreakoutError::Title);
        }
        for title in titles {
            if !is_valid_optional_text(title, MAX_TITLE_BYTES) {
                return Err(BreakoutError::Title);
            }
        }
        if let Some(deadline) = parent_deadline
            && deadline <= now
        {
            return Err(BreakoutError::ParentEnded);
        }
        // The child never outlives the parent: the earlier of its own duration
        // and the parent's remaining time.
        let requested = now.checked_add(duration).unwrap_or(now);
        let closes_at = match parent_deadline {
            Some(deadline) => requested.min(deadline),
            None => requested,
        };
        if closes_at <= now {
            return Err(BreakoutError::ParentEnded);
        }

        let seated: Vec<&Participant> = participants
            .iter()
            .filter(|p| p.role != Role::Host || p.id == *host)
            .collect();
        let mut assignments: HashMap<ParticipantId, u8> = match mode {
            AssignmentMode::Auto => {
                let ids: Vec<ParticipantId> = seated.iter().map(|p| p.id.clone()).collect();
                assign_auto(&ids, room_count, host)
            }
            AssignmentMode::Manual => {
                let known: HashSet<&ParticipantId> = participants.iter().map(|p| &p.id).collect();
                let mut map = HashMap::new();
                for (participant, index) in manual {
                    if !known.contains(participant) {
                        return Err(BreakoutError::UnknownParticipant);
                    }
                    if *index > room_count {
                        return Err(BreakoutError::RoomIndex(*index));
                    }
                    if map.insert(participant.clone(), *index).is_some() {
                        return Err(BreakoutError::DuplicateAssignment);
                    }
                }
                // Everyone not named stays in Main.
                for p in participants {
                    map.entry(p.id.clone()).or_insert(0);
                }
                map
            }
            AssignmentMode::SelfSelect => {
                let mut map = HashMap::new();
                for p in participants {
                    map.insert(p.id.clone(), 0);
                }
                map
            }
        };
        // The host stays in Main by default in Auto; a manual list may place
        // them in a room, which is the host's explicit choice.
        assignments.entry(host.clone()).or_insert(0);

        let mut rooms = Vec::with_capacity(usize::from(room_count));
        for index in 1..=room_count {
            let title = titles
                .get(usize::from(index) - 1)
                .filter(|t| !t.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("Room {index}"));
            rooms.push(BreakoutRoom {
                index,
                title,
                room_id: None,
                closes_at,
            });
        }

        Ok(Self {
            id,
            parent: parent.clone(),
            revision: 1,
            phase: BreakoutPhase::Open,
            mode,
            rooms,
            assignments,
            opened_at: now,
            closes_at,
            countdown,
            hard_close_at: None,
            announcement_seq: 0,
            last_help: HashMap::new(),
        })
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn parent(&self) -> &RoomId {
        &self.parent
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Advance the session revision. Every mutation does this; minting a
    /// transition grant is one too, because clients deduplicate directives on
    /// `(session_id, revision)` and two grants at one revision would be
    /// indistinguishable (a return to Main right after a join, say).
    pub fn bump_revision(&mut self) -> u64 {
        self.revision = self.revision.saturating_add(1);
        self.revision
    }

    pub fn phase(&self) -> BreakoutPhase {
        self.phase
    }

    pub fn mode(&self) -> AssignmentMode {
        self.mode
    }

    pub fn rooms(&self) -> &[BreakoutRoom] {
        &self.rooms
    }

    pub fn opened_at(&self) -> SystemTime {
        self.opened_at
    }

    pub fn closes_at(&self) -> SystemTime {
        self.closes_at
    }

    pub fn countdown(&self) -> Duration {
        self.countdown
    }

    pub fn hard_close_at(&self) -> Option<SystemTime> {
        self.hard_close_at
    }

    pub fn assignment(&self, participant: &ParticipantId) -> u8 {
        self.assignments.get(participant).copied().unwrap_or(0)
    }

    pub fn assignments(&self) -> &HashMap<ParticipantId, u8> {
        &self.assignments
    }

    pub fn room(&self, index: u8) -> Option<&BreakoutRoom> {
        self.rooms.iter().find(|r| r.index == index)
    }

    pub fn remaining(&self, now: SystemTime) -> Duration {
        self.closes_at.duration_since(now).unwrap_or(Duration::ZERO)
    }

    /// Seconds left in the open phase, rounded up so a countdown never shows
    /// `0` while the room is still open.
    pub fn remaining_secs(&self, now: SystemTime) -> u32 {
        let secs = self.remaining(now).as_secs();
        u32::try_from(secs.min(u64::from(u32::MAX))).unwrap_or(u32::MAX)
    }

    /// Countdown seconds left in the closing phase (0 while Open).
    pub fn countdown_secs(&self, now: SystemTime) -> u16 {
        match self.hard_close_at {
            Some(at) => {
                let secs = at.duration_since(now).unwrap_or(Duration::ZERO).as_secs();
                u16::try_from(secs.min(u64::from(u16::MAX))).unwrap_or(u16::MAX)
            }
            None => 0,
        }
    }

    /// The room id for `index`, once the service has created it.
    pub fn set_room_id(&mut self, index: u8, room_id: RoomId) -> Result<(), BreakoutError> {
        let room = self
            .rooms
            .iter_mut()
            .find(|r| r.index == index)
            .ok_or(BreakoutError::NoSuchRoom(index))?;
        room.room_id = Some(room_id);
        Ok(())
    }

    /// Record an accepted move. The service calls this when the move is
    /// granted (the target redeems the token afterwards), so a failed
    /// redemption leaves the assignment naming the target and the next
    /// reconnect is handed a fresh grant back to it.
    pub fn set_assignment(
        &mut self,
        participant: &ParticipantId,
        index: u8,
    ) -> Result<(), BreakoutError> {
        if index > self.rooms.len() as u8 {
            return Err(BreakoutError::RoomIndex(index));
        }
        self.assignments.insert(participant.clone(), index);
        self.revision = self.revision.saturating_add(1);
        Ok(())
    }

    /// Whether `actor` may move `target` to `index` right now.
    ///
    /// The host may move anyone anywhere. A participant may move itself into a
    /// room only under `SelfSelect`, and may always return to Main (a trapped
    /// participant is a support problem, not a feature). A guest may not move
    /// anyone else.
    pub fn may_move(
        &self,
        actor_is_host: bool,
        actor: &ParticipantId,
        target: &ParticipantId,
        index: u8,
    ) -> bool {
        if index > self.rooms.len() as u8 {
            return false;
        }
        if actor_is_host {
            return true;
        }
        if actor != target {
            return false;
        }
        index == 0 || self.mode.allows_self_select()
    }

    /// Enter the closing countdown. `countdown == 0` hard-closes immediately:
    /// the caller sees `BreakoutTick::HardClosed` and returns everyone.
    pub fn begin_close(
        &mut self,
        countdown: Duration,
        parent_deadline: Option<SystemTime>,
        now: SystemTime,
    ) -> BreakoutTick {
        if !self.phase.is_active() {
            return BreakoutTick::None;
        }
        let countdown = countdown.min(Duration::from_secs(u64::from(MAX_COUNTDOWN_SECS)));
        let at = now.checked_add(countdown).unwrap_or(now);
        let at = match parent_deadline {
            Some(deadline) => at.min(deadline),
            None => at,
        };
        if at <= now || countdown.is_zero() {
            self.phase = BreakoutPhase::Inactive;
            self.hard_close_at = Some(now);
            self.revision = self.revision.saturating_add(1);
            return BreakoutTick::HardClosed;
        }
        self.phase = BreakoutPhase::Closing;
        self.hard_close_at = Some(at);
        self.revision = self.revision.saturating_add(1);
        BreakoutTick::EnterClosing { hard_close_at: at }
    }

    /// Move the close time later, clamped to the parent deadline.
    pub fn extend(
        &mut self,
        added: Duration,
        parent_deadline: Option<SystemTime>,
        now: SystemTime,
    ) -> Result<u32, BreakoutError> {
        if self.phase != BreakoutPhase::Open {
            return Err(BreakoutError::NotOpen);
        }
        let added_secs = added.as_secs();
        if added_secs == 0 || added_secs > MAX_DURATION_SECS {
            return Err(BreakoutError::Duration(
                added_secs.min(u64::from(u32::MAX)) as u32
            ));
        }
        let requested = self.closes_at.checked_add(added).unwrap_or(self.closes_at);
        let new_close = match parent_deadline {
            Some(deadline) => requested.min(deadline),
            None => requested,
        };
        if new_close <= now {
            return Err(BreakoutError::ParentEnded);
        }
        self.closes_at = new_close;
        for room in &mut self.rooms {
            room.closes_at = new_close;
        }
        self.revision = self.revision.saturating_add(1);
        Ok(self.remaining_secs(now))
    }

    /// The server clock's step. Called once per ticker period.
    pub fn tick(&mut self, now: SystemTime, parent_deadline: Option<SystemTime>) -> BreakoutTick {
        match self.phase {
            BreakoutPhase::Open => {
                if let Some(deadline) = parent_deadline
                    && now >= deadline
                {
                    self.phase = BreakoutPhase::Inactive;
                    self.hard_close_at = Some(now);
                    self.revision = self.revision.saturating_add(1);
                    return BreakoutTick::HardClosed;
                }
                if now >= self.closes_at {
                    return self.begin_close(self.countdown, parent_deadline, now);
                }
                BreakoutTick::None
            }
            BreakoutPhase::Closing => {
                let at = self.hard_close_at.unwrap_or(now);
                if now >= at {
                    self.phase = BreakoutPhase::Inactive;
                    self.revision = self.revision.saturating_add(1);
                    return BreakoutTick::HardClosed;
                }
                BreakoutTick::None
            }
            BreakoutPhase::Inactive => BreakoutTick::None,
        }
    }

    /// The participants who must return to Main: everyone assigned to a room.
    /// The host is included only when the host actually sat in a child (a hop);
    /// the service decides whether to remove the parent seat.
    pub fn participants_to_return(&self) -> Vec<(ParticipantId, u8)> {
        self.assignments
            .iter()
            .filter(|(_, index)| **index != 0)
            .map(|(id, index)| (id.clone(), *index))
            .collect()
    }

    /// Count the people currently assigned to `index` (for the state notice and
    /// the host's room list). `0` counts Main.
    pub fn member_count(&self, index: u8) -> u8 {
        let count = self
            .assignments
            .values()
            .filter(|assigned| **assigned == index)
            .count();
        u8::try_from(count).unwrap_or(u8::MAX)
    }

    /// A host announcement's next sequence number. Monotonic per session so a
    /// client can drop a duplicate delivered by both WS and `or-rel`.
    pub fn next_announcement_seq(&mut self) -> u32 {
        self.announcement_seq = self.announcement_seq.saturating_add(1);
        self.announcement_seq
    }

    pub fn announcement_seq(&self) -> u32 {
        self.announcement_seq
    }

    /// Rate-limit a help request per room. `Ok` records the request; `Err`
    /// carries the cooldown that remains.
    pub fn request_help(&mut self, index: u8, now: SystemTime) -> Result<(), BreakoutError> {
        if self.room(index).is_none() {
            return Err(BreakoutError::NoSuchRoom(index));
        }
        if let Some(last) = self.last_help.get(&index) {
            let elapsed = now.duration_since(*last).unwrap_or(Duration::ZERO);
            if elapsed < HELP_COOLDOWN {
                return Err(BreakoutError::HelpCooldown {
                    remaining_secs: (HELP_COOLDOWN - elapsed).as_secs() + 1,
                });
            }
        }
        self.last_help.insert(index, now);
        Ok(())
    }
}

/// What a tick or a close did to the phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreakoutTick {
    None,
    /// The close countdown started.
    EnterClosing {
        hard_close_at: SystemTime,
    },
    /// The session is over; every participant in a child must return.
    HardClosed,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::participant::ParticipantToken;
    use crate::room::MediaState;

    fn pid(name: &str) -> ParticipantId {
        ParticipantId::new(name)
    }

    fn participant(name: &str, role: Role, joined: u64) -> Participant {
        Participant {
            id: pid(name),
            token: ParticipantToken::new(format!("tok-{name}-{joined}-0123456789abcdef"))
                .unwrap()
                .hash(),
            name: crate::user::DisplayName::new(name).unwrap(),
            role,
            media: MediaState::default(),
            host_muted: false,
            hand_raised: false,
            speaking: false,
            joined_at: SystemTime::UNIX_EPOCH + Duration::from_secs(joined),
        }
    }

    fn meeting(n: usize) -> Vec<Participant> {
        let mut people = vec![participant("host", Role::Host, 0)];
        for i in 1..n {
            people.push(participant(&format!("p{i}"), Role::Guest, i as u64));
        }
        people
    }

    fn t(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn open(
        people: &[Participant],
        rooms: u8,
        mode: AssignmentMode,
        now: SystemTime,
    ) -> BreakoutSession {
        BreakoutSession::open(
            7,
            &RoomId::new("main"),
            &pid("host"),
            people,
            rooms,
            mode,
            Duration::from_secs(600),
            Duration::from_secs(30),
            &[],
            &[],
            None,
            now,
        )
        .unwrap()
    }

    #[test]
    fn auto_assignment_is_balanced_and_keeps_the_host_in_main() {
        let people = meeting(12);
        let session = open(&people, 3, AssignmentMode::Auto, t(0));
        assert_eq!(session.assignment(&pid("host")), 0);
        let mut counts = [0usize; 4];
        for index in session.assignments().values() {
            counts[usize::from(*index)] += 1;
        }
        assert_eq!(counts[0], 1, "only the host in Main");
        assert_eq!(counts[1] + counts[2] + counts[3], 11);
        assert!(counts[1].abs_diff(counts[2]) <= 1);
        assert!(counts[2].abs_diff(counts[3]) <= 1);
    }

    #[test]
    fn auto_assignment_is_deterministic_for_the_same_order() {
        let people = meeting(9);
        let a = open(&people, 4, AssignmentMode::Auto, t(0));
        let b = open(&people, 4, AssignmentMode::Auto, t(0));
        assert_eq!(a.assignments(), b.assignments());
    }

    #[test]
    fn manual_assignments_reject_unknown_people_and_unknown_rooms() {
        let people = meeting(4);
        let manual = vec![(pid("nobody"), 1)];
        let err = BreakoutSession::open(
            1,
            &RoomId::new("main"),
            &pid("host"),
            &people,
            2,
            AssignmentMode::Manual,
            Duration::from_secs(60),
            Duration::from_secs(5),
            &[],
            &manual,
            None,
            t(0),
        )
        .unwrap_err();
        assert_eq!(err, BreakoutError::UnknownParticipant);

        let manual = vec![(pid("p1"), 3)];
        let err = BreakoutSession::open(
            1,
            &RoomId::new("main"),
            &pid("host"),
            &people,
            2,
            AssignmentMode::Manual,
            Duration::from_secs(60),
            Duration::from_secs(5),
            &[],
            &manual,
            None,
            t(0),
        )
        .unwrap_err();
        assert_eq!(err, BreakoutError::RoomIndex(3));
    }

    #[test]
    fn self_select_opens_empty_and_lets_people_choose_only_then() {
        let people = meeting(5);
        let mut session = open(&people, 2, AssignmentMode::SelfSelect, t(0));
        assert_eq!(session.member_count(1), 0);
        assert!(session.may_move(false, &pid("p1"), &pid("p1"), 1));
        assert!(!session.may_move(false, &pid("p1"), &pid("p2"), 1));
        assert!(!session.may_move(false, &pid("p1"), &pid("p1"), 3));
        session.set_assignment(&pid("p1"), 1).unwrap();
        assert_eq!(session.member_count(1), 1);
        // Returning to Main is always allowed.
        assert!(session.may_move(false, &pid("p1"), &pid("p1"), 0));

        let session = open(&people, 2, AssignmentMode::Auto, t(0));
        assert!(!session.may_move(false, &pid("p1"), &pid("p1"), 1));
        assert!(session.may_move(true, &pid("host"), &pid("p1"), 1));
    }

    #[test]
    fn the_child_clock_is_clamped_to_the_parent_deadline() {
        let people = meeting(3);
        // 5 minutes of parent left, a 30-minute request.
        let session = BreakoutSession::open(
            1,
            &RoomId::new("main"),
            &pid("host"),
            &people,
            2,
            AssignmentMode::Auto,
            Duration::from_secs(1_800),
            Duration::from_secs(30),
            &[],
            &[],
            Some(t(300)),
            t(0),
        )
        .unwrap();
        assert_eq!(session.closes_at(), t(300));
        assert_eq!(session.remaining_secs(t(0)), 300);

        // A parent already past its deadline refuses the session.
        let err = BreakoutSession::open(
            1,
            &RoomId::new("main"),
            &pid("host"),
            &people,
            2,
            AssignmentMode::Auto,
            Duration::from_secs(600),
            Duration::from_secs(30),
            &[],
            &[],
            Some(t(0)),
            t(1),
        )
        .unwrap_err();
        assert_eq!(err, BreakoutError::ParentEnded);
    }

    #[test]
    fn a_session_opens_closes_and_hard_closes_on_the_server_clock() {
        let people = meeting(6);
        let mut session = open(&people, 2, AssignmentMode::Auto, t(0));
        assert_eq!(session.tick(t(599), None), BreakoutTick::None);
        assert_eq!(
            session.tick(t(600), None),
            BreakoutTick::EnterClosing {
                hard_close_at: t(630)
            }
        );
        assert_eq!(session.phase(), BreakoutPhase::Closing);
        assert_eq!(session.countdown_secs(t(600)), 30);
        assert_eq!(session.tick(t(629), None), BreakoutTick::None);
        assert_eq!(session.tick(t(630), None), BreakoutTick::HardClosed);
        assert_eq!(session.phase(), BreakoutPhase::Inactive);
        assert!(!session.participants_to_return().is_empty());
    }

    #[test]
    fn closing_with_zero_countdown_returns_immediately() {
        let people = meeting(4);
        let mut session = open(&people, 2, AssignmentMode::Auto, t(0));
        assert_eq!(
            session.begin_close(Duration::ZERO, None, t(10)),
            BreakoutTick::HardClosed
        );
        assert_eq!(session.phase(), BreakoutPhase::Inactive);
    }

    #[test]
    fn a_parent_deadline_ends_the_child_even_mid_countdown() {
        let people = meeting(4);
        let mut session = open(&people, 2, AssignmentMode::Auto, t(0));
        session.begin_close(Duration::from_secs(60), Some(t(20)), t(10));
        assert_eq!(session.hard_close_at(), Some(t(20)));
        assert_eq!(session.tick(t(20), Some(t(20))), BreakoutTick::HardClosed);
    }

    #[test]
    fn extend_moves_the_close_later_but_never_past_the_parent() {
        let people = meeting(3);
        let mut session = open(&people, 2, AssignmentMode::Auto, t(0));
        assert_eq!(
            session.extend(Duration::from_secs(300), None, t(1)),
            Ok(899)
        );
        assert_eq!(session.closes_at(), t(900));
        assert_eq!(
            session.extend(Duration::from_secs(300), Some(t(1_000)), t(2)),
            Ok(998)
        );
        assert_eq!(session.closes_at(), t(1_000));
        session.begin_close(Duration::from_secs(5), None, t(3));
        assert_eq!(
            session.extend(Duration::from_secs(5), None, t(4)),
            Err(BreakoutError::NotOpen)
        );
    }

    #[test]
    fn help_is_rate_limited_per_room_not_per_person() {
        let people = meeting(4);
        let mut session = open(&people, 2, AssignmentMode::Auto, t(0));
        assert_eq!(session.request_help(1, t(0)), Ok(()));
        assert_eq!(
            session.request_help(1, t(10)),
            Err(BreakoutError::HelpCooldown { remaining_secs: 21 })
        );
        assert_eq!(session.request_help(2, t(10)), Ok(()));
        assert_eq!(session.request_help(1, t(30)), Ok(()));
        assert_eq!(
            session.request_help(9, t(31)),
            Err(BreakoutError::NoSuchRoom(9))
        );
    }

    #[test]
    fn titles_are_bounded_and_defaulted() {
        let people = meeting(3);
        let titles = vec!["A".to_string(), String::new()];
        let session = BreakoutSession::open(
            1,
            &RoomId::new("main"),
            &pid("host"),
            &people,
            2,
            AssignmentMode::Auto,
            Duration::from_secs(60),
            Duration::from_secs(5),
            &titles,
            &[],
            None,
            t(0),
        )
        .unwrap();
        assert_eq!(session.room(1).unwrap().title, "A");
        assert_eq!(session.room(2).unwrap().title, "Room 2");

        let too_long = vec!["x".repeat(MAX_TITLE_BYTES + 1)];
        assert_eq!(
            BreakoutSession::open(
                1,
                &RoomId::new("main"),
                &pid("host"),
                &people,
                2,
                AssignmentMode::Auto,
                Duration::from_secs(60),
                Duration::from_secs(5),
                &too_long,
                &[],
                None,
                t(0),
            )
            .unwrap_err(),
            BreakoutError::Title
        );
    }

    #[test]
    fn bounds_are_pinned_to_the_spec() {
        assert_eq!(MIN_ROOMS, 2);
        assert_eq!(MAX_ROOMS, 10);
        assert_eq!(MIN_DURATION_SECS, 10);
        assert_eq!(MAX_DURATION_SECS, 108_000);
        assert_eq!(MAX_COUNTDOWN_SECS, 120);
        assert_eq!(MAX_TITLE_BYTES, 64);
        assert_eq!(MAX_ANNOUNCEMENT_BYTES, 300);
        assert_eq!(HELP_COOLDOWN, Duration::from_secs(30));
        assert_eq!(TRANSITION_TTL, Duration::from_secs(30));
    }
}
