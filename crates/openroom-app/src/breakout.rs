//! Breakout-room coordination: the meeting-tree service layer.
//!
//! `openroom-domain::breakout` owns the pure rules (assignment, clocks, seat
//! accounting). This module is where those rules meet rooms, credentials and
//! the immutable `Room` registry: it creates first-class child rooms with
//! their own `RoomId` (so the SFU, whiteboard, files and chat isolate by
//! construction), mints short-lived transition grants, enforces the tree
//! seat cap across Main + every active breakout, and runs the server clock
//! that closes and reaps child rooms even if the host disconnects.
//!
//! Locking order is fixed: `RoomService::rooms` first, then
//! `RoomService::breakout`. Nothing in this module locks them the other way.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use openroom_domain::breakout::{
    AssignmentMode, BreakoutError, BreakoutPhase, BreakoutSession, BreakoutTick, MoveReason,
    REAP_GRACE,
};
use openroom_domain::participant::{ParticipantId, ParticipantToken, TokenHash};
use openroom_domain::room::{EndReason, HostSeat, Participant, Room, RoomError, RoomId, RoomState};
use openroom_domain::user::DisplayName;
use openroom_proto::breakout::{
    BreakoutCloseRequest, BreakoutJoinRequest, BreakoutMemberView, BreakoutMoveDirective,
    BreakoutMoveRequest, BreakoutOpenRequest, BreakoutRoomSummary, BreakoutRoomView,
    BreakoutSnapshot, BreakoutTreeState, BreakoutYou, MoveReason as WireMoveReason, RoomSummary,
    TransitionGrant, encode_announcement, encode_state_notice, encode_time_extended,
};
use sha2_shim::hex16;

use crate::rooms::{JoinTicket, RoomService, RoomServiceError, TICKET_TTL, Ticket};

mod sha2_shim {
    use std::fmt::Write;

    /// 16 random bytes as 32 lowercase hex characters. Used for child-room
    /// suffixes and short-lived transition tokens.
    pub fn hex16() -> String {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("OS CSPRNG unavailable");
        bytes.iter().fold(String::with_capacity(32), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
    }
}

/// Default close countdown when a request leaves `countdown_secs` at zero.
pub const DEFAULT_COUNTDOWN_SECS: u16 = 30;

/// One child room's link inside an active session.
#[derive(Clone, Debug)]
pub struct ChildRoom {
    pub index: u8,
    pub room_id: String,
}

/// A breakout session anchored at its parent (Main) room.
#[derive(Clone, Debug)]
pub struct ParentSession {
    pub parent_id: String,
    pub host: ParticipantId,
    pub session: BreakoutSession,
    pub children: Vec<ChildRoom>,
    /// Token digests seen in this session's tree, for reconnect affinity: a
    /// participant who dropped mid-breakout and comes back to Main presents a
    /// token whose digest still names their assignment.
    identities: HashMap<TokenHash, ParticipantId>,
}

/// A single-use transition grant waiting to be redeemed.
#[derive(Clone, Debug)]
pub struct PendingGrant {
    pub parent_id: String,
    pub session_id: u32,
    pub participant_id: ParticipantId,
    pub name: String,
    pub target_index: u8,
    pub target_room_id: String,
    pub reason: MoveReason,
    pub expires_at: SystemTime,
    pub token_plain: String,
}

impl PendingGrant {
    fn to_grant(&self) -> TransitionGrant {
        TransitionGrant {
            session_id: self.session_id,
            target_room_index: self.target_index,
            target_room_id: self.target_room_id.clone(),
            transition_token: self.token_plain.clone(),
            reason: wire_move_reason(self.reason),
        }
    }
}

fn wire_move_reason(reason: MoveReason) -> WireMoveReason {
    match reason {
        MoveReason::Assigned => WireMoveReason::Assigned,
        MoveReason::HostMoved => WireMoveReason::HostMoved,
        MoveReason::SelfSelected => WireMoveReason::SelfSelected,
        MoveReason::SessionClosing => WireMoveReason::SessionClosing,
        MoveReason::ReturnedToMain => WireMoveReason::ReturnedToMain,
        MoveReason::HostHop => WireMoveReason::HostHop,
    }
}

/// A child room kept briefly after its session ends so a client mid-transition
/// can finish draining its old socket, then removed from the registry.
#[derive(Clone, Debug)]
pub struct ReapRoom {
    pub parent_id: String,
    pub room_id: String,
    pub reap_at: SystemTime,
}

/// All breakout state across the server. Guarded by `RoomService::breakout`.
#[derive(Default, Debug)]
pub struct BreakoutState {
    sessions: HashMap<String, ParentSession>,
    grants: HashMap<TokenHash, PendingGrant>,
    reaps: Vec<ReapRoom>,
    next_session_id: u32,
    /// Identities recognised at issue time but not yet re-seated, with the
    /// meeting-tree room they belong to and the instant their ticket expires.
    /// They count against that tree's cap so a newcomer cannot take the last
    /// slot from a member (or the host) who is reconnecting; a redeemed ticket
    /// drops its reservation.
    reservations: HashMap<ParticipantId, (String, SystemTime)>,
}

/// A host announcement to fan out over the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BreakoutAnnouncementOut {
    pub session_id: u32,
    pub seq: u32,
    pub sender_id: u64,
    pub text: String,
}

/// A help request delivered only to the host wherever in the tree they sit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BreakoutHelpOut {
    pub host_id: ParticipantId,
    pub session_id: u32,
    pub room_index: u8,
    pub requester_id: u64,
    pub requester_name: String,
}

/// Everything a mutation needs the adapter to deliver. The service mutates
/// state; the HTTP/WS adapter owns the hub and the media thread.
#[derive(Clone, Debug, Default)]
pub struct BreakoutEffects {
    /// Tree-wide state to broadcast to every room in `tree_rooms`.
    pub tree: Option<BreakoutTreeState>,
    pub tree_rooms: Vec<String>,
    /// Individual move directives; the adapter delivers each to the target
    /// participant wherever in the tree they are registered.
    pub moves: Vec<(ParticipantId, BreakoutMoveDirective)>,
    pub announcement: Option<BreakoutAnnouncementOut>,
    pub help: Option<BreakoutHelpOut>,
    /// Child rooms whose sockets should receive `RoomEnded`.
    pub ended_rooms: Vec<String>,
    /// Binary `or-rel` frames (`0x50`/`0x51`/`0x54`) to broadcast to the named
    /// rooms through the SFU datachannel fan-out.
    pub binary: Vec<(Vec<String>, Vec<u8>)>,
}

impl BreakoutEffects {
    fn broadcast_tree(&mut self, tree: BreakoutTreeState, rooms: &[String]) {
        // Binary `0x50` mirrors the tree state for clients that only listen
        // on the data channel.
        if let Some(phase) = phase_from_str(&tree.phase) {
            let summaries: Vec<RoomSummary> = tree
                .rooms
                .iter()
                .map(|r| RoomSummary {
                    index: r.index,
                    member_count: r.member_count,
                    title: r.title.clone(),
                })
                .collect();
            if summaries.len() >= usize::from(openroom_proto::breakout::MIN_BREAKOUT_ROOMS) {
                let bytes = encode_state_notice(
                    tree.session_id,
                    tree.revision,
                    phase,
                    tree.allow_self_select,
                    tree.remaining_secs,
                    tree.countdown_secs,
                    &summaries,
                );
                self.binary.push((rooms.to_vec(), bytes));
            }
        }
        self.tree = Some(tree);
        self.tree_rooms = rooms.to_vec();
    }
}

