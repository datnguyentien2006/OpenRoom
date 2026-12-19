//! The room socket: what turns a joined credential into a seated member.
//!
//! `POST /api/rooms/{id}/join` mints a *ticket*. The participant exists only
//! once the meeting socket attaches: the upgrade presents the credential as a
//! `Sec-WebSocket-Protocol` value, the server redeems the ticket, and every
//! later call — the roster, every offer — is resolved through that seat. A
//! credential that holds a ticket and no socket is refused with 403, which is
//! exactly what this client hit the first time it tried to subscribe.
//!
//! So the receive session holds a socket for the life of the meeting. Nothing on
//! the wire is needed to subscribe — the SDP answer carries the SFU's candidates
//! — the socket *is* the membership. [`Seat`] opens the connection, drains frames
//! so the connection stays healthy, and answers two questions: is this member
//! still seated, and what are the room's microphone rules ([`MicSignals`])? The
//! second is what the send path follows for host-mute compliance — the reader
//! parses `ServerMsg` and publishes the room's `mute_mode` and this client's
//! `host_muted`, without the media loop ever reading the socket.
//!
//! It writes this client's own media state back: [`Outbox::set_mic_muted`] and
//! [`Outbox::set_camera_off`] send `ClientMsg::MediaState` when the participant
//! changes their own microphone or camera. That
//! is not presence cosmetics — under **allow** mode the server releases its SFU
//! audio gate for a host-muted publisher only when the participant's own state
//! arrives, so an unreported self-unmute would resume the capture while the far
//! end still heard silence.
//!
//! Why a thread rather than a poll on the media loop: the socket has to be read
//! or the server's pings go unanswered and its write buffer fills, but reading
//! must not set the pace of the media loop, which already blocks on UDP for its
//! own tick. So the reader is a plain thread of its own and the session only
//! reads a flag — the same shape the S6 measurement harness proved, which is the
//! only reason to trust the handshake before this crate had one.

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::http::header::SEC_WEBSOCKET_PROTOCOL;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Error as WsError, Message, WebSocket};

use openroom_client_core::http::encode_segment;
use openroom_client_core::secret::Secret;
use openroom_proto::breakout::BreakoutMoveDirective;
use openroom_proto::ws::{
    ChatLine, ClientMsg, RosterEntry, SUBPROTOCOL, ServerMsg, TOKEN_PROTOCOL_PREFIX,
};

use crate::mic::MicMode;

/// The most chat lines the client keeps, mirroring the server's own ring buffer
/// so a long meeting cannot grow the transcript without bound. Older lines drop
/// first, exactly as they do on the server.
pub const CHAT_MAX_LINES: usize = 500;

/// How long the reader blocks on the socket before it re-checks its stop flag.
/// Short enough that a leave joins the thread promptly; long enough that an idle
/// meeting is not a spin.
const IDLE_READ: Duration = Duration::from_millis(250);

/// Why a seat could not be taken. Every variant is a sentence for the user: the
/// meeting screen shows it, and the media thread has nothing else to say.
#[derive(Debug)]
pub enum SeatError {
    /// The deployment's base URL is not one this client opens a socket against.
    Url(String),
    /// The credential cannot be a `Sec-WebSocket-Protocol` value (a token with
    /// a character a header forbids). The server mints hex, so this is a bug,
    /// not a network condition.
    Credential(String),
    /// The server refused the seat: it answered the upgrade with a status and,
    /// usually, its own sentence ("join refused: ...").
    Refused { status: u16, reason: String },
    /// The socket could not be opened or configured.
    Connect(String),
}

impl std::fmt::Display for SeatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Url(e) | Self::Credential(e) | Self::Connect(e) => f.write_str(e),
            Self::Refused { status, reason } if reason.is_empty() => {
                write!(f, "the room refused the seat (HTTP {status})")
            }
            Self::Refused { status, reason } => {
                write!(f, "the room refused the seat (HTTP {status}): {reason}")
            }
        }
    }
}

impl std::error::Error for SeatError {}

/// The room's microphone rules, as the socket reports them, shared with the send
/// path.
///
/// The reader thread writes it; the media loop reads it once a tick and drives
/// the publisher's [`MicPolicy`](crate::mic::MicPolicy) from it, so host-mute
/// compliance follows the server's `mute_mode` rather than a guess: strict holds
/// a host mute until the host releases it, allow lets a self-unmute spend it.
/// Fields are atomics (the id behind a short mutex) because the reader must
/// never block on the media loop, and the media loop must never block on the
/// socket.
#[derive(Debug, Default)]
pub struct MicSignals {
    /// This client's own participant id, learned from `Joined`. `None` until the
    /// first message, which is also how the loop knows the rules have arrived.
    me: Mutex<Option<String>>,
    /// 0 = unknown, 1 = allow, 2 = strict.
    mode: AtomicU8,
    host_muted: AtomicBool,
    /// This client's microphone state as the room states it (the last
    /// `Joined`/`MediaState`/`Roster` that named us), or as our own mic report
    /// last set it. A camera report carries this value rather than a fresh
    /// claim: the server stores one `MediaState` per participant, so a camera
    /// toggle that invented a mic flag would either spend an allow-mode host
    /// mute or claim a microphone that is down is open.
    mic_muted: AtomicBool,
}

impl MicSignals {
    /// Apply one server message. Only the four that carry a mic rule matter here;
    /// everything else is presence the UI owns, and is ignored.
    fn on_msg(&self, msg: &ServerMsg) {
        match msg {
            ServerMsg::Joined { you, mute_mode, .. } => {
                {
                    let mut me = self.me.lock().expect("mic signals");
                    *me = Some(you.participant_id.clone());
                    // Stored inside the `me` lock as well: [`Self::seed_local_mic_muted`]
                    // reads `me` under it, so a seed can never land after the room's
                    // word and overwrite a host mute the room just applied.
                    self.mic_muted.store(you.mic_muted, Ordering::Release);
                }
                self.mode.store(mode_code(mute_mode), Ordering::Release);
                self.host_muted.store(you.host_muted, Ordering::Release);
            }
            ServerMsg::MediaState {
                participant_id,
                mic_muted,
                host_muted,
                ..
            } => {
                if self.is_me(participant_id) {
                    self.host_muted.store(*host_muted, Ordering::Release);
                    self.mic_muted.store(*mic_muted, Ordering::Release);
                }
            }
            // A roster snapshot is the room's truth after a role change; find
            // ourselves in it so a host mute applied while we were reconnecting
            // is picked up.
            ServerMsg::Roster { roster } => {
                let me = self.me.lock().expect("mic signals");
                if let Some(id) = me.as_deref()
                    && let Some(entry) = roster.iter().find(|e| e.participant_id == id)
                {
                    self.host_muted.store(entry.host_muted, Ordering::Release);
                    self.mic_muted.store(entry.mic_muted, Ordering::Release);
                }
            }
            _ => {}
        }
    }

    fn is_me(&self, id: &str) -> bool {
        self.me.lock().expect("mic signals").as_deref() == Some(id)
    }

    /// The room's mute policy, or `None` before `Joined` has been seen. `None`
    /// means "leave the client's default", never "assume strict".
    pub fn mode(&self) -> Option<MicMode> {
        match self.mode.load(Ordering::Acquire) {
            1 => Some(MicMode::Allow),
            2 => Some(MicMode::Strict),
            _ => None,
        }
    }

    /// Whether a host has forced this client's mic down. Always false before
    /// `Joined`, which is the honest state: no rule has been received yet.
    pub fn host_muted(&self) -> bool {
        self.host_muted.load(Ordering::Acquire)
    }

