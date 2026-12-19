//! Breakout rooms: the desktop UI state and its handlers.
//!
//! The rules live in `openroom_client_core::breakout` (the assignment and the
//! transition barrier) and the wire types in `openroom_proto::breakout`; this
//! module is the desktop model that carries them: the latest tree and snapshot,
//! the barrier that drains one room before the next join, the host's help
//! queue, the broadcast toast and the manager's draft state. `app.rs` routes the
//! messages; `screens/meeting.rs` draws the state.
//!
//! The barrier is the critical part. A move directive never switches the room
//! in one step: the old room is drained completely (share and annotation
//! overlay, file transfers, collab surfaces, media) before the target join is
//! even sent, and every drain fact is marked on the barrier rather than
//! assumed. The media stop is the one fact awaited from its owner: it is
//! marked only when the media thread's own `Ended` (or `Failed`) arrives. The
//! file step marks the fact once the worker has been told to cancel (the
//! worker's `PartGuard` owns the `.part` deletion), so the fact means "the
//! old room's transfers are cancelled", not "their bytes are already gone".

use std::collections::HashMap;
use std::time::Duration;

use iced::Task;

use openroom_client_core::breakout::transition::{
    HelpAlert, HelpQueue, MAX_ANTI_HERD_JITTER_MS, TransitionAction, TransitionBarrier,
    TransitionPhase, TransitionTarget, toast_alive,
};
use openroom_client_core::http::ApiError;
use openroom_client_core::join::{JoinFailure, JoinPhase, Role};
use openroom_client_core::secret::Secret;
use openroom_proto::api::{Issued, JoinRoom};
use openroom_proto::breakout::{
    AssignmentMode, BreakoutAssignment, BreakoutMoveDirective, BreakoutOpenRequest,
    BreakoutRoomSummary, BreakoutSnapshot, BreakoutTreeState, HELP_REQUEST_COOLDOWN_MS,
    MAX_BREAKOUT_DURATION_SECS, MAX_BREAKOUT_ROOMS, MAX_CLOSE_COUNTDOWN_SECS,
    MIN_BREAKOUT_DURATION_SECS, MIN_BREAKOUT_ROOMS,
};

use crate::app::{
    App, Message, Notice, bump_join_seq, close_share_picker, media_handle, reaction_now_ms, seat,
    stop_own_share_for_whiteboard, teardown_meeting_state,
};
use crate::i18n::{self, K};
use crate::media;
use crate::net;
use crate::screens::Screen;
use crate::timer::Delay;
use crate::whiteboard::{AnnState, WbState};

/// One broadcast toast: the host's sentence and when it started (the 8 s TTL
/// is measured from here).
#[derive(Clone, Debug)]
pub struct Toast {
    pub text: String,
    pub started_ms: u64,
}

/// The seat this client held before a transition: everything the fallback to
/// Main needs when the target room refuses the join. The token is a copy of
/// the seat's, made for this one fallback purpose.
pub struct RetainedSeat {
    pub room_id: String,
    pub passcode: String,
    pub token: Secret,
    pub display_name: String,
    /// The role the seat held. The join answer carries no role, so the
    /// transition re-seats with this one instead of demoting a hopping host.
    pub role: Role,
    /// The camera and microphone state to reopen with after the switch; the
    /// old media thread is gone by then, so it is captured before the drain.
    pub cam_on: bool,
    pub mic_on: bool,
}

/// The host's setup draft. Kept across the manager closing and reopening so a
/// half-filled form is not lost to a stray click.
#[derive(Clone, Debug)]
pub struct SetupDraft {
    pub rooms: u8,
    pub mode: AssignmentMode,
    pub duration_secs: u32,
    pub countdown_secs: u16,
    pub custom_minutes: String,
    pub titles: Vec<String>,
    /// participant id -> room index (0 = Main/unassigned).
    pub assignments: HashMap<String, u8>,
}

impl Default for SetupDraft {
    fn default() -> Self {
        Self {
            rooms: MIN_BREAKOUT_ROOMS,
            mode: AssignmentMode::Auto,
            duration_secs: 600,
            countdown_secs: 30,
            custom_minutes: String::new(),
            titles: Vec::new(),
            assignments: HashMap::new(),
        }
    }
}

impl SetupDraft {
    /// The title field for room `index` (1-based), empty when never typed.
    pub fn title(&self, index: u8) -> &str {
        usize::from(index)
            .checked_sub(1)
            .and_then(|i| self.titles.get(i))
            .map_or("", String::as_str)
    }

    pub fn set_title(&mut self, index: u8, value: String) {
        let i = usize::from(index).saturating_sub(1);
        if self.titles.len() <= i {
            self.titles.resize(i + 1, String::new());
        }
        self.titles[i] = value;
    }

    pub fn assignment(&self, participant_id: &str) -> u8 {
        self.assignments.get(participant_id).copied().unwrap_or(0)
    }

    /// The open request this draft describes. Titles keep their room position
    /// (a blank middle title is sent as blank, so a later title stays on its
    /// room) and trailing blanks are dropped; assignments are sent only in
    /// Manual mode, where the host named them.
    pub fn open_request(&self) -> BreakoutOpenRequest {
        let room_count = self.rooms.clamp(MIN_BREAKOUT_ROOMS, MAX_BREAKOUT_ROOMS);
        let mut titles: Vec<String> = (1..=room_count)
            .map(|k| self.title(k).trim().to_string())
            .collect();
        while titles.last().is_some_and(|title| title.is_empty()) {
            titles.pop();
        }
        let assignments = if self.mode == AssignmentMode::Manual {
            let mut rows: Vec<(String, u8)> = self
                .assignments
                .iter()
                .filter(|(_, room)| (1..=room_count).contains(*room))
                .map(|(participant, room)| (participant.clone(), *room))
                .collect();
            rows.sort();
            rows.into_iter()
                .map(|(participant_id, room_index)| BreakoutAssignment {
                    participant_id,
                    room_index,
                })
                .collect()
        } else {
            Vec::new()
        };
        BreakoutOpenRequest {
            room_count,
            mode: self.mode,
            duration_secs: self
                .duration_secs
                .clamp(MIN_BREAKOUT_DURATION_SECS, MAX_BREAKOUT_DURATION_SECS),
            countdown_secs: self.countdown_secs.min(MAX_CLOSE_COUNTDOWN_SECS),
            titles,
            assignments,
        }
    }
}