fn phase_from_str(s: &str) -> Option<openroom_proto::breakout::BreakoutPhase> {
    use openroom_proto::breakout::BreakoutPhase as WirePhase;
    match s {
        "open" => Some(WirePhase::Open),
        "closing" => Some(WirePhase::Closing),
        _ => None,
    }
}

/// Stable 64-bit identifier for the binary frames (`0x51`/`0x52`), derived
/// from the public participant hex id without leaking a credential.
pub fn participant_u64(id: &ParticipantId) -> u64 {
    let s = id.as_str();
    u64::from_str_radix(&s.chars().take(16).collect::<String>(), 16).unwrap_or_else(|_| {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in s.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    })
}

/// Remove `participant` from every room seat in the registry. Used when a
/// transition ticket redeems: the seat moves rather than duplicates. Scoped
/// by identity because public ids are minted unique per tree.
pub(crate) fn leave_tree_seats(
    rooms: &mut HashMap<String, Room>,
    participant: &ParticipantId,
    now: SystemTime,
) {
    for room in rooms.values_mut() {
        if let Some(p) = room.participant(participant).cloned() {
            let _ = room.leave(&p.token, now);
        }
    }
}

fn hash_transition(raw: &str) -> Option<TokenHash> {
    ParticipantToken::new(raw).ok().map(|t| t.hash())
}

fn mint_transition_material() -> (String, TokenHash) {
    let plain = hex16();
    let hash = hash_transition(&plain).expect("hex is a valid token");
    (plain, hash)
}

fn clean_expired_grants(state: &mut BreakoutState, now: SystemTime) {
    state.grants.retain(|_, g| g.expires_at > now);
}

fn room_is_child_of_reap(state: &BreakoutState, room_id: &str) -> bool {
    state.reaps.iter().any(|r| r.room_id == room_id)
}

/// Hold a recognised reconnect's slot until its ticket is redeemed (or its
/// 120 s ticket lifetime lapses), so a newcomer cannot fill the tree in the
/// window between the reconnect's issue and its attach.
pub(crate) fn reserve_identity(
    breakout: &std::sync::Mutex<BreakoutState>,
    room_id: &str,
    participant: &ParticipantId,
    now: SystemTime,
) {
    let mut state = breakout.lock().unwrap();
    state.reservations.retain(|_, (_, until)| *until > now);
    // Scoped to the meeting tree the reconnect is returning to: a reservation
    // in one meeting must never hold a slot against another's cap.
    let parent = find_session_for_room(&state, room_id).map(|(parent, _)| parent.to_string());
    if let Some(parent) = parent {
        state.reservations.insert(
            participant.clone(),
            (parent, now + crate::rooms::TICKET_TTL),
        );
    }
}

/// The reconnect took its seat: the reservation has done its job.
pub(crate) fn release_reservation(
    breakout: &std::sync::Mutex<BreakoutState>,
    participant: &ParticipantId,
) {
    breakout.lock().unwrap().reservations.remove(participant);
}

fn find_session_for_room<'a>(
    state: &'a BreakoutState,
    room_id: &str,
) -> Option<(&'a str, &'a ParentSession)> {
    if let Some((k, v)) = state.sessions.get_key_value(room_id) {
        return Some((k.as_str(), v));
    }
    state.sessions.values().find_map(|session| {
        if session.children.iter().any(|c| c.room_id == room_id) {
            Some((session.parent_id.as_str(), session))
        } else {
            None
        }
    })
}

fn session_for_parent_mut<'a>(
    state: &'a mut BreakoutState,
    parent_id: &str,
) -> Option<&'a mut ParentSession> {
    state.sessions.get_mut(parent_id)
}

fn tree_rooms(session: &ParentSession) -> Vec<String> {
    let mut rooms = Vec::with_capacity(session.children.len() + 1);
    rooms.push(session.parent_id.clone());
    for child in &session.children {
        rooms.push(child.room_id.clone());
    }
    rooms
}

fn tree_state(session: &ParentSession, now: SystemTime) -> BreakoutTreeState {
    let s = &session.session;
    let rooms = session
        .children
        .iter()
        .map(|child| {
            let (title, _) = s
                .room(child.index)
                .map(|r| (r.title.clone(), r.closes_at))
                .unwrap_or_else(|| (format!("Room {}", child.index), s.closes_at()));
            BreakoutRoomSummary {
                index: child.index,
                title,
                room_id: child.room_id.clone(),
                member_count: s.member_count(child.index),
            }
        })
        .collect();
    BreakoutTreeState {
        active: s.phase().is_active(),
        session_id: s.id(),
        revision: s.revision(),
        phase: s.phase().as_str().to_string(),
        allow_self_select: s.mode().allows_self_select(),
        remaining_secs: s.remaining_secs(now),
        countdown_secs: s.countdown_secs(now),
        rooms,
    }
}

/// Unique logical participants in a parent's tree: every seat in the parent
/// and its child rooms, and every pending grant. A seated participant moving
/// between rooms is counted once.
///
/// Assignments are deliberately not counted: the map keeps a participant who
/// has left the meeting (the identity is what reconnect affinity hangs on), and
/// counting ghosts would answer `TreeFull` to newcomers while seats are free.
/// A participant mid-transition holds a grant, so the move window is covered.
fn tree_participant_ids(
    rooms: &HashMap<String, Room>,
    state: &BreakoutState,
    session: &ParentSession,
) -> HashSet<ParticipantId> {
    let mut ids: HashSet<ParticipantId> = HashSet::new();
    let mut add_room = |room_id: &str| {
        if let Some(room) = rooms.get(room_id) {
            for p in room.participants() {
                ids.insert(p.id.clone());
            }
        }
    };
    add_room(&session.parent_id);
    for child in &session.children {
        add_room(&child.room_id);
    }
    for grant in state.grants.values() {
        if grant.parent_id == session.parent_id {
            ids.insert(grant.participant_id.clone());
        }
    }
    // A recognised reconnect holds its slot until its ticket is redeemed or
    // expires; expired entries are cleared before every count.
    for (pid, (parent, _)) in &state.reservations {
        if parent == &session.parent_id {
            ids.insert(pid.clone());
        }
    }
    ids
}

/// The tree-cap check for a seat about to be taken.
///
/// The ticket was minted when the tree had room, but several tickets can be
/// redeemed at once, so the count is re-checked at attach under the same locks
/// that seat the participant. A participant already in the tree (a reconnect
/// recognised by its credential) is not new and is never refused.
pub(crate) fn check_attach(
    rooms: &HashMap<String, Room>,
    breakout: &std::sync::Mutex<BreakoutState>,
    room_id: &str,
    participant: &ParticipantId,
    now: SystemTime,
) -> Result<(), RoomServiceError> {
    let mut state = breakout.lock().unwrap();
    // A reservation that lapsed between issue and attach must not hold a slot
    // against this newcomer: purge exactly as the issue-time check does.
    state.reservations.retain(|_, (_, until)| *until > now);
    let Some((parent_id, session)) = find_session_for_room(&state, room_id) else {
        return Ok(());
    };
    let cap = rooms.get(parent_id).map(|r| r.cap()).unwrap_or_default();
    let ids = tree_participant_ids(rooms, &state, session);
    if !ids.contains(participant) && ids.len() >= cap as usize {
        return Err(RoomServiceError::TreeFull { cap });
    }
    Ok(())
}

fn tree_count(
    rooms: &HashMap<String, Room>,
    state: &BreakoutState,
    session: &ParentSession,
) -> usize {
    tree_participant_ids(rooms, state, session).len()
}