    /// This client's microphone state as the room last stated it, or as our own
    /// mic report last set it. A camera report carries this value: the server
    /// stores one mic flag per participant, so the camera path must leave the
    /// mic exactly as it found it.
    pub fn mic_muted(&self) -> bool {
        self.mic_muted.load(Ordering::Acquire)
    }

    /// Record this client's own microphone choice the instant it is reported, so
    /// a camera report that follows in the same round-trip carries the choice
    /// rather than the room's not-yet-updated echo (which would revert an
    /// allow-mode unmute). The reader also writes this from the room's messages;
    /// on one ordered socket the echo is the latest word, so neither writer can
    /// leave it stale.
    pub fn set_local_mic_muted(&self, muted: bool) {
        self.mic_muted.store(muted, Ordering::Release);
    }

    /// Seed this client's microphone state before the room has stated it.
    ///
    /// The join report carries a mic flag because one `MediaState` holds both,
    /// and it can be built before `Joined` is read (the media loop's roster
    /// round trip runs first, so usually the room *has* spoken). When it has,
    /// its word wins: a host mute applied between the join reply and this
    /// report must not be spent by a stale lobby answer. The check and the
    /// store share the `me` lock with [`Self::on_msg`], so `Joined` either
    /// precedes the seed (which then does nothing) or follows it (and
    /// overwrites it), and the room's value is the last word in both orders.
    pub fn seed_local_mic_muted(&self, muted: bool) {
        let me = self.me.lock().expect("mic signals");
        if me.is_none() {
            self.mic_muted.store(muted, Ordering::Release);
        }
    }
}

/// The room's screen-share state, as the socket reports it, shared with the
/// media loop and — through it — the UI.
///
/// The reader thread writes it; the media thread reads a snapshot once per
/// snapshot interval and hands the UI any change. Fields are behind a short
/// mutex for the same reason [`MicSignals`] keeps its own: the reader must never
/// block on the media loop, and the media loop must never block on the socket.
#[derive(Debug, Default)]
pub struct ShareSignals {
    /// Who is sharing, or `None` when nobody is. A client that joins mid-share
    /// gets it from `Joined` so the Stage is built at once.
    presenter: Mutex<Option<String>>,
    /// "all" | "host_only" — the room's screen-share policy. Empty before
    /// `Joined`.
    policy: Mutex<String>,
}

impl ShareSignals {
    /// Apply one server message. Only the three that carry share state matter
    /// here; everything else is presence the UI owns.
    fn on_msg(&self, msg: &ServerMsg) {
        match msg {
            ServerMsg::Joined {
                share_policy,
                presenter_id,
                ..
            } => {
                *self.policy.lock().expect("share signals") = share_policy.clone();
                *self.presenter.lock().expect("share signals") = presenter_id.clone();
            }
            ServerMsg::PresenterChanged { presenter_id } => {
                *self.presenter.lock().expect("share signals") = presenter_id.clone();
            }
            ServerMsg::SharePolicyChanged { policy } => {
                *self.policy.lock().expect("share signals") = policy.clone();
            }
            _ => {}
        }
    }

    /// The presenter (who is sharing, or `None`) and the room's share policy as
    /// the last frame stated it. The policy is empty until `Joined`.
    pub fn snapshot(&self) -> (Option<String>, String) {
        let presenter = self.presenter.lock().expect("share signals").clone();
        let policy = self.policy.lock().expect("share signals").clone();
        (presenter, policy)
    }
}

/// The room's live presence, as the socket reports it, shared with the media
/// thread and — through it — the UI: the roster (with each participant's hand
/// and speaking flags), the recent chat, and this client's own hand state.
///
/// The reader thread writes it; the media thread reads a snapshot on a poll and
/// hands the UI any change. Same short-mutex shape as [`MicSignals`] and
/// [`ShareSignals`]: the reader must never block on the media loop and the media
/// loop must never block on the socket. A monotonic `version` lets a poller skip
/// the clone of the roster and transcript when nothing has arrived.
#[derive(Debug, Default)]
pub struct PresenceSignals {
    /// This client's own participant id, learned from `Joined`.
    me: Mutex<Option<String>>,
    /// The room's roster, as the last snapshot or delta stated it. `Joined`,
    /// `Roster` and `PeerJoined`/`PeerLeft` all land here.
    roster: Mutex<Vec<RosterEntry>>,
    /// Recent chat, oldest first, bounded to [`CHAT_MAX_LINES`].
    chat: Mutex<VecDeque<ChatLine>>,
    /// This client's own hand, as the server last stated it. The UI is optimistic
    /// on the button; this is the truth that follows.
    my_hand: AtomicBool,
    /// The room's lock state, from the `RoomLocked` frame. False until a frame
    /// states it, which is the honest default: an unlocked room draws no badge.
    locked: AtomicBool,
    /// A host removed this member. The socket closes right after this frame, so
    /// it is the only signal that tells a removal apart from an ordinary end;
    /// the media loop reads it before it reports why the session stopped.
    removed: AtomicBool,
    /// Bumped on every applied frame, so a poller can ask "anything new?" before
    /// it clones.
    version: AtomicU64,
}

/// One read of the room's presence: the roster, the transcript and this client's
/// own hand, cloned out under the locks in one call so a poller never sees a
/// half-applied frame.
#[derive(Clone, Debug, PartialEq)]
pub struct PresenceSnapshot {
    pub roster: Vec<RosterEntry>,
    pub chat: Vec<ChatLine>,
    pub my_hand: bool,
    /// The room's lock state, shown to every participant.
    pub locked: bool,
}