/// Everything the desktop keeps about breakout rooms.
pub struct BreakoutUi {
    /// The tree-wide state, from the socket. `inactive` before the first frame.
    pub tree: BreakoutTreeState,
    /// When `tree` landed: the local countdown is derived from it.
    pub tree_received_ms: u64,
    /// This client's own view, from the snapshot endpoint.
    pub snapshot: Option<BreakoutSnapshot>,
    /// The drain-then-connect state machine.
    pub barrier: TransitionBarrier,
    /// Help requests waiting for the host.
    pub help: HelpQueue,
    /// The host's broadcast, drawn above the stage until it expires.
    pub toast: Option<Toast>,
    /// A one-line refusal or status (the manager shows it).
    pub notice: Option<String>,
    /// The room the meeting originally joined. A transition changes the
    /// current room but never this one.
    pub root_room_id: String,
    /// The credential and device state to fall back with.
    pub retained: Option<RetainedSeat>,
    /// The one-shot wake-up for the anti-herd jitter.
    pub jitter: Option<Delay>,
    /// A fallback join to Main is in flight.
    pub pending_fallback: bool,
    /// The host manager panel is open.
    pub manager_open: bool,
    pub setup: SetupDraft,
    pub announce_text: String,
    /// When this participant last asked for help (the 30 s cooldown).
    pub last_help_ms: Option<u64>,
    /// The participant whose Move/Assign disclosure is expanded.
    pub move_open: Option<String>,
    /// The last announcement `(session_id, seq)`, so a WS + `or-rel`
    /// duplicate is one toast.
    pub last_announcement: Option<(u32, u32)>,
}

impl Default for BreakoutUi {
    fn default() -> Self {
        Self {
            tree: BreakoutTreeState::inactive(),
            tree_received_ms: 0,
            snapshot: None,
            barrier: TransitionBarrier::new(),
            help: HelpQueue::new(),
            toast: None,
            notice: None,
            root_room_id: String::new(),
            retained: None,
            jitter: None,
            pending_fallback: false,
            manager_open: false,
            setup: SetupDraft::default(),
            announce_text: String::new(),
            last_help_ms: None,
            move_open: None,
            last_announcement: None,
        }
    }
}

impl BreakoutUi {
    /// Whether this client sits inside a breakout room.
    pub fn in_breakout(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.you.room_index > 0)
    }

    pub fn my_room_index(&self) -> u8 {
        self.snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.you.room_index)
    }

    pub fn my_room_id(&self) -> Option<&str> {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.you.room_id.as_str())
    }

    /// Whether the close countdown is running.
    pub fn is_closing(&self) -> bool {
        self.tree.phase == "closing"
    }

    /// The remaining time, counted down locally from the last tree frame. The
    /// server is the authority and every mutation re-sends the number, so the
    /// local clock only smooths the display between frames.
    pub fn remaining_secs(&self, now_ms: u64) -> u32 {
        if !self.tree.active {
            return 0;
        }
        let elapsed = now_ms.saturating_sub(self.tree_received_ms) / 1000;
        let elapsed = elapsed.min(u64::from(u32::MAX)) as u32;
        self.tree.remaining_secs.saturating_sub(elapsed)
    }

    /// Whether the transition overlay must stay up: the barrier is draining or
    /// joining, or the fallback join is in flight.
    pub fn overlay_visible(&self) -> bool {
        self.barrier.phase().is_transitioning() || self.pending_fallback
    }

    /// The room index the overlay names, when a transition has one.
    pub fn transition_room(&self) -> Option<u8> {
        self.barrier
            .phase()
            .target()
            .map(|target| target.room_index)
    }

    /// Seconds left on the help cooldown (0 when the button is live again).
    pub fn help_cooldown_secs(&self, now_ms: u64) -> u64 {
        let Some(last) = self.last_help_ms else {
            return 0;
        };
        let elapsed = now_ms.saturating_sub(last);
        if elapsed >= HELP_REQUEST_COOLDOWN_MS {
            0
        } else {
            (HELP_REQUEST_COOLDOWN_MS - elapsed).div_ceil(1000)
        }
    }

    /// Whether this client may moderate the breakout session. The server's
    /// rule is the actual host identity (a co-host may moderate the room but
    /// not the breakout), so the manager follows the same rule rather than
    /// drawing controls every press would be refused on.
    pub fn host(&self, app: &App) -> bool {
        matches!(app.my_role(), Some(Role::Host))
            || self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.is_host)
    }

    /// Whether the dock draws the Breakout Rooms control: a host always (it is
    /// the way to open a session), a member only while a session is active and
    /// they may act in it (self-select, or they are already inside one).
    pub fn dock_visible(&self, app: &App) -> bool {
        let live = app
            .meeting
            .as_ref()
            .is_some_and(|meeting| meeting.live.is_some());
        // "Inside a breakout" is known from the seat too (the current room is
        // not the root), so a member whose snapshot has not landed yet still
        // keeps the control.
        let inside = self.in_breakout()
            || app.phase.seated().is_some_and(|seat| {
                !self.root_room_id.is_empty() && seat.room_id != self.root_room_id
            });
        live && (self.host(app) || (self.tree.active && (self.tree.allow_self_select || inside)))
    }
}