fn locate_token_in_tree(
    rooms: &HashMap<String, Room>,
    session: &ParentSession,
    token_hash: &TokenHash,
) -> Option<(String, ParticipantId)> {
    for room_id in std::iter::once(session.parent_id.as_str())
        .chain(session.children.iter().map(|c| c.room_id.as_str()))
    {
        if let Some(room) = rooms.get(room_id)
            && let Some(p) = room.participant_by_token(token_hash)
        {
            return Some((room_id.to_string(), p.id.clone()));
        }
    }
    None
}

fn seat_name(
    rooms: &HashMap<String, Room>,
    session: &ParentSession,
    pid: &ParticipantId,
) -> String {
    for room_id in std::iter::once(session.parent_id.as_str())
        .chain(session.children.iter().map(|c| c.room_id.as_str()))
    {
        if let Some(room) = rooms.get(room_id)
            && let Some(p) = room.participant(pid)
        {
            return p.name.as_str().to_string();
        }
    }
    pid.as_str().to_string()
}

fn snapshot_for(
    rooms: &HashMap<String, Room>,
    state: &BreakoutState,
    session: &ParentSession,
    caller: &ParticipantId,
    caller_room_id: &str,
    now: SystemTime,
) -> BreakoutSnapshot {
    let s = &session.session;
    let is_host = caller == &session.host;
    let show_members = is_host || s.mode().allows_self_select();
    let physical_index = session
        .children
        .iter()
        .find(|c| c.room_id == caller_room_id)
        .map(|c| c.index)
        .unwrap_or(0);

    let rooms_view: Vec<BreakoutRoomView> = session
        .children
        .iter()
        .map(|child| {
            let title = s
                .room(child.index)
                .map(|r| r.title.clone())
                .unwrap_or_else(|| format!("Room {}", child.index));
            let members = if show_members {
                let mut members: Vec<BreakoutMemberView> = s
                    .assignments()
                    .iter()
                    .filter(|(_, idx)| **idx == child.index)
                    .map(|(pid, _)| BreakoutMemberView {
                        participant_id: pid.as_str().to_string(),
                        name: seat_name(rooms, session, pid),
                    })
                    .collect();
                members.sort_by(|a, b| a.participant_id.cmp(&b.participant_id));
                members
            } else {
                Vec::new()
            };
            BreakoutRoomView {
                index: child.index,
                title,
                room_id: child.room_id.clone(),
                member_count: s.member_count(child.index),
                members,
            }
        })
        .collect();

    let transition = state
        .grants
        .values()
        .find(|g| {
            g.parent_id == session.parent_id && g.participant_id == *caller && g.expires_at > now
        })
        .map(PendingGrant::to_grant);

    BreakoutSnapshot {
        active: s.phase().is_active(),
        session_id: s.id(),
        revision: s.revision(),
        phase: s.phase().as_str().to_string(),
        allow_self_select: s.mode().allows_self_select(),
        remaining_secs: s.remaining_secs(now),
        countdown_secs: s.countdown_secs(now),
        rooms: rooms_view,
        is_host,
        you: BreakoutYou {
            room_index: physical_index,
            room_id: caller_room_id.to_string(),
            transition,
        },
    }
}

// One argument per wire input of the directive: the grant needs them all and
// bundling them would hide the mapping to BreakoutMoveDirective's fields.
#[allow(clippy::too_many_arguments)]
fn make_grant(
    state: &mut BreakoutState,
    parent_id: &str,
    session_id: u32,
    participant_id: &ParticipantId,
    name: String,
    target_index: u8,
    target_room_id: &str,
    reason: MoveReason,
    now: SystemTime,
) -> BreakoutMoveDirective {
    clean_expired_grants(state, now);
    // Only the newest grant for a participant is live.
    state
        .grants
        .retain(|_, g| !(g.parent_id == parent_id && g.participant_id == *participant_id));
    let (plain, hash) = mint_transition_material();
    let expires_at = now
        .checked_add(Duration::from_secs(
            openroom_domain::breakout::TRANSITION_TTL.as_secs(),
        ))
        .unwrap_or(now);
    state.grants.insert(
        hash,
        PendingGrant {
            parent_id: parent_id.to_string(),
            session_id,
            participant_id: participant_id.clone(),
            name,
            target_index,
            target_room_id: target_room_id.to_string(),
            reason,
            expires_at,
            token_plain: plain.clone(),
        },
    );
    let revision = state
        .sessions
        .get_mut(parent_id)
        .map(|s| s.session.bump_revision())
        .unwrap_or(1);
    BreakoutMoveDirective {
        session_id,
        revision,
        target_room_index: target_index,
        target_room_id: target_room_id.to_string(),
        transition_token: plain,
        reason: wire_move_reason(reason),
    }
}

fn target_room_id(session: &ParentSession, index: u8) -> Option<String> {
    if index == 0 {
        Some(session.parent_id.clone())
    } else {
        session
            .children
            .iter()
            .find(|c| c.index == index)
            .map(|c| c.room_id.clone())
    }
}

/// What `RoomService::issue` should know before minting a ticket: reject
/// direct joins to child rooms, enforce the tree cap for newcomers, and
/// recognise a returning participant's identity for reconnect affinity.
pub(crate) fn check_issue(
    rooms: &HashMap<String, Room>,
    breakout: &std::sync::Mutex<BreakoutState>,
    room_id: &str,
    presented: Option<&TokenHash>,
    now: SystemTime,
) -> Result<Option<ParticipantId>, RoomServiceError> {
    let mut state = breakout.lock().unwrap();
    state.reservations.retain(|_, (_, until)| *until > now);
    if room_is_child_of_reap(&state, room_id) {
        return Err(RoomServiceError::BreakoutEntryRequired);
    }
    if let Some((parent_id, session)) = find_session_for_room(&state, room_id) {
        if room_id != session.parent_id {
            return Err(RoomServiceError::BreakoutEntryRequired);
        }
        let cap = rooms.get(parent_id).map(|r| r.cap()).unwrap_or_default();
        let identity = presented
            .and_then(|h| session.identities.get(h).cloned())
            .or_else(|| {
                rooms
                    .get(&session.parent_id)
                    .and_then(|room| presented.and_then(|h| room.participant_by_token(h)))
                    .map(|p| p.id.clone())
            });
        if identity.is_none() && tree_count(rooms, &state, session) >= cap as usize {
            return Err(RoomServiceError::TreeFull { cap });
        }
        return Ok(identity);
    }
    Ok(None)
}

/// After `RoomService::issue` minted a ticket: remember the new token digest
/// for reconnect affinity and, if the participant reconnected to Main while
/// their breakout is still open, return a fresh transition grant into it.
pub(crate) fn finish_issue(
    rooms: &HashMap<String, Room>,
    breakout: &std::sync::Mutex<BreakoutState>,
    room_id: &str,
    participant_id: &ParticipantId,
    token_hash: &TokenHash,
    now: SystemTime,
) -> Option<TransitionGrant> {
    let mut state = breakout.lock().unwrap();
    let (parent_id, session_id, assignment, target_id, name) = {
        let (parent_id, session) = find_session_for_room(&state, room_id)?;
        if room_id != session.parent_id {
            return None;
        }
        let idx = session.session.assignment(participant_id);
        let target = target_room_id(session, idx)?;
        (
            parent_id.to_string(),
            session.session.id(),
            idx,
            target,
            seat_name(rooms, session, participant_id),
        )
    };
    if let Some(session) = state.sessions.get_mut(&parent_id) {
        session
            .identities
            .insert(*token_hash, participant_id.clone());
    }
    if assignment == 0 {
        return None;
    }
    let directive = make_grant(
        &mut state,
        &parent_id,
        session_id,
        participant_id,
        name,
        assignment,
        &target_id,
        MoveReason::Assigned,
        now,
    );
    Some(directive.grant())
}