impl PresenceSignals {
    /// Apply one server message. The presence frames (join, leave, roster, media
    /// state, hand, speaking, chat) land here; the mic-rule and share frames are
    /// handled by the sibling signal structs, and everything else is ignored.
    fn on_msg(&self, msg: &ServerMsg) {
        match msg {
            ServerMsg::Joined { you, roster, .. } => {
                *self.me.lock().expect("presence") = Some(you.participant_id.clone());
                self.my_hand.store(you.hand_raised, Ordering::Release);
                *self.roster.lock().expect("presence") = roster.clone();
                self.bump();
            }
            ServerMsg::PeerJoined { entry } => {
                let mut roster = self.roster.lock().expect("presence");
                match roster
                    .iter_mut()
                    .find(|e| e.participant_id == entry.participant_id)
                {
                    Some(existing) => *existing = entry.clone(),
                    None => roster.push(entry.clone()),
                }
                drop(roster);
                self.bump();
            }
            ServerMsg::PeerLeft { participant_id } => {
                self.roster
                    .lock()
                    .expect("presence")
                    .retain(|e| &e.participant_id != participant_id);
                self.bump();
            }
            ServerMsg::Roster { roster } => {
                *self.roster.lock().expect("presence") = roster.clone();
                // A snapshot may carry our own hand after a reconnect, so find
                // ourselves in it rather than trusting a stale local flag.
                let me = self.me.lock().expect("presence").clone();
                if let Some(id) = me
                    && let Some(entry) = roster.iter().find(|e| e.participant_id == id)
                {
                    self.my_hand.store(entry.hand_raised, Ordering::Release);
                }
                self.bump();
            }
            ServerMsg::MediaState {
                participant_id,
                mic_muted,
                camera_off,
                host_muted,
            } => {
                if let Some(entry) = self
                    .roster
                    .lock()
                    .expect("presence")
                    .iter_mut()
                    .find(|e| &e.participant_id == participant_id)
                {
                    entry.mic_muted = *mic_muted;
                    entry.camera_off = *camera_off;
                    entry.host_muted = *host_muted;
                    // A muted mic is not speaking: keep the room's own invariant
                    // rather than showing a speaking dot over a silenced mic.
                    if *mic_muted {
                        entry.speaking = false;
                    }
                }
                self.bump();
            }
            ServerMsg::HandRaised {
                participant_id,
                raised,
            } => {
                if let Some(entry) = self
                    .roster
                    .lock()
                    .expect("presence")
                    .iter_mut()
                    .find(|e| &e.participant_id == participant_id)
                {
                    entry.hand_raised = *raised;
                }
                if self.is_me(participant_id) {
                    self.my_hand.store(*raised, Ordering::Release);
                }
                self.bump();
            }
            ServerMsg::Speaking {
                participant_id,
                speaking,
            } => {
                if let Some(entry) = self
                    .roster
                    .lock()
                    .expect("presence")
                    .iter_mut()
                    .find(|e| &e.participant_id == participant_id)
                {
                    entry.speaking = *speaking;
                }
                self.bump();
            }
            ServerMsg::Chat { line } => {
                let mut chat = self.chat.lock().expect("presence");
                // The join prologue can deliver a line both in the history
                // snapshot and as a buffered frame; ids are monotonic, so a
                // line already held is dropped rather than appended twice.
                if !chat.iter().any(|held| held.msg_id == line.msg_id) {
                    chat.push_back(line.clone());
                    while chat.len() > CHAT_MAX_LINES {
                        chat.pop_front();
                    }
                }
                drop(chat);
                self.bump();
            }
            ServerMsg::ChatHistory { lines } => {
                let mut chat = self.chat.lock().expect("presence");
                chat.clear();
                // Oldest first, keeping the newest `CHAT_MAX_LINES` exactly as the
                // server's own ring would.
                let start = lines.len().saturating_sub(CHAT_MAX_LINES);
                for line in &lines[start..] {
                    chat.push_back(line.clone());
                }
                drop(chat);
                self.bump();
            }
            // The room's lock is room-wide state every participant shows; it
            // rides the presence snapshot so the UI needs no fourth sink.
            ServerMsg::RoomLocked { locked } => {
                self.locked.store(*locked, Ordering::Release);
                self.bump();
            }
            // A host removed this member. The socket closes right after, so
            // this frame is what tells a removal apart from a plain end; the
            // media loop asks for it before it reports why the session stopped.
            ServerMsg::Removed { .. } => {
                self.removed.store(true, Ordering::Release);
                self.bump();
            }
            _ => {}
        }
    }

    fn is_me(&self, id: &str) -> bool {
        self.me.lock().expect("presence").as_deref() == Some(id)
    }

    fn bump(&self) {
        self.version.fetch_add(1, Ordering::Release);
    }

    /// A monotonically increasing count of applied presence frames. A poller
    /// reads it first and only clones the snapshot when it has changed.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    /// The room's roster, transcript and this client's hand, cloned under the
    /// locks.
    pub fn snapshot(&self) -> PresenceSnapshot {
        PresenceSnapshot {
            roster: self.roster.lock().expect("presence").clone(),
            chat: self
                .chat
                .lock()
                .expect("presence")
                .iter()
                .cloned()
                .collect(),
            my_hand: self.my_hand.load(Ordering::Acquire),
            locked: self.locked.load(Ordering::Acquire),
        }
    }

    /// This client's own hand state, lock-free. The UI's optimistic flip is
    /// corrected by the server's `hand_raised` frame through the snapshot.
    pub fn my_hand(&self) -> bool {
        self.my_hand.load(Ordering::Acquire)
    }

    /// Whether a host removed this member, lock-free. Read by the media loop's
    /// shutdown path to name the removal rather than a plain session end.
    pub fn removed(&self) -> bool {
        self.removed.load(Ordering::Acquire)
    }
}
/// The socket's write half: what this client tells the room about itself.
///
/// The reader thread owns the socket, so a write is a message on a channel the
/// reader drains between reads. That keeps the media thread off the socket — a
/// blocked write there would stall the audio clock — and costs at most one read
/// timeout ([`IDLE_READ`]) of latency on a toggle.
///
/// The messages are [`ClientMsg::MediaState`], and the collab half
/// ([`Outbox::set_hand`], [`Outbox::send_chat`], [`Outbox::set_speaking`]). The
/// media-state report is not cosmetic: the server releases its SFU audio gate
/// for a host-muted publisher **only** when the participant's own state arrives
/// saying the mic is up (allow mode, where a self-unmute spends the host's
/// mute). Without this report an allow-mode unmute resumed the capture while the
/// SFU kept dropping every packet — the client looked unmuted and was still
/// silent to everyone else.
#[derive(Clone, Debug)]
pub struct Outbox {
    tx: Sender<ClientMsg>,
    /// This client's own camera state, as this client reports it. The
    /// participant is the only authority on its own camera — the room has no
    /// host camera control — so the outbox keeps the local truth instead of
    /// echoing the room's last word back at it. A mic report that echoed a
    /// stale `camera_off` could clear a flag the room had just been told to
    /// set.
    camera_off: Arc<AtomicBool>,
    /// The microphone truth a camera report carries. One `MediaState` holds both
    /// flags and the server stores it per participant, so a camera toggle that
    /// invented a mic flag would either spend an allow-mode host mute (claiming
    /// the mic was up) or claim an open mic for a client whose capture is down.
    /// This is the room's last word about us, or our own mic report the instant
    /// it is sent.
    mic: Arc<MicSignals>,
}

impl Outbox {
    /// Report the participant's own microphone choice, carrying the camera
    /// state this client last reported.
    ///
    /// The value is [`MicPolicy::self_muted`], the participant's choice, not
    /// `sending`: the server derives the effective flag (a strict room forces a
    /// host-muted participant's mic down whatever the client claims).
    ///
    /// [`MicPolicy::self_muted`]: crate::mic::MicPolicy::self_muted
    pub fn set_mic_muted(&self, muted: bool) {
        // Record the choice before it goes on the wire, so a camera report that
        // follows in the same round-trip carries it rather than reverting to the
        // room's not-yet-updated echo.
        self.mic.set_local_mic_muted(muted);
        self.report(muted, self.camera_off.load(Ordering::Relaxed));
    }

    /// Report the participant's own camera choice, carrying the microphone
    /// state this client last stated or reported. The camera flag is the only
    /// thing this report changes: one `MediaState` carries both flags, so the
    /// mic half must be the truth that already stands, never a fresh claim.
    ///
    /// The room turns this into the roster's `camera_off`, which is what a
    /// remote viewer uses to stop drawing the last decoded frame and what the
    /// SFU uses to stop asking a camera-off publisher for keyframes.
    pub fn set_camera_off(&self, off: bool) {
        self.camera_off.store(off, Ordering::Relaxed);
        self.report(self.mic.mic_muted(), off);
    }

    /// Put one `MediaState` on the socket's queue. A closed channel means the
    /// reader is gone; the seat's `is_alive` and the meeting teardown own that
    /// condition, not the caller.
    fn report(&self, mic_muted: bool, camera_off: bool) {
        let _ = self.tx.send(ClientMsg::MediaState {
            mic_muted,
            camera_off,
        });
    }

    /// Raise or lower this participant's hand. The room decides whether it is
    /// news; the `hand_raised` fan-out is the truth the button follows.
    pub fn set_hand(&self, raised: bool) {
        let _ = self.tx.send(ClientMsg::SetHand { raised });
    }

    /// Post a chat message. The server trims, rejects an empty body, caps the
    /// length and rate-limits a burst, so the body is sent as typed; the UI
    /// clears its composer on send rather than waiting for the answer.
    pub fn send_chat(&self, text: String) {
        let _ = self.tx.send(ClientMsg::ChatSend { text });
    }