/// What the breakout widgets send. One variant per interaction, like every
/// other message family in the app.
#[derive(Clone, Debug)]
pub enum BreakoutMsg {
    ToggleManager,
    CloseManager,
    RoomsDelta(i32),
    SetMode(AssignmentMode),
    SetDuration(u32),
    CustomMinutes(String),
    CustomMinutesSubmit,
    SetCountdown(u16),
    TitleInput(u8, String),
    AssignOpen(String),
    Assign(String, u8),
    OpenSession,
    JoinRoom(u8),
    MoveParticipant(String, u8),
    AnnounceInput(String),
    SendAnnouncement,
    Extend,
    CloseAll,
    HelpRoom(u8),
    AskHelp,
    ReturnToMain,
    DismissToast,
    DismissNotice,
    JitterElapsed,
}

// -- inbound events ----------------------------------------------------------

/// The authoritative breakout snapshot (REST/WS): the room list with members,
/// this client's own position, and possibly a transition grant to redeem.
pub fn on_breakout_snapshot(app: &mut App, snapshot: BreakoutSnapshot) {
    let now = reaction_now_ms();
    app.breakout.tree_received_ms = now;
    app.breakout.tree = BreakoutTreeState {
        active: snapshot.active,
        session_id: snapshot.session_id,
        revision: snapshot.revision,
        phase: snapshot.phase.clone(),
        allow_self_select: snapshot.allow_self_select,
        remaining_secs: snapshot.remaining_secs,
        countdown_secs: snapshot.countdown_secs,
        rooms: snapshot
            .rooms
            .iter()
            .map(|room| BreakoutRoomSummary {
                index: room.index,
                title: room.title.clone(),
                room_id: room.room_id.clone(),
                member_count: room.member_count,
            })
            .collect(),
    };
    // The snapshot is the only frame that names this client's own room, so it
    // is where the root is learned when the first breakout state arrives
    // before any move directive. Only from Main: a snapshot taken inside a
    // breakout names the child room, and the root must never move there.
    if app.breakout.root_room_id.is_empty() && snapshot.you.room_index == 0 {
        app.breakout.root_room_id = snapshot.you.room_id.clone();
    }
    if !snapshot.active {
        app.breakout.help.clear();
        app.breakout.toast = None;
    }
    // Reconnect affinity: a seated participant reconnecting to Main is told by
    // the grant where it really belongs. Ignored while a transition already
    // runs - its own dedup would refuse the same frame anyway - and when the
    // session is no longer active (there is nowhere to move).
    if snapshot.active
        && let Some(grant) = snapshot.you.transition.clone()
        && app.breakout.barrier.phase().is_idle()
    {
        let parent = app.breakout.root_room_id.clone();
        let jitter = jitter_ms(app.me().unwrap_or_default());
        begin_transition(
            app,
            TransitionTarget::from_grant(&grant, snapshot.revision, parent),
            jitter,
        );
    }
    app.breakout.snapshot = Some(snapshot);
}

/// The tree-wide breakout state, fanned out to every room on every mutation.
pub fn on_breakout_tree(app: &mut App, tree: BreakoutTreeState) {
    let was_active = app.breakout.tree.active;
    app.breakout.tree_received_ms = reaction_now_ms();
    app.breakout.tree = tree;
    if !app.breakout.tree.active {
        // The session is over: nothing queued for it survives.
        app.breakout.help.clear();
        app.breakout.toast = None;
        app.breakout.move_open = None;
        app.breakout.last_announcement = None;
    } else if !was_active {
        // A fresh session starts with an empty queue, not the last one's.
        app.breakout.help.clear();
    }
}

/// This participant was moved: the barrier drains the old room first.
pub fn on_breakout_move(app: &mut App, directive: BreakoutMoveDirective) {
    ensure_root(app);
    let parent = app.breakout.root_room_id.clone();
    let target = TransitionTarget::from_directive(&directive, parent);
    let jitter = jitter_ms(app.me().unwrap_or_default());
    begin_transition(app, target, jitter);
}

/// A host broadcast: one toast, eight seconds, deduplicated across the two
/// delivery paths.
pub fn on_breakout_announcement(
    app: &mut App,
    session_id: u32,
    seq: u32,
    sender_id: u64,
    text: String,
) {
    if let Some((last_session, last_seq)) = app.breakout.last_announcement
        && last_session == session_id
        && seq <= last_seq
    {
        return;
    }
    app.breakout.last_announcement = Some((session_id, seq));
    app.breakout.toast = Some(Toast {
        text,
        started_ms: reaction_now_ms(),
    });
    tracing::debug!(session_id, seq, sender_id, "breakout announcement received");
}

/// A member asked the host for help: queued per room, capped, deduplicated.
pub fn on_breakout_help(
    app: &mut App,
    session_id: u32,
    room_index: u8,
    requester_id: u64,
    requester_name: String,
) {
    app.breakout.help.push(HelpAlert {
        session_id,
        room_index,
        requester_id,
        requester_name,
        received_at_ms: reaction_now_ms(),
    });
}

/// A breakout call was refused.
pub fn on_breakout_error(app: &mut App, sentence: String) {
    tracing::debug!(error = %sentence, "breakout call refused");
    app.breakout.notice = Some(sentence.clone());
    app.moderation_notice = Some(sentence);
}

// -- the transition barrier --------------------------------------------------

/// Start one transition: remember what a fallback needs, then drain.
/// Returns false when a transition is already in flight or the directive is a
/// duplicate/stale `(session_id, revision)`.
fn begin_transition(app: &mut App, target: TransitionTarget, jitter: u64) -> bool {
    // A notification for the room this client already sits in is not a move:
    // the grant in a snapshot and the WS directive can both describe it, with
    // different revisions, so the barrier's dedup alone would not catch the
    // second one after the first completed.
    if app.breakout.snapshot.as_ref().is_some_and(|snapshot| {
        snapshot.you.room_index == target.room_index && snapshot.you.room_id == target.room_id
    }) {
        return false;
    }
    let now = reaction_now_ms();
    if !app.breakout.barrier.begin_transition(target, jitter, now) {
        return false;
    }
    remember_seat(app);
    tracing::debug!(
        room = %app
            .breakout
            .barrier
            .phase()
            .target()
            .map(|target| target.room_id.as_str())
            .unwrap_or_default(),
        "breakout transition started"
    );
    drain_old_room(app);
    true
}