fn caller_in_tree(
    rooms: &HashMap<String, Room>,
    state: &BreakoutState,
    room_id: &str,
    token: &ParticipantToken,
) -> Option<(ParentSession, String, ParticipantId)> {
    // Any room in the tree resolves to its session: a member acts from
    // wherever it sits (Main or a breakout), and the host may be visiting a
    // child while it opens, moves, extends or closes the session.
    let (_, session) = find_session_for_room(state, room_id)?;
    let session = session.clone();
    let hash = token.hash();
    let (seat_room, pid) = locate_token_in_tree(rooms, &session, &hash)?;
    Some((session, seat_room, pid))
}

impl RoomService {
    /// The breakout snapshot for any room in a meeting tree (or an inactive
    /// snapshot for a plain room). `None` only when the caller holds no seat
    /// in the room/tree.
    pub fn breakout_status(
        &self,
        room_id: &str,
        token: &ParticipantToken,
        now: SystemTime,
    ) -> Option<BreakoutSnapshot> {
        let rooms = self.rooms.lock().unwrap();
        let state = self.breakout.lock().unwrap();
        let hash = token.hash();
        if let Some((parent_id, session)) = find_session_for_room(&state, room_id) {
            let (seat_room, pid) = locate_token_in_tree(&rooms, session, &hash)?;
            let _ = parent_id;
            return Some(snapshot_for(&rooms, &state, session, &pid, &seat_room, now));
        }
        // Plain room (or a child in its reap grace): answer only to a seat.
        let room = rooms.get(room_id)?;
        let seat = room.participant_by_token(&hash)?;
        let mut snap = BreakoutSnapshot::inactive(room_id);
        snap.is_host = seat.id == *room.host();
        snap.you.room_id = room_id.to_string();
        Some(snap)
    }

    /// Like [`Self::breakout_status`] but with the server clock supplied and
    /// keyed by participant id; the WS adapter uses this when a socket opens.
    pub fn breakout_snapshot_at(
        &self,
        room_id: &str,
        participant: &ParticipantId,
        now: SystemTime,
    ) -> BreakoutSnapshot {
        let rooms = self.rooms.lock().unwrap();
        let state = self.breakout.lock().unwrap();
        if let Some((_, session)) = find_session_for_room(&state, room_id) {
            for rid in std::iter::once(session.parent_id.as_str())
                .chain(session.children.iter().map(|c| c.room_id.as_str()))
            {
                if let Some(room) = rooms.get(rid)
                    && let Some(p) = room.participant(participant)
                {
                    return snapshot_for(&rooms, &state, session, &p.id, rid, now);
                }
            }
            // Not seated yet (rare): answer from the session's assignment.
            return snapshot_for(&rooms, &state, session, participant, room_id, now);
        }
        let mut snap = BreakoutSnapshot::inactive(room_id);
        if let Some(room) = rooms.get(room_id) {
            snap.is_host = room.host() == participant;
        }
        snap
    }

    // -- control plane -------------------------------------------------------