    /// Report this participant's speech activity. Sent only on a transition, so
    /// a room of quiet people is silent on the wire.
    pub fn set_speaking(&self, speaking: bool) {
        let _ = self.tx.send(ClientMsg::Speaking { speaking });
    }
}

/// The wire word for the room's mute mode, as a code `MicSignals` stores.
fn mode_code(mute_mode: &str) -> u8 {
    match MicMode::from_wire(mute_mode) {
        MicMode::Allow => 1,
        MicMode::Strict => 2,
    }
}

/// The breakout state the room socket reports, shared with the media loop.
///
/// The reader thread applies the breakout frames; the media loop drains the
/// inbox once a tick and turns each item into a UI event. The queues are
/// bounded and deduplicated because the same mutation can arrive twice (a WS
/// frame and an `or-rel` mirror), and a duplicate move directive would
/// otherwise trigger a second room transition.
#[derive(Debug, Default)]
pub struct BreakoutSignals {
    inner: Mutex<BreakoutInbox>,
    /// Bumped on every applied frame, so a poller can skip the drain when
    /// nothing arrived.
    version: AtomicU64,
}

/// Most pending move directives kept: a move supersedes an older one for the
/// same participant, so a handful is all a transition can consume.
const MAX_PENDING_MOVES: usize = 4;
/// Most pending announcements kept.
const MAX_PENDING_ANNOUNCEMENTS: usize = 4;
/// Most pending help alerts kept, matching the desktop's help queue cap.
const MAX_PENDING_HELP: usize = 10;

#[derive(Debug, Default)]
struct BreakoutInbox {
    snapshot: Option<openroom_proto::breakout::BreakoutSnapshot>,
    tree: Option<openroom_proto::breakout::BreakoutTreeState>,
    moves: VecDeque<BreakoutMoveDirective>,
    announcements: VecDeque<BreakoutAnnouncement>,
    help: VecDeque<BreakoutHelpAlert>,
    /// The last move applied, for deduplication against its `or-rel` mirror.
    last_move: Option<(u32, u64, u8)>,
    /// The newest snapshot and tree applied, kept across drains so a replayed
    /// frame can never rewind state the UI already showed.
    last_snapshot: Option<(u32, u64)>,
    last_tree: Option<(u32, u64, u8)>,
}

/// The terminal rank of a tree phase: open, then closing, and the inactive
/// state is the end of a session rather than a step before open.
fn phase_rank(phase: &str) -> u8 {
    match phase {
        "inactive" => 0,
        "open" => 1,
        _ => 2,
    }
}

/// Whether `(session_id, revision)` is news against the last applied pair. An
/// inactive answer (`session_id == 0`) is the terminal state and is always
/// accepted: it is what a closed session broadcasts.
fn is_newer(last: Option<(u32, u64)>, session_id: u32, revision: u64) -> bool {
    match last {
        None => true,
        Some(_) if session_id == 0 => true,
        Some((last_session, last_revision)) => {
            session_id > last_session || (session_id == last_session && revision >= last_revision)
        }
    }
}

/// One host announcement, as the socket delivered it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BreakoutAnnouncement {
    pub session_id: u32,
    pub seq: u32,
    pub sender_id: u64,
    pub text: String,
}

/// One help request for the host's queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BreakoutHelpAlert {
    pub session_id: u32,
    pub room_index: u8,
    pub requester_id: u64,
    pub requester_name: String,
}

/// What one drain of the breakout inbox yielded.
#[derive(Clone, Debug, Default)]
pub struct BreakoutUpdate {
    pub snapshot: Option<openroom_proto::breakout::BreakoutSnapshot>,
    pub tree: Option<openroom_proto::breakout::BreakoutTreeState>,
    pub moves: Vec<BreakoutMoveDirective>,
    pub announcements: Vec<BreakoutAnnouncement>,
    pub help: Vec<BreakoutHelpAlert>,
}

impl BreakoutUpdate {
    /// Whether anything at all was delivered.
    pub fn is_empty(&self) -> bool {
        self.snapshot.is_none()
            && self.tree.is_none()
            && self.moves.is_empty()
            && self.announcements.is_empty()
            && self.help.is_empty()
    }
}

impl BreakoutSignals {
    /// Apply one server message. Only the breakout frames matter here;
    /// everything else is presence the sibling signals own.
    fn on_msg(&self, msg: &ServerMsg) {
        let mut inbox = self.inner.lock().expect("breakout signals");
        match msg {
            ServerMsg::BreakoutSnapshot { snapshot } => {
                // Only ever forward: a stale snapshot (a replayed frame from
                // before the last mutation) must not rewind the UI's phase.
                if is_newer(inbox.last_snapshot, snapshot.session_id, snapshot.revision) {
                    inbox.last_snapshot = Some((snapshot.session_id, snapshot.revision));
                    inbox.snapshot = Some(snapshot.clone());
                }
            }
            ServerMsg::BreakoutTree { tree } => {
                let rank = phase_rank(&tree.phase);
                let accept = match inbox.last_tree {
                    None => true,
                    Some(_) if tree.session_id == 0 => true,
                    Some((last_session, last_revision, last_rank)) => {
                        if tree.session_id != last_session {
                            // Sessions only ever move forward (ids are never
                            // reused); an older one is a replay.
                            tree.session_id > last_session
                        } else {
                            // Within one session the phase never goes back
                            // (open -> closing), whatever the revision says.
                            rank >= last_rank
                                && (tree.revision > last_revision
                                    || (tree.revision == last_revision && rank >= last_rank))
                        }
                    }
                };
                if accept {
                    inbox.last_tree = Some((tree.session_id, tree.revision, rank));
                    inbox.tree = Some(tree.clone());
                }
            }
            ServerMsg::BreakoutMove { directive } => {
                let key = (
                    directive.session_id,
                    directive.revision,
                    directive.target_room_index,
                );
                // The revision only moves forward, so a duplicate (the same
                // directive over WS and or-rel) and a stale replay are both
                // refused by one monotonic comparison.
                if inbox.last_move.is_some_and(|last| key <= last) {
                    // Not news: the barriered transition already consumed it.
                } else {
                    inbox.last_move = Some(key);
                    if inbox.moves.len() >= MAX_PENDING_MOVES {
                        inbox.moves.pop_front();
                    }
                    inbox.moves.push_back(directive.clone());
                }
            }
            ServerMsg::BreakoutAnnouncement {
                session_id,
                seq,
                sender_id,
                text,
            } => {
                if !inbox
                    .announcements
                    .iter()
                    .any(|held| held.session_id == *session_id && held.seq == *seq)
                {
                    if inbox.announcements.len() >= MAX_PENDING_ANNOUNCEMENTS {
                        inbox.announcements.pop_front();
                    }
                    inbox.announcements.push_back(BreakoutAnnouncement {
                        session_id: *session_id,
                        seq: *seq,
                        sender_id: *sender_id,
                        text: text.clone(),
                    });
                }
            }
            ServerMsg::BreakoutHelp {
                session_id,
                room_index,
                requester_id,
                requester_name,
            } => {
                // The host's queue is per room: a second alert from the same
                // room replaces the first rather than stacking.
                inbox.help.retain(|held| {
                    !(held.session_id == *session_id && held.room_index == *room_index)
                });
                if inbox.help.len() >= MAX_PENDING_HELP {
                    inbox.help.pop_front();
                }
                inbox.help.push_back(BreakoutHelpAlert {
                    session_id: *session_id,
                    room_index: *room_index,
                    requester_id: *requester_id,
                    requester_name: requester_name.clone(),
                });
            }
            _ => return,
        }
        drop(inbox);
        self.version.fetch_add(1, Ordering::Release);
    }