/// The root room: where this client first joined. Learned from the seat (or
/// the form before a seat exists) and never overwritten afterwards.
fn ensure_root(app: &mut App) {
    if !app.breakout.root_room_id.is_empty() {
        return;
    }
    // A snapshot taken inside a child room must not name that child as the
    // root; the typed room (or the host's created ID) is Main then.
    let in_main = app
        .breakout
        .snapshot
        .as_ref()
        .is_none_or(|snapshot| snapshot.you.room_index == 0);
    let root = match &app.phase {
        JoinPhase::Seated(seat) if in_main => seat.room_id.clone(),
        _ => {
            let typed = app.prejoin.room.trim();
            if typed.is_empty() {
                app.form.room.trim().to_string()
            } else {
                typed.to_string()
            }
        }
    };
    app.breakout.root_room_id = root;
}

/// Capture the credential, passcode and device state before the old room is
/// drained. Only the first transition of a meeting needs it: later ones keep
/// falling back to the same Main room and seat.
fn remember_seat(app: &mut App) {
    let cam_on = app
        .meeting
        .as_ref()
        .and_then(|meeting| meeting.camera.as_ref())
        .map_or(app.prejoin.cam, |camera| camera.is_on());
    let mic_on = app
        .meeting
        .as_ref()
        .and_then(|meeting| meeting.mic)
        .map_or(app.prejoin.mic, |mic| mic.sending);
    // The credential is kept from the first transition; the device state is
    // refreshed every time, so the next room reopens what is on now.
    if let Some(retained) = &mut app.breakout.retained {
        retained.cam_on = cam_on;
        retained.mic_on = mic_on;
        return;
    }
    let passcode = match &app.phase {
        JoinPhase::Seated(seat) => match seat.role {
            Role::Host => app.form.passcode.clone(),
            Role::CoHost | Role::Guest => app.prejoin.passcode.clone(),
        },
        _ => app.prejoin.passcode.clone(),
    };
    let (room_id, token, display_name) = match &app.phase {
        JoinPhase::Seated(seat) => (
            app.breakout.root_room_id.clone(),
            Secret::new(seat.token.expose()),
            seat.display_name.clone(),
        ),
        _ => (
            app.breakout.root_room_id.clone(),
            Secret::new(String::new()),
            app.form.name.trim().to_string(),
        ),
    };
    app.breakout.retained = Some(RetainedSeat {
        room_id,
        passcode,
        token,
        display_name,
        role: app.phase.seated().map_or(Role::Guest, |seat| seat.role),
        cam_on,
        mic_on,
    });
}

/// The drain: every surface the old room owns is stopped and forgotten, and
/// each barrier fact is marked only after its step actually ran.
fn drain_old_room(app: &mut App) {
    // (a) Share and annotation: stop this client's share (the same sequence the
    // whiteboard uses to take the stage), then drop the annotation mirror (its
    // overlay handle's Drop shuts the Win32 thread).
    stop_own_share_for_whiteboard(app);
    // (c) Collab surfaces: the whiteboard, annotation and reaction mirrors
    // belong to the old room's channels, and their tickers would keep
    // redrawing pictures nobody can see.
    app.wb = WbState::default();
    app.ann = AnnState::default();
    app.reaction_overlay.clear();
    app.reaction_ticker = None;
    app.reactions_picker_open = false;
    app.breakout.barrier.mark_overlay_closed();
    // (b) File transfers: the worker is told to cancel them; its own guards
    // delete the part files, so the fact records the cancellation request.
    app.files.reset();
    app.breakout.barrier.mark_files_cleaned();
    // (d) Media last, and only the asynchronous fact: `Ended`/`Failed` from
    // the thread marks it. With no live thread there is nothing to drain.
    if let Some(handle) = media_handle(app) {
        handle.send(media::Command::Stop);
    } else {
        app.breakout.barrier.mark_media_stopped();
    }
    advance_transition(app);
}

/// Advance the barrier and act on its answer: connect now, fall back to Main,
/// or arm the one-shot jitter wake-up.
fn advance_transition(app: &mut App) {
    let now = reaction_now_ms();
    match app.breakout.barrier.tick(now) {
        Some(TransitionAction::ConnectTarget(target)) => {
            app.breakout.jitter = None;
            connect_target(app, &target);
        }
        Some(TransitionAction::FallbackToMain { room_id, error }) => {
            app.breakout.jitter = None;
            app.breakout.notice = Some(i18n::fill(
                i18n::t(app.lang, K::BreakoutJoinFailed),
                &[("reason", error)],
            ));
            fallback_to_main(app, &room_id);
        }
        None => {
            // The jitter window just opened: wake the app once with a Delay
            // rather than busy-looping until the clock passes it.
            let wait = match app.breakout.barrier.phase() {
                TransitionPhase::WaitingJitter { connect_at_ms, .. } => {
                    connect_at_ms.saturating_sub(now)
                }
                _ => 0,
            };
            if wait > 0 && app.breakout.jitter.is_none() {
                app.breakout.jitter = Some(Delay::start(Duration::from_millis(wait)));
            }
        }
    }
}

/// Send the target join with the transition token. The join answer comes back
/// through `net::Event::Joined` and is routed to [`on_join_reply`].
fn connect_target(app: &mut App, target: &TransitionTarget) {
    let Some(net) = app.net.clone() else {
        // Without a signalling handle no join can be sent, so do not leave the
        // overlay waiting on a reply that can never arrive.
        app.breakout.notice = Some(i18n::t(app.lang, K::ErrNetwork).to_string());
        app.breakout.barrier.reset();
        return;
    };
    let name = app.breakout.retained.as_ref().map_or_else(
        || app.form.name.trim().to_string(),
        |seat| seat.display_name.clone(),
    );
    let passcode = app.breakout.retained.as_ref().map_or_else(
        || app.prejoin.passcode.clone(),
        |seat| seat.passcode.clone(),
    );
    bump_join_seq(app);
    let seq = app.join_seq;
    app.phase = JoinPhase::Joining {
        room_id: target.room_id.clone(),
    };
    tracing::debug!(
        room = %target.room_id,
        room_index = target.room_index,
        "breakout target join sent"
    );
    net.send(net::Command::Join {
        seq,
        room_id: target.room_id.clone(),
        body: JoinRoom {
            display_name: name,
            passcode,
            token: None,
            transition_token: Some(target.transition_token.clone()),
        },
    });
}