    pub fn breakout_open(
        &self,
        parent_id: &str,
        token: &ParticipantToken,
        req: &BreakoutOpenRequest,
        now: SystemTime,
    ) -> Result<(BreakoutSnapshot, BreakoutEffects), RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let mut state = self.breakout.lock().unwrap();
        let (host, host_token_hash, host_name, parent_deadline, parent_cap, mute_mode) = {
            let parent = rooms
                .get_mut(parent_id)
                .ok_or(RoomServiceError::NoSuchRoom)?;
            parent.expire_if_due(now);
            if parent.state() == RoomState::Ended {
                return Err(RoomServiceError::Breakout(BreakoutError::ParentEnded));
            }
            let host = parent.host().clone();
            let host_token_hash = parent.participant(&host).map(|p| p.token);
            let host_name = parent
                .participant(&host)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| DisplayName::new("Host").expect("valid default name"));
            (
                host,
                host_token_hash,
                host_name,
                parent.deadline(),
                parent.cap(),
                parent.mute_mode(),
            )
        };
        // A session already open for this tree is the answer, whatever the
        // caller's seat would say: refused before any lookup that assumes no
        // session exists yet. The check resolves any room in the tree, so an
        // open addressed to a child during its reap grace cannot nest a second
        // session under it.
        if find_session_for_room(&state, parent_id).is_some()
            || room_is_child_of_reap(&state, parent_id)
        {
            return Err(RoomServiceError::Breakout(BreakoutError::AlreadyOpen));
        }
        // The caller must be the host. No session exists yet, so the parent
        // room's own seat table is the tree; a reap-grace child is scanned too
        // so reopening right after a close still recognises a host who sat in
        // one.
        let hash = token.hash();
        let caller = rooms
            .get(parent_id)
            .and_then(|room| room.participant_by_token(&hash))
            .map(|p| p.id.clone())
            .or_else(|| {
                state
                    .reaps
                    .iter()
                    .filter(|r| r.parent_id == parent_id)
                    .find_map(|r| {
                        rooms
                            .get(&r.room_id)
                            .and_then(|room| room.participant_by_token(&hash))
                            .map(|p| p.id.clone())
                    })
            });
        if caller.as_ref() != Some(&host) {
            return Err(RoomServiceError::Breakout(BreakoutError::NotHost));
        } // Every seated participant across the tree is a candidate; names travel
        // with the seat so Auto/Manual assignment sees everyone.
        let mut participants: Vec<Participant> = Vec::new();
        let mut seen: HashSet<ParticipantId> = HashSet::new();
        let mut push_room = |rid: &str| {
            if let Some(room) = rooms.get(rid) {
                for p in room.participants() {
                    if seen.insert(p.id.clone()) {
                        participants.push(p.clone());
                    }
                }
            }
        };
        push_room(parent_id);
        let existing_children: Vec<String> = state
            .sessions
            .values()
            .filter(|s| s.parent_id == parent_id)
            .flat_map(|s| s.children.iter().map(|c| c.room_id.clone()))
            .collect();
        for rid in &existing_children {
            push_room(rid);
        }
        let manual: Vec<(ParticipantId, u8)> = req
            .assignments
            .iter()
            .map(|a| (ParticipantId::new(a.participant_id.clone()), a.room_index))
            .collect();
        let countdown = if req.countdown_secs == 0 {
            Duration::from_secs(u64::from(DEFAULT_COUNTDOWN_SECS))
        } else {
            Duration::from_secs(u64::from(req.countdown_secs))
        };
        state.next_session_id = state.next_session_id.wrapping_add(1).max(1);
        let session_id = state.next_session_id;
        let mut session = BreakoutSession::open(
            session_id,
            &RoomId::new(parent_id),
            &host,
            &participants,
            req.room_count,
            domain_mode(req.mode),
            Duration::from_secs(u64::from(req.duration_secs)),
            countdown,
            &req.titles,
            &manual,
            parent_deadline,
            now,
        )?;
        // The child shares the parent's deadline: the 30-hour ceiling is the
        // parent's, and the breakout clock (not the room's own expiry) owns
        // ending the child at hard close. Giving it `closes_at` would end the
        // room the moment the closing countdown starts, before the return
        // grants are issued.
        let child_deadline = parent_deadline;
        let mut children = Vec::with_capacity(usize::from(req.room_count));
        for index in 1..=req.room_count {
            let child_id = format!("{parent_id}--b{session_id}-{index}");
            let seat = HostSeat {
                id: host.clone(),
                token: host_token_hash.unwrap_or_else(host_name_token_placeholder),
                name: host_name.clone(),
            };
            let child = Room::create_child(
                RoomId::new(child_id.clone()),
                seat,
                parent_cap,
                child_deadline,
                mute_mode,
                now,
            );
            session
                .set_room_id(index, RoomId::new(child_id.clone()))
                .map_err(RoomServiceError::Breakout)?;
            rooms.insert(child_id.clone(), child);
            children.push(ChildRoom {
                index,
                room_id: child_id,
            });
        }
        let mut identities = HashMap::new();
        for room_id in
            std::iter::once(parent_id.to_string()).chain(children.iter().map(|c| c.room_id.clone()))
        {
            if let Some(room) = rooms.get(&room_id) {
                for p in room.participants() {
                    identities.insert(p.token, p.id.clone());
                }
            }
        }
        let parent_session = ParentSession {
            parent_id: parent_id.to_string(),
            host: host.clone(),
            session: session.clone(),
            children: children.clone(),
            identities,
        };
        let rooms_list = tree_rooms(&parent_session);
        let current_room_of = |pid: &ParticipantId| -> u8 {
            if let Some(room) = rooms.get(parent_id)
                && room.participant(pid).is_some()
            {
                return 0;
            }
            for child in &children {
                if let Some(room) = rooms.get(&child.room_id)
                    && room.participant(pid).is_some()
                {
                    return child.index;
                }
            }
            0
        };
        // Directives for everyone assigned away from where they sit now.
        let mut effects = BreakoutEffects::default();
        let assignments: Vec<(ParticipantId, u8)> = session
            .assignments()
            .iter()
            .map(|(pid, idx)| (pid.clone(), *idx))
            .collect();
        // Insert the session first so make_grant sees its revision and identity.
        state.sessions.insert(parent_id.to_string(), parent_session);
        for (pid, idx) in assignments {
            let current = current_room_of(&pid);
            if idx == 0 || idx == current {
                continue;
            }
            let Some(target) =
                target_room_id(state.sessions.get(parent_id).expect("just inserted"), idx)
            else {
                continue;
            };
            let name = {
                let s = state.sessions.get(parent_id).expect("just inserted");
                seat_name(&rooms, s, &pid)
            };
            let directive = make_grant(
                &mut state,
                parent_id,
                session_id,
                &pid,
                name,
                idx,
                &target,
                MoveReason::Assigned,
                now,
            );
            effects.moves.push((pid, directive));
        }
        let tree = {
            let s = state.sessions.get(parent_id).expect("just inserted");
            tree_state(s, now)
        };
        effects.broadcast_tree(tree, &rooms_list);
        let snap = {
            let s = state.sessions.get(parent_id).expect("just inserted");
            let caller_pid = caller.expect("checked host");
            let seat_room = locate_seat_room(&rooms, s, &caller_pid);
            snapshot_for(&rooms, &state, s, &caller_pid, &seat_room, now)
        };
        self.persist(&rooms)?;
        Ok((snap, effects))
    }

    pub fn breakout_move(
        &self,
        parent_id: &str,
        token: &ParticipantToken,
        req: &BreakoutMoveRequest,
        now: SystemTime,
    ) -> Result<BreakoutEffects, RoomServiceError> {
        let rooms = self.rooms.lock().unwrap();
        let mut state = self.breakout.lock().unwrap();
        // The path may name any room in the tree (the host visiting one and
        // using a control there); every lookup below is anchored at the
        // session's parent.
        let resolved = {
            let Some((resolved, _)) = find_session_for_room(&state, parent_id) else {
                return Err(RoomServiceError::Breakout(BreakoutError::NotOpen));
            };
            resolved.to_string()
        };
        let parent_id = resolved.as_str();
        let caller = locate_token_in_tree_from_map(&rooms, &state, parent_id, &token.hash())
            .map(|(_, pid)| pid);
        let parent_host = rooms
            .get(parent_id)
            .map(|r| r.host().clone())
            .ok_or(RoomServiceError::NoSuchRoom)?;
        if caller.as_ref() != Some(&parent_host) {
            return Err(RoomServiceError::Breakout(BreakoutError::NotHost));
        }
        let (host, session_id, assignments_now, child_rooms) = {
            let Some(session) = state.sessions.get(parent_id) else {
                return Err(RoomServiceError::Breakout(BreakoutError::NotOpen));
            };
            (
                session.host.clone(),
                session.session.id(),
                session
                    .session
                    .assignments()
                    .contains_key(&ParticipantId::new(req.participant_id.clone())),
                tree_rooms(session),
            )
        };
        let target_pid = ParticipantId::new(req.participant_id.clone());
        let valid = assignments_now
            || child_rooms.iter().any(|rid| {
                rooms
                    .get(rid)
                    .is_some_and(|r| r.participant(&target_pid).is_some())
            })
            || rooms
                .get(parent_id)
                .is_some_and(|r| r.participant(&target_pid).is_some());
        if !valid {
            return Err(RoomServiceError::Breakout(
                BreakoutError::UnknownParticipant,
            ));
        }
        let (revision, target) = {
            let session = state.sessions.get_mut(parent_id).expect("checked");
            session
                .session
                .set_assignment(&target_pid, req.room_index)?;
            let rev = session.session.revision();
            let target = target_room_id(session, req.room_index).ok_or(
                RoomServiceError::Breakout(BreakoutError::RoomIndex(req.room_index)),
            )?;
            (rev, target)
        };
        let _ = (host, revision);
        let name = {
            let s = state.sessions.get(parent_id).expect("checked");
            seat_name(&rooms, s, &target_pid)
        };
        let current = current_index_of(
            &rooms,
            state.sessions.get(parent_id).expect("checked"),
            &target_pid,
        );
        let mut effects = BreakoutEffects::default();
        if current != req.room_index {
            let directive = make_grant(
                &mut state,
                parent_id,
                session_id,
                &target_pid,
                name,
                req.room_index,
                &target,
                MoveReason::HostMoved,
                now,
            );
            effects.moves.push((target_pid, directive));
        }
        let tree = tree_state(state.sessions.get(parent_id).expect("checked"), now);
        effects.broadcast_tree(tree, &child_rooms);
        Ok(effects)
    }

    pub fn breakout_join(
        &self,
        parent_id: &str,
        token: &ParticipantToken,
        req: &BreakoutJoinRequest,
        now: SystemTime,
    ) -> Result<BreakoutEffects, RoomServiceError> {
        let rooms = self.rooms.lock().unwrap();
        let mut state = self.breakout.lock().unwrap();
        clean_expired_grants(&mut state, now);
        let (session, _seat_room, pid) = caller_in_tree(&rooms, &state, parent_id, token)
            .ok_or(RoomServiceError::Breakout(BreakoutError::NotOpen))?;
        let parent_id = session.parent_id.as_str();
        let is_host = pid == session.host;
        let phase = session.session.phase();
        let current = current_index_of(&rooms, &session, &pid);
        if !is_host {
            if req.room_index != 0 {
                // Self-select only while open and only in SelfSelect mode.
                if phase != BreakoutPhase::Open
                    || !session.session.may_move(false, &pid, &pid, req.room_index)
                {
                    return Err(RoomServiceError::Breakout(BreakoutError::NotPermitted));
                }
            } else if current == 0 {
                // Already in Main: harmless no-op.
                let mut effects = BreakoutEffects::default();
                let tree = tree_state(&session, now);
                effects.broadcast_tree(tree, &tree_rooms(&session));
                return Ok(effects);
            }
        }
        let target = target_room_id(&session, req.room_index).ok_or(RoomServiceError::Breakout(
            BreakoutError::RoomIndex(req.room_index),
        ))?;
        let session_id = session.session.id();
        let reason = if is_host {
            MoveReason::HostHop
        } else if req.room_index == 0 {
            MoveReason::ReturnedToMain
        } else {
            MoveReason::SelfSelected
        };
        let name = seat_name(&rooms, &session, &pid);
        if let Some(s) = session_for_parent_mut(&mut state, parent_id) {
            // The logical position follows every accepted move, member or
            // host: it drives the snapshot's member counts and the reconnect
            // affinity, so a self-select or a return to Main that did not
            // update it would list the member in the wrong room and drag them
            // back on the next reconnect.
            s.session.set_assignment(&pid, req.room_index)?;
        }
        let tree_rooms_now = tree_rooms(state.sessions.get(parent_id).expect("checked"));
        let mut effects = BreakoutEffects::default();
        if current != req.room_index {
            let directive = make_grant(
                &mut state,
                parent_id,
                session_id,
                &pid,
                name,
                req.room_index,
                &target,
                reason,
                now,
            );
            effects.moves.push((pid, directive));
        }
        let tree = tree_state(state.sessions.get(parent_id).expect("checked"), now);
        effects.broadcast_tree(tree, &tree_rooms_now);
        Ok(effects)
    }

    pub fn breakout_announce(
        &self,
        parent_id: &str,
        token: &ParticipantToken,
        text: &str,
        now: SystemTime,
    ) -> Result<BreakoutEffects, RoomServiceError> {
        let rooms = self.rooms.lock().unwrap();
        let mut state = self.breakout.lock().unwrap();
        if !openroom_domain::breakout::is_valid_text(
            text,
            openroom_domain::breakout::MAX_ANNOUNCEMENT_BYTES,
        ) {
            return Err(RoomServiceError::Breakout(BreakoutError::Announcement));
        }
        let (session, _, pid) = caller_in_tree(&rooms, &state, parent_id, token)
            .ok_or(RoomServiceError::Breakout(BreakoutError::NotOpen))?;
        let parent_id = session.parent_id.as_str();
        if pid != session.host {
            return Err(RoomServiceError::Breakout(BreakoutError::NotHost));
        }
        if !session.session.phase().is_active() {
            return Err(RoomServiceError::Breakout(BreakoutError::NotOpen));
        }
        let (session_id, seq) = {
            let s = session_for_parent_mut(&mut state, parent_id).expect("checked");
            (s.session.id(), s.session.next_announcement_seq())
        };
        let rooms_list = tree_rooms(state.sessions.get(parent_id).expect("checked"));
        let sender_id = participant_u64(&pid);
        let bytes = encode_announcement(session_id, seq, sender_id, text);
        let _ = now;
        Ok(BreakoutEffects {
            announcement: Some(BreakoutAnnouncementOut {
                session_id,
                seq,
                sender_id,
                text: text.to_string(),
            }),
            tree_rooms: rooms_list.clone(),
            binary: vec![(rooms_list, bytes)],
            ..BreakoutEffects::default()
        })
    }

    pub fn breakout_extend(
        &self,
        parent_id: &str,
        token: &ParticipantToken,
        added_secs: u32,
        now: SystemTime,
    ) -> Result<BreakoutEffects, RoomServiceError> {
        let mut rooms = self.rooms.lock().unwrap();
        let mut state = self.breakout.lock().unwrap();
        let (session, _, pid) = caller_in_tree(&rooms, &state, parent_id, token)
            .ok_or(RoomServiceError::Breakout(BreakoutError::NotOpen))?;
        let parent_id = session.parent_id.as_str();
        if pid != session.host {
            return Err(RoomServiceError::Breakout(BreakoutError::NotHost));
        }
        let parent_deadline = rooms.get(parent_id).and_then(|r| r.deadline());
        let (revision, remaining, session_id) = {
            let s = session_for_parent_mut(&mut state, parent_id).expect("checked");
            let remaining = s.session.extend(
                Duration::from_secs(u64::from(added_secs)),
                parent_deadline,
                now,
            )?;
            (s.session.revision(), remaining, s.session.id())
        };
        // Children keep sharing the parent's deadline (the 30-hour ceiling);
        // the breakout clock ends them at hard close.
        let deadline = parent_deadline;
        let children: Vec<String> = state
            .sessions
            .get(parent_id)
            .expect("checked")
            .children
            .iter()
            .map(|c| c.room_id.clone())
            .collect();
        for child_id in &children {
            if let Some(room) = rooms.get_mut(child_id) {
                room.set_deadline(deadline);
            }
        }
        let rooms_list = tree_rooms(state.sessions.get(parent_id).expect("checked"));
        let mut effects = BreakoutEffects::default();
        let bytes = encode_time_extended(session_id, revision, added_secs, remaining);
        effects.binary.push((rooms_list.clone(), bytes));
        let tree = tree_state(state.sessions.get(parent_id).expect("checked"), now);
        effects.broadcast_tree(tree, &rooms_list);
        let _ = self.persist(&rooms);
        Ok(effects)
    }

    pub fn breakout_close(
        &self,
        parent_id: &str,
        token: &ParticipantToken,
        req: &BreakoutCloseRequest,
        now: SystemTime,
    ) -> Result<BreakoutEffects, RoomServiceError> {
        let rooms = self.rooms.lock().unwrap();
        let mut state = self.breakout.lock().unwrap();
        let (session, _, pid) = caller_in_tree(&rooms, &state, parent_id, token)
            .ok_or(RoomServiceError::Breakout(BreakoutError::NotOpen))?;
        let parent_id = session.parent_id.as_str();
        if pid != session.host {
            return Err(RoomServiceError::Breakout(BreakoutError::NotHost));
        }
        if !session.session.phase().is_active() {
            return Err(RoomServiceError::Breakout(BreakoutError::NotOpen));
        }
        let parent_deadline = rooms.get(parent_id).and_then(|r| r.deadline());
        let countdown = Duration::from_secs(u64::from(req.countdown_secs));
        let tick = {
            let s = session_for_parent_mut(&mut state, parent_id).expect("checked");
            s.session.begin_close(countdown, parent_deadline, now)
        };
        let mut effects = BreakoutEffects::default();
        match tick {
            BreakoutTick::HardClosed => {
                hard_close_session(&rooms, &mut state, parent_id, now, &mut effects);
            }
            BreakoutTick::EnterClosing { .. } => {
                let rooms_list = tree_rooms(state.sessions.get(parent_id).expect("checked"));
                let tree = tree_state(state.sessions.get(parent_id).expect("checked"), now);
                effects.broadcast_tree(tree, &rooms_list);
            }
            BreakoutTick::None => {}
        }
        Ok(effects)
    }

    pub fn breakout_help(
        &self,
        parent_id: &str,
        token: &ParticipantToken,
        now: SystemTime,
    ) -> Result<BreakoutEffects, RoomServiceError> {
        let rooms = self.rooms.lock().unwrap();
        let mut state = self.breakout.lock().unwrap();
        let (session, seat_room, pid) = caller_in_tree(&rooms, &state, parent_id, token)
            .ok_or(RoomServiceError::Breakout(BreakoutError::NotOpen))?;
        let parent_id = session.parent_id.as_str();
        let index = session
            .children
            .iter()
            .find(|c| c.room_id == seat_room)
            .map(|c| c.index)
            .ok_or(RoomServiceError::Breakout(BreakoutError::NotPermitted))?;
        if !session.session.phase().is_active() {
            return Err(RoomServiceError::Breakout(BreakoutError::NotOpen));
        }
        {
            let s = session_for_parent_mut(&mut state, parent_id).expect("checked");
            s.session.request_help(index, now)?;
        }
        let name = seat_name(&rooms, &session, &pid);
        Ok(BreakoutEffects {
            help: Some(BreakoutHelpOut {
                host_id: session.host.clone(),
                session_id: session.session.id(),
                room_index: index,
                requester_id: participant_u64(&pid),
                requester_name: name,
            }),
            ..BreakoutEffects::default()
        })
    }

    /// Redeem a breakout transition token at `POST /join` for `room_id`.
    pub fn issue_breakout(
        &self,
        room_id: &str,
        name: DisplayName,
        presented: Option<&ParticipantToken>,
        transition_token: &str,
        now: SystemTime,
    ) -> Result<JoinTicket, RoomServiceError> {
        let _ = presented;
        let mut rooms = self.rooms.lock().unwrap();
        let mut state = self.breakout.lock().unwrap();
        clean_expired_grants(&mut state, now);
        let Some(hash) = hash_transition(transition_token) else {
            return Err(RoomServiceError::BreakoutEntryRequired);
        };
        let Some(grant) = state.grants.get(&hash).cloned() else {
            return Err(RoomServiceError::BreakoutEntryRequired);
        };
        if grant.expires_at <= now || grant.target_room_id != room_id {
            return Err(RoomServiceError::BreakoutEntryRequired);
        }
        let Some(target_room) = rooms.get_mut(room_id) else {
            return Err(RoomServiceError::NoSuchRoom);
        };
        target_room.expire_if_due(now);
        if target_room.state() == RoomState::Ended {
            return Err(RoomError::RoomEnded.into());
        }
        if grant.target_index != 0 && !state.sessions.contains_key(&grant.parent_id) {
            return Err(RoomServiceError::BreakoutEntryRequired);
        }
        state.grants.remove(&hash);
        let (_tid, token) = crate::rooms::mint_identity();
        // Keep the logical participant id across the move.
        let participant_id = grant.participant_id.clone();
        let ticket = Ticket {
            room_id: room_id.to_string(),
            participant_id: participant_id.clone(),
            name,
            issued_at: now,
            transfer: true,
            recognized: true,
        };
        let token_hash = token.hash();
        {
            let mut tickets = self.tickets.lock().unwrap();
            tickets.retain(|_, t| now.duration_since(t.issued_at).unwrap_or_default() < TICKET_TTL);
            tickets.insert(token_hash, ticket);
        }
        if let Some(session) = state.sessions.get_mut(&grant.parent_id) {
            session
                .identities
                .insert(token_hash, participant_id.clone());
        }
        Ok(JoinTicket {
            participant_id,
            token,
            transition: None,
        })
    }

    /// Server clock tick: advances open → closing → hard-closed at deadlines,
    /// clamps to parent deadlines, reaps child rooms after the grace window,
    /// and runs independently of any host connection.
    pub fn tick_breakouts(&self, now: SystemTime) -> BreakoutEffects {
        let mut rooms = self.rooms.lock().unwrap();
        let mut state = self.breakout.lock().unwrap();
        let mut effects = BreakoutEffects::default();
        clean_expired_grants(&mut state, now);

        let parent_ids: Vec<String> = state.sessions.keys().cloned().collect();
        for parent_id in parent_ids {
            let parent_gone = match rooms.get_mut(&parent_id) {
                Some(parent) => {
                    parent.expire_if_due(now);
                    parent.state() == RoomState::Ended
                }
                None => true,
            };
            if parent_gone {
                // A child never outlives its parent: end them all now.
                let children: Vec<String> = state
                    .sessions
                    .get(&parent_id)
                    .map(|s| s.children.iter().map(|c| c.room_id.clone()).collect())
                    .unwrap_or_default();
                for child_id in &children {
                    if let Some(child) = rooms.get_mut(child_id) {
                        child.end_by_server(EndReason::Expired);
                    }
                    effects.ended_rooms.push(child_id.clone());
                    state.reaps.push(ReapRoom {
                        parent_id: parent_id.clone(),
                        room_id: child_id.clone(),
                        reap_at: now + REAP_GRACE,
                    });
                }
                if let Some(session) = state.sessions.remove(&parent_id) {
                    let list = tree_rooms(&session);
                    let tree = BreakoutTreeState::inactive();
                    effects.broadcast_tree(tree, &list);
                }
                continue;
            }
            let parent_deadline = rooms.get(&parent_id).and_then(|r| r.deadline());
            let tick = state
                .sessions
                .get_mut(&parent_id)
                .map(|s| s.session.tick(now, parent_deadline))
                .unwrap_or(BreakoutTick::None);
            match tick {
                BreakoutTick::None => {}
                BreakoutTick::EnterClosing { .. } => {
                    if let Some(session) = state.sessions.get(&parent_id) {
                        let list = tree_rooms(session);
                        let tree = tree_state(session, now);
                        effects.broadcast_tree(tree, &list);
                    }
                }
                BreakoutTick::HardClosed => {
                    hard_close_session(&rooms, &mut state, &parent_id, now, &mut effects);
                }
            }
        }

        // Reap children whose grace elapsed: end the room and remove it from
        // the registry so 30-hour meetings cannot accumulate child rooms.
        let mut due: Vec<ReapRoom> = Vec::new();
        state.reaps.retain(|r| {
            if r.reap_at <= now {
                due.push(r.clone());
                false
            } else {
                true
            }
        });
        let resumed = !due.is_empty();
        for reap in due {
            if let Some(room) = rooms.get_mut(&reap.room_id) {
                room.end_by_server(EndReason::Expired);
            }
            rooms.remove(&reap.room_id);
            effects.ended_rooms.push(reap.room_id);
        }
        if resumed {
            let _ = self.persist(&rooms);
        }
        effects
    }
}