    /// A monotonically increasing count of applied breakout frames. A poller
    /// reads it first and only drains when it changed.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    /// Take everything received since the last drain. Called once a tick by
    /// the media loop, which turns each item into a UI event.
    pub fn drain(&self) -> BreakoutUpdate {
        let mut inbox = self.inner.lock().expect("breakout signals");
        BreakoutUpdate {
            snapshot: inbox.snapshot.take(),
            tree: inbox.tree.take(),
            moves: inbox.moves.drain(..).collect(),
            announcements: inbox.announcements.drain(..).collect(),
            help: inbox.help.drain(..).collect(),
        }
    }
}

/// A held room socket. Dropping it leaves the room and joins the reader.
pub struct Seat {
    stop: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
    url: String,
    mic: Arc<MicSignals>,
    share: Arc<ShareSignals>,
    presence: Arc<PresenceSignals>,
    breakout: Arc<BreakoutSignals>,
    out: Outbox,
}

impl Seat {
    /// Open the meeting socket for `room`, presenting `token` as the credential.
    ///
    /// This is the blocking handshake: it returns once the server has accepted
    /// the upgrade and seated the credential, or with the reason it refused.
    /// After that the socket is read on its own thread and never waited on
    /// again, so the media loop is unaffected.
    pub fn open(base: &str, room: &str, token: &Secret) -> Result<Self, SeatError> {
        let url = ws_url(base, room)?;
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|e| SeatError::Url(format!("{url}: {e}")))?;
        // The credential goes in the subprotocol list, as a browser WebSocket
        // must: it can set no other header, and a token in a query string would
        // land in every log. `or.v1` stays first so the server selects it and
        // never echoes the token back.
        let offered = format!("{SUBPROTOCOL}, {TOKEN_PROTOCOL_PREFIX}{}", token.expose());
        let value = HeaderValue::from_str(&offered).map_err(|_| {
            SeatError::Credential(
                "the participant credential cannot be a subprotocol value".to_string(),
            )
        })?;
        request.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, value);

        let (socket, _response) = tungstenite::connect(request).map_err(connect_error)?;
        if let MaybeTlsStream::Plain(tcp) = socket.get_ref()
            && let Err(e) = tcp.set_read_timeout(Some(IDLE_READ))
        {
            return Err(SeatError::Connect(format!(
                "cannot set the room socket's read timeout: {e}"
            )));
        }

        let stop = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));
        let mic = Arc::new(MicSignals::default());
        let camera_off = Arc::new(AtomicBool::new(false));
        let share = Arc::new(ShareSignals::default());
        let presence = Arc::new(PresenceSignals::default());
        let breakout = Arc::new(BreakoutSignals::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::Builder::new()
            .name("zr-room".into())
            .spawn({
                let stop = Arc::clone(&stop);
                let alive = Arc::clone(&alive);
                let mic = Arc::clone(&mic);
                let share = Arc::clone(&share);
                let presence = Arc::clone(&presence);
                let breakout = Arc::clone(&breakout);
                move || reader(socket, stop, alive, mic, share, presence, breakout, rx)
            })
            .map_err(|e| {
                SeatError::Connect(format!("cannot start the room socket's reader: {e}"))
            })?;

        Ok(Self {
            stop,
            alive,
            reader: Some(reader),
            url,
            mic: mic.clone(),
            share: Arc::clone(&share),
            presence: Arc::clone(&presence),
            breakout: Arc::clone(&breakout),
            out: Outbox {
                tx,
                camera_off,
                mic: Arc::clone(&mic),
            },
        })
    }

    /// Whether the member is still seated. False once the server closed the
    /// socket — the room ended, or a host removed this participant — and also
    /// once [`stop`](Self) has been set.
    ///
    /// Cheap and lock-free: the media loop may call it every tick.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// The URL the socket was opened on, for a log or a bug report. It carries
    /// no credential: the token travels in a header, never in the URL.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The room's microphone rules, as the socket reports them. Cloneable and
    /// lock-free to read, so the media loop can consult it every tick.
    pub fn mic(&self) -> Arc<MicSignals> {
        Arc::clone(&self.mic)
    }

    /// The room's screen-share state, as the socket reports it. Cloneable and
    /// lock-free to read, so the media loop can poll it once a snapshot.
    pub fn share(&self) -> Arc<ShareSignals> {
        Arc::clone(&self.share)
    }

    /// The room's live presence — roster, chat and this client's hand — as the
    /// socket reports it. Cloneable and lock-free to read, so the media loop can
    /// poll it once a snapshot and hand the UI any change.
    pub fn presence(&self) -> Arc<PresenceSignals> {
        Arc::clone(&self.presence)
    }

    /// The breakout state the socket reports: tree state, this client's
    /// snapshot, move directives and host announcements or help alerts.
    /// Cloneable and lock-free to hand out, so the media loop polls it once a
    /// tick without ever blocking the socket reader.
    pub fn breakout(&self) -> Arc<BreakoutSignals> {
        Arc::clone(&self.breakout)
    }

    /// The socket's write half, for reporting this client's own media state.
    /// Sending is a channel push, so the media loop never blocks on the socket.
    pub fn outbox(&self) -> Outbox {
        self.out.clone()
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        // Ask the reader to stop and wait for it. The read timeout bounds the
        // wait, and this runs on the media thread, where a leave is already the
        // end of the meeting.
        self.stop.store(true, Ordering::Relaxed);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// Read the socket until the server closes it or the seat is dropped, and write
/// whatever the media thread has queued for the room.
///
/// The room's microphone rules go to [`MicSignals`] (so the send path complies),
/// its share state to [`ShareSignals`] and its presence — roster, chat, hand and
/// speaking — to [`PresenceSignals`] (which the media thread polls for the UI).
/// Messages the media thread has queued for the room — [`ClientMsg::MediaState`]
/// and the collab half — are put on the wire before the next read, so an
/// allow-mode unmute or a chat line does not wait a whole `IDLE_READ`. A message
/// that does not decode is ignored — the server's own contract is additive, and a
/// client that closed on an unknown event would be one field away from a broken
/// meeting.
#[allow(clippy::too_many_arguments)]
fn reader(
    mut socket: WebSocket<MaybeTlsStream<TcpStream>>,
    stop: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    mic: Arc<MicSignals>,
    share: Arc<ShareSignals>,
    presence: Arc<PresenceSignals>,
    breakout: Arc<BreakoutSignals>,
    out: std::sync::mpsc::Receiver<ClientMsg>,
) {
    while !stop.load(Ordering::Relaxed) {
        // Everything the media thread asked us to say, before the next read: the
        // read may block for a whole `IDLE_READ`, and a mute toggle should not.
        while let Ok(msg) = out.try_recv() {
            let Ok(text) = serde_json::to_string(&msg) else {
                continue;
            };
            if socket.send(Message::Text(text.into())).is_err() {
                alive.store(false, Ordering::Relaxed);
                return;
            }
        }
        match socket.read() {
            // The server ended this member's session. Answer the close and stop.
            Ok(Message::Close(_)) => break,
            Ok(Message::Text(text)) => {
                if let Ok(msg) = serde_json::from_str::<ServerMsg>(text.as_str()) {
                    mic.on_msg(&msg);
                    share.on_msg(&msg);
                    presence.on_msg(&msg);
                    breakout.on_msg(&msg);
                }
                // `read` queues a pong for a ping; `flush` puts it on the wire.
                let _ = socket.flush();
            }
            Ok(_) => {
                // `read` queues a pong for a ping; `flush` puts it on the wire.
                let _ = socket.flush();
            }
            Err(WsError::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    alive.store(false, Ordering::Relaxed);
    let _ = socket.close(None);
}

/// The `ws://` URL of a room's socket, from the deployment's `http://` base.
///
/// The path prefix is preserved, exactly as [`TcpTransport`] preserves it for
/// HTTP: a deployment mounted under `/zr` serves `ws://host/zr/api/rooms/...`,
/// and a client that dropped the prefix would open a socket against the wrong
/// route. The room ID is percent-encoded because it may contain `/`, `#` or `?`.
///
/// [`TcpTransport`]: openroom_client_core::http::TcpTransport
fn ws_url(base: &str, room: &str) -> Result<String, SeatError> {
    let (scheme, rest) = base
        .split_once("://")
        .ok_or_else(|| SeatError::Url(format!("{base}: expected http://host:port")))?;
    let ws = match scheme {
        "http" => "ws",
        "https" => "wss",
        other => {
            return Err(SeatError::Url(format!(
                "{base}: `{other}://` is not a scheme this client opens a room socket on"
            )));
        }
    };
    let (authority, prefix) = match rest.find('/') {
        Some(at) => (&rest[..at], rest[at..].trim_end_matches('/')),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(SeatError::Url(format!("{base}: no host")));
    }
    Ok(format!(
        "{ws}://{authority}{prefix}/api/rooms/{}/ws",
        encode_segment(room)
    ))
}

/// The server's answer to the upgrade, as a sentence, or the reason there was
/// none.
fn connect_error(error: WsError) -> SeatError {
    match error {
        WsError::Http(response) => {
            let status = response.status().as_u16();
            let reason = response
                .body()
                .as_deref()
                .map(|b| String::from_utf8_lossy(b).trim().to_string())
                .unwrap_or_default();
            SeatError::Refused { status, reason }
        }
        other => SeatError::Connect(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_socket_url_follows_the_base_including_its_prefix() {
        assert_eq!(
            ws_url("http://127.0.0.1:8080", "hop-1").unwrap(),
            "ws://127.0.0.1:8080/api/rooms/hop-1/ws"
        );
        // A deployment under a path prefix keeps it, like the HTTP client does.
        assert_eq!(
            ws_url("http://example.test/zr/", "hop-1").unwrap(),
            "ws://example.test/zr/api/rooms/hop-1/ws"
        );
        // A room ID that would break the path is encoded, not pasted.
        assert_eq!(
            ws_url("http://127.0.0.1:8080", "a#b?c/d").unwrap(),
            "ws://127.0.0.1:8080/api/rooms/a%23b%3Fc%2Fd/ws"
        );
        // https maps to wss; without a TLS stack the connect then fails, which
        // is the honest outcome and not a silent downgrade.
        assert_eq!(
            ws_url("https://meet.example", "hop-1").unwrap(),
            "wss://meet.example/api/rooms/hop-1/ws"
        );
    }

    #[test]
    fn a_base_that_is_not_a_url_is_named_as_one() {
        assert!(matches!(
            ws_url("meet.example:8080", "hop-1"),
            Err(SeatError::Url(_))
        ));
        assert!(matches!(
            ws_url("ftp://meet.example", "hop-1"),
            Err(SeatError::Url(_))
        ));
        assert!(matches!(ws_url("http://", "hop-1"), Err(SeatError::Url(_))));
    }

    #[test]
    fn a_refusal_keeps_the_servers_words_and_its_status() {
        let refused = SeatError::Refused {
            status: 403,
            reason: "join refused: not a member of this room".to_string(),
        };
        let shown = refused.to_string();
        assert!(shown.contains("403"), "{shown}");
        assert!(shown.contains("not a member of this room"), "{shown}");
        // With no body, the status is still named rather than a blank sentence.
        let bare = SeatError::Refused {
            status: 404,
            reason: String::new(),
        };
        assert!(bare.to_string().contains("404"), "{bare}");
    }

    #[test]
    fn the_credential_never_appears_in_the_url() {
        // The token rides in a header. A URL that carried it would be a token
        // in every log and every `Referer`.
        let url = ws_url("http://127.0.0.1:8080", "hop-1").unwrap();
        assert!(!url.contains("zr.auth"), "{url}");
    }

    fn entry(id: &str, host_muted: bool) -> openroom_proto::ws::RosterEntry {
        openroom_proto::ws::RosterEntry {
            participant_id: id.into(),
            name: id.into(),
            role: "guest".into(),
            mic_muted: host_muted,
            camera_off: false,
            host_muted,
            hand_raised: false,
            speaking: false,
        }
    }

    #[test]
    fn the_room_rules_are_unknown_until_joined_arrives() {
        let mic = MicSignals::default();
        assert_eq!(mic.mode(), None, "no rule seen yet");
        assert!(!mic.host_muted(), "no host mute seen yet");
    }

    #[test]
    fn joined_carries_the_mode_and_this_clients_host_mute() {
        let mic = MicSignals::default();
        mic.on_msg(&ServerMsg::Joined {
            room_id: "r".into(),
            you: entry("me", true),
            roster: vec![],
            mute_mode: "strict".into(),
            started_at: 0,
            server_now: 0,
            ends_at: None,
            share_policy: "all".into(),
            presenter_id: None,
        });
        assert_eq!(mic.mode(), Some(MicMode::Strict));
        assert!(mic.host_muted(), "the host mute from `you` was dropped");
    }

    #[test]
    fn the_share_state_follows_joined_presenter_and_policy() {
        let share = ShareSignals::default();
        assert_eq!(share.snapshot(), (None, String::new()));
        // A client that joins mid-share learns the presenter from `Joined`.
        share.on_msg(&ServerMsg::Joined {
            room_id: "r".into(),
            you: entry("me", false),
            roster: vec![],
            mute_mode: "allow".into(),
            started_at: 0,
            server_now: 0,
            ends_at: None,
            share_policy: "host_only".into(),
            presenter_id: Some("bob".into()),
        });
        assert_eq!(share.snapshot(), (Some("bob".into()), "host_only".into()));
        // A policy change is its own frame.
        share.on_msg(&ServerMsg::SharePolicyChanged {
            policy: "all".into(),
        });
        assert_eq!(share.snapshot(), (Some("bob".into()), "all".into()));
        // The share ending clears the presenter but not the policy.
        share.on_msg(&ServerMsg::PresenterChanged { presenter_id: None });
        assert_eq!(share.snapshot(), (None, "all".into()));
    }

    #[test]
    fn an_unknown_mode_word_reads_as_allow_not_as_a_rule() {
        let mic = MicSignals::default();
        mic.on_msg(&ServerMsg::Joined {
            room_id: "r".into(),
            you: entry("me", false),
            roster: vec![],
            mute_mode: "nonsense".into(),
            started_at: 0,
            server_now: 0,
            ends_at: None,
            share_policy: "all".into(),
            presenter_id: None,
        });
        // The participant must never be trapped by a word this client cannot
        // read: an unknown mode is the room's default, allow.
        assert_eq!(mic.mode(), Some(MicMode::Allow));
    }

    #[test]
    fn a_host_mute_is_followed_only_when_it_names_this_client() {
        let mic = MicSignals::default();
        mic.on_msg(&ServerMsg::Joined {
            room_id: "r".into(),
            you: entry("me", false),
            roster: vec![],
            mute_mode: "allow".into(),
            started_at: 0,
            server_now: 0,
            ends_at: None,
            share_policy: "all".into(),
            presenter_id: None,
        });
        // Someone else's mic being forced down is not ours.
        mic.on_msg(&ServerMsg::MediaState {
            participant_id: "someone-else".into(),
            mic_muted: true,
            camera_off: false,
            host_muted: true,
        });
        assert!(!mic.host_muted(), "another member's mute became ours");
        // Ours is.
        mic.on_msg(&ServerMsg::MediaState {
            participant_id: "me".into(),
            mic_muted: true,
            camera_off: false,
            host_muted: true,
        });
        assert!(mic.host_muted());
        assert!(mic.mic_muted(), "the mic flag from the room was dropped");
        // And a release is followed too.
        mic.on_msg(&ServerMsg::MediaState {
            participant_id: "me".into(),
            mic_muted: false,
            camera_off: false,
            host_muted: false,
        });
        assert!(!mic.host_muted());
        assert!(!mic.mic_muted(), "the release did not clear the mic flag");
    }

    #[test]
    fn a_seed_cannot_override_the_mic_state_the_room_has_stated() {
        // Before `Joined` the join report's lobby answer is the only truth.
        let mic = MicSignals::default();
        mic.seed_local_mic_muted(true);
        assert!(
            mic.mic_muted(),
            "the seed did not apply before the room spoke"
        );

        // After it, the room's word stands: a host mute applied between the
        // join reply and the join report must not be spent by a stale answer.
        let mic = MicSignals::default();
        mic.on_msg(&ServerMsg::Joined {
            room_id: "r".into(),
            you: entry("me", true),
            roster: vec![],
            mute_mode: "allow".into(),
            started_at: 0,
            server_now: 0,
            ends_at: None,
            share_policy: "all".into(),
            presenter_id: None,
        });
        mic.seed_local_mic_muted(false);
        assert!(mic.mic_muted(), "a stale seed spent the room's mic state");
    }

    #[test]
    fn a_roster_snapshot_updates_our_own_host_mute() {
        let mic = MicSignals::default();
        mic.on_msg(&ServerMsg::Joined {
            room_id: "r".into(),
            you: entry("me", false),
            roster: vec![],
            mute_mode: "strict".into(),
            started_at: 0,
            server_now: 0,
            ends_at: None,
            share_policy: "all".into(),
            presenter_id: None,
        });
        // A role change later, with our entry now host-muted.
        mic.on_msg(&ServerMsg::Roster {
            roster: vec![entry("other", false), entry("me", true)],
        });
        assert!(mic.host_muted(), "the roster snapshot did not reach us");
        assert!(
            mic.mic_muted(),
            "the roster snapshot's mic flag did not reach us"
        );
    }

    #[test]
    fn the_outbox_reports_the_local_camera_state_with_the_mic() {
        // Two independent truths travel on one message. The camera flag is this
        // client's own (the room has no host camera control); the mic is the room's
        // last word about us, or our own report. Each report must carry the other
        // flag unchanged: a camera toggle that invented a mic flag would spend an
        // allow-mode host mute, and a mic toggle that invented a camera flag would
        // hide a camera that is still producing.
        let (tx, rx) = std::sync::mpsc::channel();
        let mic = Arc::new(MicSignals::default());
        let out = Outbox {
            tx,
            camera_off: Arc::new(AtomicBool::new(false)),
            mic: Arc::clone(&mic),
        };
        // Before any camera report the client claims the camera is on.
        out.set_mic_muted(false);
        assert_eq!(
            rx.try_recv()
                .expect("the unmute reached the socket's queue"),
            ClientMsg::MediaState {
                mic_muted: false,
                camera_off: false
            }
        );
        // A camera-off report carries the mic truth that stands (up) and does not
        // claim a mute of its own.
        out.set_camera_off(true);
        assert_eq!(
            rx.try_recv()
                .expect("the camera report reached the socket's queue"),
            ClientMsg::MediaState {
                mic_muted: false,
                camera_off: true
            }
        );
        // A later mic report carries the camera truth just reported, not a fresh
        // default: the order of the two toggles must not matter.
        out.set_mic_muted(true);
        assert_eq!(
            rx.try_recv()
                .expect("the later mute reached the socket's queue"),
            ClientMsg::MediaState {
                mic_muted: true,
                camera_off: true
            }
        );
        // And the camera-on report still carries the mic state the mic report set.
        out.set_camera_off(false);
        assert_eq!(
            rx.try_recv()
                .expect("the camera-on report reached the socket's queue"),
            ClientMsg::MediaState {
                mic_muted: true,
                camera_off: false
            }
        );
    }

    #[test]
    fn presence_tracks_the_roster_hand_and_speaking() {
        let p = PresenceSignals::default();
        // Nothing before `Joined`.
        assert!(!p.my_hand());
        assert!(p.snapshot().roster.is_empty());

        p.on_msg(&ServerMsg::Joined {
            room_id: "r".into(),
            you: {
                let mut me = entry("me", false);
                me.hand_raised = true;
                me
            },
            roster: vec![entry("me", false), entry("bob", false)],
            mute_mode: "allow".into(),
            started_at: 0,
            server_now: 0,
            ends_at: None,
            share_policy: "all".into(),
            presenter_id: None,
        });
        assert!(p.my_hand(), "the join's own hand was dropped");
        assert_eq!(p.snapshot().roster.len(), 2);

        // A new peer joins, someone else raises a hand, and one speaks.
        p.on_msg(&ServerMsg::PeerJoined {
            entry: entry("carol", false),
        });
        p.on_msg(&ServerMsg::HandRaised {
            participant_id: "bob".into(),
            raised: true,
        });
        p.on_msg(&ServerMsg::Speaking {
            participant_id: "bob".into(),
            speaking: true,
        });
        let snap = p.snapshot();
        assert_eq!(snap.roster.len(), 3);
        let bob = snap
            .roster
            .iter()
            .find(|e| e.participant_id == "bob")
            .unwrap();
        assert!(bob.hand_raised && bob.speaking);
        // Our own hand is still up: a peer's frame did not touch it.
        assert!(snap.my_hand);

        // Lowering our hand updates both the roster row and `my_hand`.
        p.on_msg(&ServerMsg::HandRaised {
            participant_id: "me".into(),
            raised: false,
        });
        assert!(!p.my_hand());
        assert!(
            !p.snapshot()
                .roster
                .iter()
                .find(|e| e.participant_id == "me")
                .unwrap()
                .hand_raised
        );

        // A muted mic clears the speaking flag.
        p.on_msg(&ServerMsg::MediaState {
            participant_id: "bob".into(),
            mic_muted: true,
            camera_off: false,
            host_muted: false,
        });
        assert!(
            !p.snapshot()
                .roster
                .iter()
                .find(|e| e.participant_id == "bob")
                .unwrap()
                .speaking
        );

        // A peer leaving drops the row.
        p.on_msg(&ServerMsg::PeerLeft {
            participant_id: "carol".into(),
        });
        assert_eq!(p.snapshot().roster.len(), 2);

        // `version` advances on every applied frame, so a poller can skip a
        // clone when nothing arrived.
        let v = p.version();
        assert!(v > 0);
        p.on_msg(&ServerMsg::Pong);
        assert_eq!(p.version(), v, "a no-op frame bumped the version");
    }

    #[test]
    fn the_lock_and_a_removal_ride_the_presence_signals() {
        let p = PresenceSignals::default();
        assert!(!p.snapshot().locked);
        assert!(!p.removed());

        // The room lock is room-wide state: the frame sets it and clears it.
        p.on_msg(&ServerMsg::RoomLocked { locked: true });
        assert!(p.snapshot().locked, "the room lock was dropped");
        p.on_msg(&ServerMsg::RoomLocked { locked: false });
        assert!(!p.snapshot().locked);

        // A removal is what tells the session end apart from a plain one.
        p.on_msg(&ServerMsg::Removed {
            room_id: "r".into(),
        });
        assert!(
            p.removed(),
            "the removal frame did not mark the session as a removal"
        );
    }

    fn line(id: &str, sender: &str, text: &str) -> ChatLine {
        ChatLine {
            msg_id: id.into(),
            sender_id: sender.into(),
            sender_name: sender.into(),
            sent_at_ms: 0,
            text: text.into(),
        }
    }

    #[test]
    fn chat_history_lands_and_a_chat_frame_appends() {
        let p = PresenceSignals::default();
        p.on_msg(&ServerMsg::ChatHistory {
            lines: vec![line("1", "bob", "hi"), line("2", "me", "hello")],
        });
        assert_eq!(p.snapshot().chat.len(), 2);
        p.on_msg(&ServerMsg::Chat {
            line: line("3", "carol", "hey"),
        });
        let chat = p.snapshot().chat;
        assert_eq!(chat.len(), 3);
        assert_eq!(chat.last().unwrap().msg_id, "3");
        assert_eq!(chat.last().unwrap().text, "hey");
    }

    #[test]
    fn a_chat_line_already_in_history_is_not_appended_twice() {
        // The join prologue registers the socket before the history snapshot
        // is read, so a line stored in that window arrives in `ChatHistory`
        // and again as a `chat` frame. The id is what keeps it from rendering
        // twice.
        let p = PresenceSignals::default();
        p.on_msg(&ServerMsg::ChatHistory {
            lines: vec![line("1", "bob", "hi"), line("2", "bob", "again")],
        });
        p.on_msg(&ServerMsg::Chat {
            line: line("2", "bob", "again"),
        });
        let chat = p.snapshot().chat;
        assert_eq!(
            chat.len(),
            2,
            "the duplicate history line was appended again"
        );
        assert_eq!(chat.last().unwrap().msg_id, "2");
        // A genuinely new line still appends.
        p.on_msg(&ServerMsg::Chat {
            line: line("3", "carol", "new"),
        });
        assert_eq!(p.snapshot().chat.len(), 3);
    }

    #[test]
    fn chat_history_is_ring_bounded_like_the_servers() {
        let p = PresenceSignals::default();
        // More history than the cap: the newest `CHAT_MAX_LINES` are kept.
        let lines: Vec<ChatLine> = (0..CHAT_MAX_LINES + 5)
            .map(|i| line(&format!("m{i}"), "bob", "x"))
            .collect();
        p.on_msg(&ServerMsg::ChatHistory { lines });
        let chat = p.snapshot().chat;
        assert_eq!(chat.len(), CHAT_MAX_LINES);
        assert_eq!(chat.first().unwrap().msg_id, "m5");
        // Live frames past the cap drop the oldest the same way.
        for i in 0..3 {
            p.on_msg(&ServerMsg::Chat {
                line: line(&format!("live{i}"), "bob", "x"),
            });
        }
        let chat = p.snapshot().chat;
        assert_eq!(chat.len(), CHAT_MAX_LINES);
        assert_eq!(chat.last().unwrap().msg_id, "live2");
    }

    #[test]
    fn the_outbox_sends_hand_chat_and_speaking() {
        let (tx, rx) = std::sync::mpsc::channel();
        let out = Outbox {
            tx,
            camera_off: Arc::new(AtomicBool::new(false)),
            mic: Arc::new(MicSignals::default()),
        };
        out.set_hand(true);
        assert_eq!(
            rx.try_recv().expect("the hand reached the socket's queue"),
            ClientMsg::SetHand { raised: true }
        );
        out.send_chat("hi".into());
        assert_eq!(
            rx.try_recv().expect("the chat reached the socket's queue"),
            ClientMsg::ChatSend { text: "hi".into() }
        );
        out.set_speaking(true);
        assert_eq!(
            rx.try_recv()
                .expect("the speaking reached the socket's queue"),
            ClientMsg::Speaking { speaking: true }
        );
    }

    fn move_directive(session_id: u32, revision: u64, index: u8) -> BreakoutMoveDirective {
        BreakoutMoveDirective {
            session_id,
            revision,
            target_room_index: index,
            target_room_id: if index == 0 {
                "main".into()
            } else {
                format!("main--b1-{index}")
            },
            transition_token: format!("t{session_id}-{revision}-{index}"),
            reason: openroom_proto::breakout::MoveReason::Assigned,
        }
    }

    #[test]
    fn a_duplicate_move_directive_is_queued_once_and_a_stale_one_never() {
        let signals = BreakoutSignals::default();
        let first = move_directive(1, 2, 1);
        signals.on_msg(&ServerMsg::BreakoutMove {
            directive: first.clone(),
        });
        // The or-rel mirror of the same directive.
        signals.on_msg(&ServerMsg::BreakoutMove {
            directive: first.clone(),
        });
        // A newer revision is news.
        signals.on_msg(&ServerMsg::BreakoutMove {
            directive: move_directive(1, 3, 1),
        });
        let update = signals.drain();
        assert_eq!(update.moves.len(), 2);
        assert_eq!(update.moves[0].revision, 2);
        assert!(signals.drain().moves.is_empty(), "a drain takes each once");
        // An old revision replayed after a newer one is refused.
        signals.on_msg(&ServerMsg::BreakoutMove { directive: first });
        assert!(signals.drain().moves.is_empty());
    }

    #[test]
    fn a_stale_tree_never_rewinds_the_phase() {
        let signals = BreakoutSignals::default();
        let mut open = openroom_proto::breakout::BreakoutTreeState::inactive();
        open.active = true;
        open.session_id = 7;
        open.revision = 5;
        open.phase = "open".into();
        signals.on_msg(&ServerMsg::BreakoutTree { tree: open.clone() });
        // An older revision (a replayed frame) is not news.
        let mut stale = open.clone();
        stale.revision = 4;
        stale.active = false;
        stale.phase = "inactive".into();
        signals.on_msg(&ServerMsg::BreakoutTree { tree: stale });
        assert_eq!(signals.drain().tree.unwrap().phase, "open");
        // A newer revision cannot move the phase backwards either.
        let mut backwards = open.clone();
        backwards.revision = 6;
        backwards.phase = "inactive".into();
        signals.on_msg(&ServerMsg::BreakoutTree { tree: backwards });
        assert!(
            signals.drain().tree.is_none(),
            "a phase cannot go backwards"
        );
        let mut closing = open;
        closing.revision = 6;
        closing.phase = "closing".into();
        signals.on_msg(&ServerMsg::BreakoutTree { tree: closing });
        assert_eq!(signals.drain().tree.unwrap().phase, "closing");
    }

    #[test]
    fn help_alerts_are_deduplicated_per_room_and_capped() {
        let signals = BreakoutSignals::default();
        for room_index in 1..=12u8 {
            signals.on_msg(&ServerMsg::BreakoutHelp {
                session_id: 1,
                room_index,
                requester_id: u64::from(room_index),
                requester_name: format!("p{room_index}"),
            });
        }
        // A second alert from the same room replaces the first.
        signals.on_msg(&ServerMsg::BreakoutHelp {
            session_id: 1,
            room_index: 12,
            requester_id: 99,
            requester_name: "again".into(),
        });
        let help = signals.drain().help;
        assert_eq!(help.len(), MAX_PENDING_HELP);
        assert_eq!(help.last().unwrap().requester_name, "again");
        assert!(
            help.iter().all(|h| h.room_index >= 3),
            "the oldest drop first"
        );
    }
}