/// The target refused: rejoin Main with the retained credential instead of
/// stranding the participant on a lobby screen.
fn fallback_to_main(app: &mut App, room_id: &str) {
    let Some(retained) = app.breakout.retained.as_ref() else {
        app.breakout.notice = Some(i18n::t(app.lang, K::BreakoutFallback).to_string());
        return;
    };
    let display_name = retained.display_name.clone();
    let passcode = retained.passcode.clone();
    let token = retained.token.expose().to_string();
    let Some(net) = app.net.clone() else {
        app.breakout.notice = Some(i18n::t(app.lang, K::ErrNetwork).to_string());
        return;
    };
    bump_join_seq(app);
    let seq = app.join_seq;
    app.phase = JoinPhase::Joining {
        room_id: room_id.to_string(),
    };
    app.breakout.pending_fallback = true;
    tracing::warn!(room = %room_id, "breakout target refused; rejoining Main");
    net.send(net::Command::Join {
        seq,
        room_id: room_id.to_string(),
        body: JoinRoom {
            display_name,
            passcode,
            token: Some(token),
            transition_token: None,
        },
    });
}

/// Whether the next join answer belongs to the breakout transition (the target
/// join or the fallback to Main) rather than the ordinary join screen.
pub fn wants_join_reply(app: &App) -> bool {
    app.breakout.barrier.phase().is_transitioning() || app.breakout.pending_fallback
}

/// The join answer while a transition or its fallback is in flight. The caller
/// checks [`wants_join_reply`] first; this consumes the answer either way.
pub fn on_join_reply(app: &mut App, result: Result<Issued, ApiError>) {
    if !wants_join_reply(app) {
        return;
    }
    match result {
        Ok(issued) => {
            let fallback = std::mem::take(&mut app.breakout.pending_fallback);
            let target = app.breakout.barrier.phase().target().cloned();
            let joined_room = issued.room_id.clone();
            let name = app.breakout.retained.as_ref().map_or_else(
                || app.form.name.trim().to_string(),
                |seat| seat.display_name.clone(),
            );
            let (cam, mic) = app
                .breakout
                .retained
                .as_ref()
                .map_or((app.prejoin.cam, app.prejoin.mic), |seat| {
                    (seat.cam_on, seat.mic_on)
                });
            let passcode = app
                .breakout
                .retained
                .as_ref()
                .map_or(String::new(), |seat| seat.passcode.clone());
            // A host hopping into a breakout is still the host: the join
            // answer carries no role, so the seat's role is re-applied
            // rather than demoting the caller to guest for the rest of the
            // meeting.
            let role = app
                .breakout
                .retained
                .as_ref()
                .map_or(Role::Guest, |retained| retained.role);
            app.phase = JoinPhase::Seated(seat(&issued, role, &name));
            // The new media thread's Tier-2 rebuild re-joins with whatever
            // passcode the pre-join holds; after the switch the guest role
            // reads that field, so carry the one this participant joined with.
            if !passcode.is_empty() {
                app.prejoin.passcode = passcode;
            }
            app.enter_meeting(&name, cam, mic);
            // The snapshot is the HUD's notion of "where am I"; the server
            // will send the authoritative one on the new room's socket, but
            // until then the answer's own room id is what we know. A target
            // join answered with a different room means the server put us
            // back in Main (the breakout was gone), so the HUD must not
            // claim a child room.
            let room_index = if fallback {
                0
            } else {
                target
                    .as_ref()
                    .filter(|target| target.room_id == joined_room)
                    .map_or(0, |target| target.room_index)
            };
            if let Some(snapshot) = app.breakout.snapshot.as_mut() {
                snapshot.you.transition = None;
                snapshot.you.room_id = joined_room;
                snapshot.you.room_index = room_index;
            }
            app.breakout.barrier.on_target_joined();
            if fallback {
                app.breakout.notice = Some(i18n::t(app.lang, K::BreakoutFallback).to_string());
            }
        }
        Err(error) => {
            let failure = net::describe(&error);
            let reason = failure_sentence(&failure);
            if app.breakout.pending_fallback {
                // Even Main refused: the meeting is genuinely over, so say so
                // on the pre-join screen rather than leave a dead overlay up.
                app.breakout.pending_fallback = false;
                app.breakout.notice = Some(i18n::fill(
                    i18n::t(app.lang, K::BreakoutJoinFailed),
                    &[("reason", reason.clone())],
                ));
                teardown_meeting_state(app, true);
                app.meeting = None;
                app.phase = JoinPhase::Failed(failure);
                app.screen = Screen::Prejoin;
                app.notice = Some(Notice {
                    heading: i18n::t(app.lang, K::ErrJoinFailed).to_string(),
                    detail: Some(reason),
                    retryable: error_retryable(&error),
                });
                return;
            }
            if let Some(TransitionAction::FallbackToMain { room_id, .. }) =
                app.breakout.barrier.on_target_failed(reason.clone())
            {
                app.breakout.jitter = None;
                app.breakout.toast = Some(Toast {
                    text: i18n::fill(
                        i18n::t(app.lang, K::BreakoutJoinFailed),
                        &[("reason", reason)],
                    ),
                    started_ms: reaction_now_ms(),
                });
                fallback_to_main(app, &room_id);
            }
        }
    }
}

fn error_retryable(error: &ApiError) -> bool {
    match error {
        ApiError::Refused(failure) => failure.is_retryable(),
        ApiError::Transport(_) | ApiError::Decode(_) => true,
    }
}