/// End every active session whose child rooms exist, issuing return-to-Main
/// directives to everyone assigned to a breakout or seated in a child.
fn hard_close_session(
    rooms: &HashMap<String, Room>,
    state: &mut BreakoutState,
    parent_id: &str,
    now: SystemTime,
    effects: &mut BreakoutEffects,
) {
    // Read what the close needs without removing the session yet: the return
    // directives are minted below, and each one takes a fresh revision that
    // clients deduplicate on. Minting after removal would stamp them all with
    // revision 1 and every barrier would drop them as stale.
    let Some(entry) = state.sessions.get(parent_id) else {
        return;
    };
    let list = tree_rooms(entry);
    let session_id = entry.session.id();
    // Who must return: assigned to a room plus anyone physically seated in a
    // child (a host hop may not have an assignment entry).
    let mut targets: HashMap<ParticipantId, String> = HashMap::new();
    for (pid, idx) in entry.session.assignments() {
        if *idx != 0 {
            targets.insert(pid.clone(), seat_name(rooms, entry, pid));
        }
    }
    for child in &entry.children {
        if let Some(room) = rooms.get(&child.room_id) {
            for p in room.participants() {
                targets
                    .entry(p.id.clone())
                    .or_insert_with(|| p.name.as_str().to_string());
            }
        }
    }
    let children: Vec<String> = entry.children.iter().map(|c| c.room_id.clone()).collect();
    // Everyone left in the tree returns to Main.
    for (pid, name) in targets {
        let directive = make_grant(
            state,
            parent_id,
            session_id,
            &pid,
            name,
            0,
            parent_id,
            MoveReason::SessionClosing,
            now,
        );
        effects.moves.push((pid, directive));
    }
    let revision = state
        .sessions
        .get(parent_id)
        .map(|s| s.session.revision())
        .unwrap_or(1);
    state.sessions.remove(parent_id);
    for child_id in children {
        state.reaps.push(ReapRoom {
            parent_id: parent_id.to_string(),
            room_id: child_id,
            reap_at: now + REAP_GRACE,
        });
    }
    let mut inactive = BreakoutTreeState::inactive();
    inactive.revision = revision;
    effects.broadcast_tree(inactive, &list);
    // Inactive tree has no state notice binary; template broadcasts the JSON
    // state to every room so clients switch to Main.
}