/// One line for a join failure: the server's own sentence when it has one,
/// the classified code otherwise.
fn failure_sentence(failure: &JoinFailure) -> String {
    match failure {
        JoinFailure::WrongRoomOrPassword { server_says }
        | JoinFailure::Locked { server_says }
        | JoinFailure::Full { server_says }
        | JoinFailure::RateLimited { server_says }
        | JoinFailure::AtCapacity { server_says }
        | JoinFailure::InvalidInput { server_says }
        | JoinFailure::Refused { server_says }
        | JoinFailure::Server { server_says, .. } => server_says.clone(),
        JoinFailure::Network(text) => text.clone(),
        other => other.code().to_string(),
    }
}

/// The drain reached its media fact: `Ended` for the old thread. Returns true
/// when a transition was in flight and the event was consumed as that fact.
pub fn absorb_ended(app: &mut App) -> bool {
    // Only the drain waits for this fact. A later Ended (a failure path sends
    // both Failed and Ended) must not touch the session the transition is
    // already joining.
    if !matches!(
        app.breakout.barrier.phase(),
        TransitionPhase::DrainingOldRoom { .. }
    ) {
        return false;
    }
    app.breakout.barrier.mark_media_stopped();
    if let Some(meeting) = &mut app.meeting {
        meeting.live = None;
        meeting.mic = None;
        meeting.camera = None;
    }
    advance_transition(app);
    true
}

/// The drain reached its media fact through a failure instead of a clean end.
/// The transition still proceeds: a dead old thread is exactly what the drain
/// waits for.
pub fn absorb_failed(app: &mut App, message: &str) -> bool {
    if !matches!(
        app.breakout.barrier.phase(),
        TransitionPhase::DrainingOldRoom { .. }
    ) {
        return false;
    }
    tracing::debug!(
        error = message,
        "media failed while draining; the transition continues"
    );
    app.breakout.barrier.mark_media_stopped();
    if let Some(meeting) = &mut app.meeting {
        meeting.live = None;
        meeting.mic = None;
        meeting.camera = None;
    }
    advance_transition(app);
    true
}

/// The anti-herd jitter, seeded from the participant id so two clients moved
// the same millisecond do not join the same millisecond.
fn jitter_ms(participant_id: &str) -> u64 {
    // The same FNV-1a derivation the wire uses for sender ids.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in participant_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash % (MAX_ANTI_HERD_JITTER_MS + 1)
}

// -- outgoing controls -------------------------------------------------------

fn send_breakout(app: &App, room: String, action: media::BreakoutAction) {
    if let Some(handle) = media_handle(app) {
        handle.send(media::Command::Breakout { room, action });
    }
}

/// The room a host control addresses: Main, the room the meeting joined.
/// Falls back to the seated room (or the form) only if the root was never
/// recorded, so a first press before any snapshot still reaches the server.
fn host_room(app: &App) -> String {
    if !app.breakout.root_room_id.is_empty() {
        return app.breakout.root_room_id.clone();
    }
    if let Some(seat) = app.phase.seated() {
        return seat.room_id.clone();
    }
    if let Some(retained) = &app.breakout.retained {
        return retained.room_id.clone();
    }
    app.prejoin.room.clone()
}

fn send_host(app: &App, action: media::BreakoutAction) {
    send_breakout(app, host_room(app), action);
}

/// A member action addresses the room this participant currently sits in.
fn send_member(app: &App, action: media::BreakoutAction) {
    let room = app
        .breakout
        .my_room_id()
        .map(str::to_string)
        .or_else(|| app.phase.seated().map(|seat| seat.room_id.clone()))
        .unwrap_or_default();
    send_breakout(app, room, action);
}

fn refresh_room(app: &App) {
    if app.breakout.in_breakout() {
        send_member(app, media::BreakoutAction::Refresh);
    } else {
        send_host(app, media::BreakoutAction::Refresh);
    }
}

// -- messages ----------------------------------------------------------------