fn domain_mode(mode: openroom_proto::breakout::AssignmentMode) -> AssignmentMode {
    match mode {
        openroom_proto::breakout::AssignmentMode::Auto => AssignmentMode::Auto,
        openroom_proto::breakout::AssignmentMode::Manual => AssignmentMode::Manual,
        openroom_proto::breakout::AssignmentMode::SelfSelect => AssignmentMode::SelfSelect,
    }
}

fn locate_seat_room(
    rooms: &HashMap<String, Room>,
    session: &ParentSession,
    pid: &ParticipantId,
) -> String {
    for rid in std::iter::once(session.parent_id.as_str())
        .chain(session.children.iter().map(|c| c.room_id.as_str()))
    {
        if rooms.get(rid).is_some_and(|r| r.participant(pid).is_some()) {
            return rid.to_string();
        }
    }
    session.parent_id.clone()
}

fn current_index_of(
    rooms: &HashMap<String, Room>,
    session: &ParentSession,
    pid: &ParticipantId,
) -> u8 {
    for child in &session.children {
        if rooms
            .get(&child.room_id)
            .is_some_and(|r| r.participant(pid).is_some())
        {
            return child.index;
        }
    }
    0
}

fn locate_token_in_tree_from_map(
    rooms: &HashMap<String, Room>,
    state: &BreakoutState,
    parent_id: &str,
    hash: &TokenHash,
) -> Option<(String, ParticipantId)> {
    let session = state.sessions.get(parent_id)?;
    locate_token_in_tree(rooms, session, hash)
}