/// The breakout family's one entry point from `app::update`.
pub fn on_msg(app: &mut App, msg: BreakoutMsg) -> Task<Message> {
    // While a room switch runs, the overlay owns the screen: only its own
    // timer and the toast dismissal are still meaningful. (The overlay does
    // not capture pointer events outside its card, so the guard is the real
    // protection for the controls behind it.)
    if app.breakout.overlay_visible()
        && !matches!(msg, BreakoutMsg::JitterElapsed | BreakoutMsg::DismissToast)
    {
        return Task::none();
    }
    match msg {
        BreakoutMsg::ToggleManager => toggle_manager(app),
        BreakoutMsg::CloseManager => app.breakout.manager_open = false,
        BreakoutMsg::RoomsDelta(delta) => {
            let rooms = i32::from(app.breakout.setup.rooms) + delta;
            app.breakout.setup.rooms =
                rooms.clamp(i32::from(MIN_BREAKOUT_ROOMS), i32::from(MAX_BREAKOUT_ROOMS)) as u8;
        }
        BreakoutMsg::SetMode(mode) => app.breakout.setup.mode = mode,
        BreakoutMsg::SetDuration(secs) => {
            app.breakout.setup.duration_secs = secs;
            app.breakout.setup.custom_minutes.clear();
        }
        BreakoutMsg::CustomMinutes(value) => app.breakout.setup.custom_minutes = value,
        BreakoutMsg::CustomMinutesSubmit => {
            if let Ok(minutes) = app.breakout.setup.custom_minutes.trim().parse::<u32>()
                && minutes > 0
            {
                app.breakout.setup.duration_secs = minutes
                    .saturating_mul(60)
                    .clamp(MIN_BREAKOUT_DURATION_SECS, MAX_BREAKOUT_DURATION_SECS);
            }
        }
        BreakoutMsg::SetCountdown(secs) => app.breakout.setup.countdown_secs = secs,
        BreakoutMsg::TitleInput(index, value) => app.breakout.setup.set_title(index, value),
        BreakoutMsg::AssignOpen(participant) => {
            app.breakout.move_open =
                if app.breakout.move_open.as_deref() == Some(participant.as_str()) {
                    None
                } else {
                    Some(participant)
                };
        }
        BreakoutMsg::Assign(participant, room) => {
            app.breakout.setup.assignments.insert(participant, room);
            app.breakout.move_open = None;
        }
        BreakoutMsg::OpenSession => {
            let request = app.breakout.setup.open_request();
            send_host(app, media::BreakoutAction::Open(request));
        }
        BreakoutMsg::JoinRoom(index) => {
            send_member(app, media::BreakoutAction::Join { room_index: index });
        }
        BreakoutMsg::MoveParticipant(participant_id, room_index) => {
            app.breakout.move_open = None;
            send_host(
                app,
                media::BreakoutAction::Move {
                    participant_id,
                    room_index,
                },
            );
        }
        BreakoutMsg::AnnounceInput(value) => app.breakout.announce_text = value,
        BreakoutMsg::SendAnnouncement => {
            let text = app.breakout.announce_text.trim().to_string();
            if !text.is_empty() {
                send_host(app, media::BreakoutAction::Announce(text));
                app.breakout.announce_text.clear();
            }
        }
        BreakoutMsg::Extend => send_host(app, media::BreakoutAction::Extend(300)),
        BreakoutMsg::CloseAll => send_host(
            app,
            media::BreakoutAction::Close {
                countdown_secs: app.breakout.setup.countdown_secs,
            },
        ),
        BreakoutMsg::HelpRoom(index) => {
            app.breakout.help.dismiss_room(index);
            send_member(app, media::BreakoutAction::Join { room_index: index });
        }
        BreakoutMsg::AskHelp => {
            let now = reaction_now_ms();
            if app.breakout.help_cooldown_secs(now) == 0 {
                send_member(app, media::BreakoutAction::Help);
                app.breakout.last_help_ms = Some(now);
            }
        }
        BreakoutMsg::ReturnToMain => {
            send_member(app, media::BreakoutAction::Join { room_index: 0 });
        }
        BreakoutMsg::DismissToast => app.breakout.toast = None,
        BreakoutMsg::DismissNotice => app.breakout.notice = None,
        BreakoutMsg::JitterElapsed => {
            app.breakout.jitter = None;
            advance_transition(app);
        }
    }
    Task::none()
}

fn toggle_manager(app: &mut App) {
    let open = !app.breakout.manager_open;
    app.breakout.manager_open = open;
    if open {
        // One overlay at a time, like every other picker here.
        app.settings_open = false;
        app.devices_open = false;
        app.reactions_picker_open = false;
        close_share_picker(app);
        ensure_root(app);
        refresh_room(app);
    }
}

/// Called once per frame tick: expires the toast and lets the barrier advance
/// even if the jitter Delay fired late.
pub fn on_tick(app: &mut App) {
    expire_toast(app, reaction_now_ms());
    advance_transition(app);
}

fn expire_toast(app: &mut App, now_ms: u64) {
    if app
        .breakout
        .toast
        .as_ref()
        .is_some_and(|toast| !toast_alive(toast.started_ms, now_ms))
    {
        app.breakout.toast = None;
    }
}