fn host_name_token_placeholder() -> TokenHash {
    // A child room created with a parent host whose credential digest was not
    // found (the host seat was already absent from a restored store): the
    // digest is unreachable by construction, and tree-level host checks use
    // the parent host's ParticipantId anyway.
    let tok =
        ParticipantToken::new("ffffffffffffffffffffffffffffffff").expect("valid placeholder token");
    tok.hash()
}

#[cfg(test)]
mod tests {
    use super::*;
    use openroom_domain::entitle::Limits;
    use openroom_domain::room::{MuteMode, PasscodeVerified};

    fn token(raw: &str) -> ParticipantToken {
        ParticipantToken::new(raw).expect("a hex token")
    }

    /// A service with one Main room whose host is seated, plus a guest, and a
    /// plan cap chosen by the test.
    fn service_with_room(
        cap: u32,
        meeting_duration: Option<Duration>,
    ) -> (RoomService, ParticipantToken, ParticipantToken) {
        let service = RoomService::new();
        let host_token = token("0123456789abcdef0123456789abcdef");
        let guest_token = token("fedcba9876543210fedcba9876543210");
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let mut room = Room::create(
            RoomId::new("main-room"),
            HostSeat {
                id: ParticipantId::new("host-1"),
                token: host_token.hash(),
                name: DisplayName::new("Host").expect("a name"),
            },
            None,
            &Limits {
                max_room_participants: cap,
                max_live_rooms_per_user: 2,
                max_meeting_duration: meeting_duration,
            },
            MuteMode::Allow,
            now,
        );
        room.join(
            guest_token.hash(),
            ParticipantId::new("guest-1"),
            DisplayName::new("Guest").expect("a name"),
            PasscodeVerified,
            now,
        )
        .expect("the guest is seated");
        service
            .rooms
            .lock()
            .unwrap()
            .insert("main-room".to_string(), room);
        (service, host_token, guest_token)
    }

    fn open_request(duration_secs: u32) -> BreakoutOpenRequest {
        BreakoutOpenRequest {
            room_count: 2,
            mode: openroom_proto::breakout::AssignmentMode::Auto,
            duration_secs,
            countdown_secs: 5,
            titles: Vec::new(),
            assignments: Vec::new(),
        }
    }

    /// The server clock is the meeting's authority, not the host's socket:
    /// open -> closing -> hard closed -> reaped, driven only by `now`.
    #[test]
    fn the_server_clock_closes_returns_and_reaps_without_a_host_connection() {
        let (service, host_token, _guest_token) = service_with_room(50, None);
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let (snapshot, _effects) = service
            .breakout_open("main-room", &host_token, &open_request(60), now)
            .expect("the host opens the rooms");
        assert!(snapshot.active);
        let child = snapshot.rooms[0].room_id.clone();

        // At the open deadline the session enters its closing countdown.
        let effects = service.tick_breakouts(now + Duration::from_secs(61));
        assert_eq!(
            effects.tree.as_ref().map(|t| t.phase.as_str()),
            Some("closing"),
            "the clock starts the countdown"
        );
        let closing_rev = effects.tree.as_ref().expect("a tree").revision;

        // One second past the countdown the session hard-closes: every breakout
        // member is handed a return directive and the children are scheduled
        // for the reap.
        let effects = service.tick_breakouts(now + Duration::from_secs(66));
        assert!(
            !effects.moves.is_empty(),
            "the clock returns breakout members with no host request"
        );
        // Each return must be deduplicatable against the countdown's own
        // revision: a directive stamped at revision 1 would be dropped by
        // every client barrier as stale.
        for (_, directive) in &effects.moves {
            assert!(
                directive.revision > closing_rev,
                "return revision {} is not past the countdown's {}",
                directive.revision,
                closing_rev
            );
        }
        assert_eq!(effects.tree.as_ref().map(|t| t.active), Some(false));

        // After the grace window the child room is gone from the registry.
        let effects = service.tick_breakouts(now + Duration::from_secs(72));
        assert!(effects.ended_rooms.contains(&child));
        assert!(
            !service.rooms.lock().unwrap().contains_key(&child),
            "the child was reaped, not kept for the meeting's life"
        );
    }

    /// A parent that hits its own deadline ends every child at once: the
    /// breakout never outlives the room it belongs to.
    #[test]
    fn a_parent_expiry_ends_every_child() {
        let (service, host_token, _guest_token) =
            service_with_room(50, Some(Duration::from_secs(30)));
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let (snapshot, _effects) = service
            .breakout_open("main-room", &host_token, &open_request(600), now)
            .expect("open");
        // The session was clamped to the parent's remaining 30 s.
        assert!(snapshot.remaining_secs <= 30, "{}", snapshot.remaining_secs);
        let child = snapshot.rooms[0].room_id.clone();

        let effects = service.tick_breakouts(now + Duration::from_secs(31));
        assert!(
            effects.ended_rooms.contains(&child),
            "the parent's expiry ends the child"
        );
        assert_eq!(effects.tree.as_ref().map(|t| t.active), Some(false));
        assert!(service.breakout.lock().unwrap().sessions.is_empty());
    }
}