/// Meeting controls that are inert while a room switch is in flight: the old
/// room's dock actions would address a session that is already draining.
pub fn blocks_controls(app: &App, message: &Message) -> bool {
    if !app.breakout.overlay_visible() {
        return false;
    }
    matches!(
        message,
        Message::ToggleMic
            | Message::ToggleCam
            | Message::ToggleHand
            | Message::ToggleReactions
            | Message::SendReaction(_)
            | Message::ToggleShare
            | Message::SetShareAudio(_)
            | Message::ToggleShareAudio
            | Message::StartShare(_)
            | Message::RefreshShareTargets
            | Message::ToggleDevices
            | Message::ToggleSettings
            | Message::PickMic(_)
            | Message::PickSpeaker(_)
            | Message::PickCamera(_)
            | Message::TogglePanel(_)
            | Message::ChatSubmit
            | Message::FilePick
            | Message::FilesDropped(_)
            | Message::FileDownload(_)
            | Message::FileCancel(_)
            | Message::FileWithdraw(_)
            | Message::Stage(_)
            | Message::GalleryPageDelta(_)
            | Message::Whiteboard(_)
            | Message::Ann(_)
            | Message::Moderate(_)
            | Message::ArmRemove(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use openroom_client_core::breakout::transition::BROADCAST_TOAST_MS;
    use openroom_proto::breakout::MoveReason;

    fn target(revision: u64) -> TransitionTarget {
        TransitionTarget {
            session_id: 4,
            revision,
            room_index: 2,
            room_id: "main--b4-2".into(),
            parent_room_id: "main".into(),
            transition_token: "0123456789abcdef0123456789abcdef".into(),
            reason: MoveReason::Assigned,
        }
    }

    fn directive(revision: u64) -> BreakoutMoveDirective {
        BreakoutMoveDirective {
            session_id: 4,
            revision,
            target_room_index: 2,
            target_room_id: "main--b4-2".into(),
            transition_token: "0123456789abcdef0123456789abcdef".into(),
            reason: MoveReason::Assigned,
        }
    }

    fn app() -> App {
        let mut app = crate::app::test_model(Screen::Meeting);
        app.breakout.root_room_id = "main".into();
        app
    }

    #[test]
    fn a_transition_never_connects_before_all_three_drain_facts() {
        let mut barrier = TransitionBarrier::new();
        assert!(barrier.begin_transition(target(1), 0, 0));
        barrier.mark_overlay_closed();
        barrier.mark_files_cleaned();
        assert_eq!(barrier.tick(0), None, "connected without the media stop");
        barrier.mark_media_stopped();
        assert!(matches!(
            barrier.tick(0),
            Some(TransitionAction::ConnectTarget(_))
        ));
    }

    #[test]
    fn the_media_end_is_a_barrier_fact_not_a_meeting_failure() {
        let mut app = app();
        // With no transition in flight the ordinary Ended path stays in charge.
        assert!(!absorb_ended(&mut app));
        assert!(app.breakout.barrier.begin_transition(target(1), 0, 0));
        assert!(absorb_ended(&mut app));
        // The media fact alone is not enough: files and overlay were not drained.
        assert!(matches!(
            app.breakout.barrier.phase(),
            TransitionPhase::DrainingOldRoom {
                media_stopped: true,
                files_cleaned: false,
                overlay_closed: false,
                ..
            }
        ));
        app.breakout.barrier.mark_files_cleaned();
        app.breakout.barrier.mark_overlay_closed();
        assert!(matches!(
            app.breakout.barrier.tick(0),
            Some(TransitionAction::ConnectTarget(_))
        ));
    }

    #[test]
    fn a_duplicate_move_directive_starts_no_second_transition() {
        let mut app = app();
        // Jitter 0 keeps the test single-threaded: no Delay is armed.
        assert!(begin_transition(
            &mut app,
            TransitionTarget::from_directive(&directive(7), "main"),
            0
        ));
        assert_eq!(app.breakout.barrier.dedup().last(), Some((4, 7)));
        // The exact same frame again (WS + or-rel): refused by dedup.
        assert!(!begin_transition(
            &mut app,
            TransitionTarget::from_directive(&directive(7), "main"),
            0
        ));
        assert_eq!(app.breakout.barrier.dedup().last(), Some((4, 7)));
        // An older revision is stale, a newer one is accepted after the first
        // transition has settled.
        assert!(!begin_transition(
            &mut app,
            TransitionTarget::from_directive(&directive(6), "main"),
            0
        ));
    }

    #[test]
    fn a_refused_target_falls_back_to_main() {
        let mut app = app();
        assert!(app.breakout.barrier.begin_transition(target(1), 0, 0));
        app.breakout.barrier.mark_media_stopped();
        app.breakout.barrier.mark_files_cleaned();
        app.breakout.barrier.mark_overlay_closed();
        assert!(matches!(
            app.breakout.barrier.tick(0),
            Some(TransitionAction::ConnectTarget(_))
        ));
        // No net handle in the test model: the fallback records the failure
        // instead of sending, and the barrier returns to Idle.
        on_join_reply(&mut app, Err(ApiError::Refused(JoinFailure::Ended)));
        assert!(app.breakout.barrier.phase().is_idle());
        assert!(app.breakout.notice.is_some());
    }

    #[test]
    fn the_help_queue_is_capped_and_deduplicated_per_room() {
        let mut app = app();
        for room in 1..=12u8 {
            on_breakout_help(&mut app, 3, room, u64::from(room), format!("p{room}"));
        }
        assert_eq!(
            app.breakout.help.len(),
            openroom_client_core::breakout::MAX_HELP_QUEUE
        );
        // A repeat from room 5 replaces its slot instead of adding one.
        on_breakout_help(&mut app, 3, 5, 5, "p5 again".into());
        assert_eq!(
            app.breakout.help.len(),
            openroom_client_core::breakout::MAX_HELP_QUEUE
        );
        assert_eq!(
            app.breakout
                .help
                .iter()
                .filter(|alert| alert.room_index == 5)
                .count(),
            1
        );
    }

    #[test]
    fn the_broadcast_toast_expires_after_its_window() {
        let mut app = app();
        on_breakout_announcement(&mut app, 1, 1, 9, "back in five".into());
        let started = app.breakout.toast.as_ref().expect("toast").started_ms;
        expire_toast(&mut app, started + BROADCAST_TOAST_MS - 1);
        assert!(app.breakout.toast.is_some(), "expired before its TTL");
        expire_toast(&mut app, started + BROADCAST_TOAST_MS);
        assert!(app.breakout.toast.is_none(), "survived its TTL");
        // A duplicate delivery of the same announcement does not resurrect it.
        on_breakout_announcement(&mut app, 1, 1, 9, "back in five".into());
        assert!(
            app.breakout.toast.is_none(),
            "a duplicate announcement started a second toast"
        );
        assert_eq!(app.breakout.last_announcement, Some((1, 1)));
        // A newer sequence is new news.
        on_breakout_announcement(&mut app, 1, 2, 9, "one minute".into());
        assert!(app.breakout.toast.is_some());
    }

    #[test]
    fn the_setup_request_keeps_title_positions_and_only_manual_assignments() {
        let mut setup = SetupDraft {
            rooms: 3,
            mode: AssignmentMode::Manual,
            ..SetupDraft::default()
        };
        setup.set_title(1, "Alpha".into());
        setup.set_title(3, "Gamma".into());
        setup.assignments.insert("p1".into(), 2);
        setup.assignments.insert("p2".into(), 0);
        let request = setup.open_request();
        assert_eq!(request.room_count, 3);
        assert_eq!(
            request.titles,
            vec!["Alpha".to_string(), String::new(), "Gamma".to_string()]
        );
        assert_eq!(
            request.assignments,
            vec![BreakoutAssignment {
                participant_id: "p1".into(),
                room_index: 2
            }]
        );
        setup.mode = AssignmentMode::Auto;
        assert!(setup.open_request().assignments.is_empty());
    }

    #[test]
    fn jitter_is_bounded_and_seeded_by_the_participant() {
        for id in ["", "p1", "ffffffffffffffffffffffffffffffff"] {
            assert!(jitter_ms(id) <= MAX_ANTI_HERD_JITTER_MS);
            assert_eq!(jitter_ms(id), jitter_ms(id), "the seed is not stable");
        }
        // The id is what decides: a hundred seats do not all land on one
        // offset (they would only if the hash were ignored).
        let values: std::collections::BTreeSet<u64> =
            (0..100).map(|i| jitter_ms(&format!("p{i}"))).collect();
        assert!(
            values.len() > 1,
            "the participant id never changes the jitter"
        );
    }
}
