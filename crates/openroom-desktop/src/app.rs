//! The model, the messages, and the one place either changes.
//!
//! iced's Model-Update-View, taken literally: [`App`] is the whole state,
//! [`update`] is the only function that mutates it, [`view`] is a pure function
//! of it. A screen under [`crate::screens`] draws and returns messages; it never
//! touches a socket and never changes state, so "one model, one update" stays a
//! fact about the code rather than a rule someone remembers.
//!
//! Three things about the model are deliberate:
//!
//! - **The credential is not here.** A join attempt lives in
//!   [`JoinPhase`]; once it succeeds, the seat (and the [`Secret`] token) is the
//!   only thing that holds it, and nothing in this file prints it.
//! - **The network is a thread, not a future.** [`net::Handle`] posts commands
//!   and answers arrive as [`Message::Net`]; the UI never waits on a socket.
//! - **Every screen is reachable from `Screen`.** A probe run jumps straight to
//!   the screen it is measuring, so `scripts/desktop-budget.ps1` measures the
//!   real screen without a script driving the UI.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use iced::keyboard::{self, Key, key::Named};
use iced::widget::operation;
use iced::widget::qr_code;
use iced::{Element, Subscription, Task};

use openroom_client_core::files::{
    FileCatalog, FileOffer, IncomingError, IncomingTransfer, OfferStatus, OutgoingTransfer,
    chunk_count,
};
use openroom_client_core::http::ApiError;
use openroom_client_core::join::{JoinFailure, JoinPhase, Role, Seated};
use openroom_client_core::reactions::ReactionOverlayState;
use openroom_client_core::roomid::{self, RoomIdError};
use openroom_client_core::secret::Secret;
use openroom_client_media::camera_supervisor::CameraState;
use openroom_client_media::device_select::{
    DeviceId, DeviceInventory, DeviceKind, DeviceSelection, FallbackReason,
};
use openroom_client_media::screen_source::{CaptureTarget, TargetLabel};
use openroom_client_media::window_tabs::BrowserTabInfo;
use openroom_proto::api::{CreateRoom, Issued, JoinRoom, Mode, RoomIdRules};
use openroom_proto::datachannel::{ReactionKind, sender_id_for_participant};
use openroom_proto::files::{
    FILE_CHUNK_SIZE, FileAbortReason, FileMsg, MAX_CONCURRENT_DOWNLOADS_PER_RECEIVER,
    MAX_CREDITS_PER_TRANSFER, RESYNC_DOMAIN_FILES, WithdrawReason, encode_file_abort,
    encode_file_ack, encode_file_chunk, encode_file_complete, encode_file_offer_send,
    encode_file_pull_start, encode_file_withdraw,
};

use crate::files_worker;
use crate::grid::Fps;
use crate::i18n::{self, K, Lang};
use crate::lobby;
use crate::media;
use crate::net;
use crate::net_quality::NetQuality;
use crate::pen::{PenColor, PenMsg, PenSize, PenState, PenTool, Surface as PenSurface};
use crate::probe::{Probe, Screen as ProbeScreen};
use crate::screen_overlay_win::{
    LaserView, LiveView, OverlayCommand, OverlayEvent, OverlayFrame, OverlayMode, PillState,
    PointerPhase, TagView,
};
use crate::screens::{
    Live, Meeting, PanelTab, Prejoin, Screen, Share, meeting, prejoin, share, welcome,
};
use crate::settings::{HwEncodeChoice, UserSettings};
use crate::theme;
use crate::timer::Delay;
use crate::whiteboard::{AnnMsg, AnnState, WbMsg, WbState, WbTextEdit, WbTool};
use crate::{link, theme::Tokens};
use openroom_client_core::canvas::{BoardState, CanvasObject, MonitorRect};
use openroom_proto::canvas::{
    BoardAction, CanvasMsg, CanvasObjectData, CanvasScope, ClearMode, NormPoint, ObjectId, ToolKind,
};

/// Where the client is pointed when nothing says otherwise. A dev deployment is
/// `openroomd` on the loopback interface; `OPENROOM_SERVER` overrides it.
pub const DEFAULT_SERVER: &str = "http://localhost:8080";

/// The frame rate the grid is fed when the meeting screen opens. The product's
/// target (ADR-0020) and the rate the budget is stated at.
pub const MEETING_FPS: Fps = 30;

/// The frame rate a meeting presents at while a media thread is live. A 30 fps
/// share on a 60 Hz panel lands on every second vsync; a 30 Hz frame clock could
/// only ever present at the capture rate and would quantise the pacing
/// measurement to 33 ms, so the live meeting runs its frame clock at 60 Hz and
/// the probe's `frame_gaps` can see a 2:1 cadence at all. The synthetic grid (a
/// budget probe, no seat) keeps `MEETING_FPS`, the 30 fps its budget is stated
/// at.
pub const LIVE_FPS: Fps = 60;

/// The housekeeping clock a normal live meeting's grid ticker runs at.
///
/// A live meeting no longer redraws on a 60 Hz grid/ticker pump: new decoded
/// pictures wake the UI through the media thread's coalesced
/// [`media::Event::VideoFrame`] nudge (one redraw per new picture), and this
/// coarse clock only runs the housekeeping the dock/HUD need (mic meter,
/// render sample, probe feed, reaction prune, file stall check, announcement
/// expiry). Five hertz keeps those responsive at a fraction of the CPU of the
/// old 60 Hz clock. Budget probes keep `meeting_fps` so the measurement
/// baseline is unchanged.
pub const HOUSEKEEPING_FPS: Fps = 5;

/// The frame clock rate for a meeting: `LIVE_FPS` when a media thread exists,
/// else `MEETING_FPS`. A pure function so the choice is unit-testable.
fn meeting_fps(live: bool) -> Fps {
    if live { LIVE_FPS } else { MEETING_FPS }
}

/// The grid ticker rate a meeting opens at: a live meeting in normal use runs
/// at the coarse [`HOUSEKEEPING_FPS`] (video motion redraws on media nudges,
/// not on the grid clock); a budget probe keeps `meeting_fps(live)` so its
/// cadence measurement is unchanged; a synthetic (no live session) grid keeps
/// `MEETING_FPS`. Pure so the choice is unit-testable.
fn grid_fps(live: bool, probe: bool) -> Fps {
    if live && !probe {
        HOUSEKEEPING_FPS
    } else {
        meeting_fps(live)
    }
}

/// The room-ID rules assumed before `GET /api/mode` answers. They are the web
/// client's defaults (`web/src/screens/welcome.ts`), and the server is still the
/// authority: these only decide what the form says while the user types.
const DEFAULT_RULES: RoomIdRules = RoomIdRules {
    min_len: 4,
    max_len: 64,
    require_all_classes: false,
};

/// How long a copy button says "Copied" before it says "Copy" again.
const COPY_FEEDBACK: Duration = Duration::from_secs(2);

/// How long a notice stays up before it dismisses itself (the web toast's 6 s).
const NOTICE_TTL: Duration = Duration::from_secs(6);

/// How long the fullscreen Stage HUD stays up after the last pointer move.
const STAGE_HUD_IDLE: Duration = Duration::from_millis(2500);

/// The fullscreen Stage HUD's auto-hide state: the bar fades out after
/// STAGE_HUD_IDLE without a pointer move, and any move brings it back. While
/// the pointer rests on the HUD/strip or the user is actively drawing/editing/
/// dragging it stays up.
#[derive(Default)]
pub struct StageHud {
    last_poke: Option<std::time::Instant>,
    pub idle: bool,
    hovered: bool,
}

impl StageHud {
    fn poke_at(&mut self, now: std::time::Instant) {
        self.last_poke = Some(now);
        self.idle = false;
    }
    /// A pointer moved over the Stage (or fullscreen just opened).
    pub fn poke(&mut self) {
        self.poke_at(std::time::Instant::now());
    }
    /// The pointer entered (`true`) or left (`false`) the HUD/strip. Entering
    /// keeps it awake; leaving restarts the full idle window from now.
    pub fn set_hover(&mut self, hovered: bool) {
        self.hovered = hovered;
        self.poke_at(std::time::Instant::now());
    }
    /// Forget the HUD the fullscreen Stage owned. Removing the layer (leaving
    /// fullscreen, the Stage ending, a room teardown) never delivers the
    /// MouseArea's exit, so a leftover `hovered` would keep the next
    /// fullscreen HUD awake forever.
    pub fn reset(&mut self) {
        self.idle = false;
        self.hovered = false;
        self.last_poke = None;
    }
    /// One clock tick: hide the bar once the idle window has elapsed unless
    /// `held` (active drawing/text editing/dragging) or the HUD is hovered.
    /// A held tick refreshes the clock so the full window starts at release.
    pub fn tick_at(&mut self, now: std::time::Instant, held: bool) {
        if held || self.hovered {
            self.poke_at(now);
            return;
        }
        if !self.idle
            && self
                .last_poke
                .is_some_and(|at| now.duration_since(at) >= STAGE_HUD_IDLE)
        {
            self.idle = true;
        }
    }
    pub fn tick(&mut self, held: bool) {
        self.tick_at(std::time::Instant::now(), held);
    }
}

/// Whether a fullscreen HUD tick must hold the HUD awake: a stroke in
/// progress, an inline text editor open, or a dock/bar drag in flight.
fn stage_hud_held(app: &App) -> bool {
    app.pen.stroke.is_some()
        || app.pen.pointer_down
        || app.pen.text_edit.is_some()
        || app.pen.drag.is_some()
        || app.ann_drag.is_some()
        || app.ann.text_edit.is_some()
        || app.wb.text_edit.is_some()
}

/// A refusal or failure, ready to show. The heading is already localised — a
/// sentence with numbers in it (`err.roomIdLen`) cannot be a bare `K`, so the
/// construction site fills it and the banner just draws the string.
#[derive(Debug)]
pub struct Notice {
    pub heading: String,
    pub detail: Option<String>,
    /// A retry button is offered only when retrying could change the answer.
    pub retryable: bool,
}

/// What the client knows about the deployment it is talking to.
pub enum ModeState {
    /// The `GET /api/mode` call is in flight or has not been made.
    Loading,
    Ready(Mode),
    /// The call failed. The form keeps working against the default rules and the
    /// server still gets the last word when a button is pressed. The reason is
    /// not kept here: it is already the [`Notice`] on screen, and a second copy
    /// would be a second thing to keep in step.
    Failed,
}

/// Which of the three copyable things a button copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyKind {
    Link,
    Room,
    Passcode,
}

/// Which chat lines have already been folded into the transcript, for
/// unread counting. The three states are the point: an empty first
/// snapshot must not read as 'nothing seen yet, count the join history',
/// because the next snapshot's lines are then the first real news.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ChatSeen {
    /// No snapshot for this meeting yet: the first one is history, not unread.
    #[default]
    Uninitialized,
    /// The first snapshot(s) carried no chat at all: every line in the next
    /// snapshot is fresh.
    Empty,
    /// The id of the last line already folded in.
    LastId(String),
}

/// The whole application state.
pub struct App {
    pub lang: Lang,
    pub dark: bool,
    pub server: String,
    /// `None` when the deployment the app was pointed at is one this client
    /// cannot speak (an `https://` base in M1, a malformed one). The reason is
    /// shown instead of failing on every button.
    pub net: Option<net::Handle>,
    pub mode: ModeState,
    pub screen: Screen,
    pub form: welcome::Form,
    pub share: Option<Share>,
    pub prejoin: Prejoin,
    pub meeting: Option<Meeting>,
    /// This client's own screen share, once the media thread reports one. `Some`
    /// with `control:false` when the meeting cannot back a share (a build
    /// without display capture), so the dock draws the control disabled instead
    /// of hiding a capability; `None` only before the first reply, or when the
    /// media thread failed to start.
    pub screen_share: Option<media::ScreenReply>,
    /// The system-audio side of this client's share, once the media thread
    /// reports one. `None` before the first reply and after every teardown, so
    /// the dock's cue never claims a state no thread backs.
    pub share_audio: Option<media::ShareAudioReply>,
    /// Whether the participant asked their share to carry system audio. A
    /// preference only: the thread's reply says whether it is actually mixed in.
    pub share_audio_enabled: bool,
    /// The displays and windows a share can capture, for the dock's picker.
    /// Enumerated at startup, re-read when the picker's Refresh is pressed and
    /// whenever Share is pressed, so a display attached mid-meeting is offered.
    pub share_targets: Vec<(CaptureTarget, TargetLabel)>,
    /// The display the next share will capture. Chosen in the dock, and ignored
    /// while a share is starting or live (the picker is only shown when idle).
    pub share_target: CaptureTarget,
    /// The always-open target picker: false unless Share was pressed and no
    /// share is live. Pressing Share enumerates the displays and windows and
    /// opens it, so a laptop with one monitor still gets a choice rather than a
    /// silent auto-start; choosing a row (or Cancel) closes it.
    pub share_picker_open: bool,
    /// The open browser tabs of the picker, from the background scan the
    /// picker fires when it opens or refreshes. Empty until the scan lands
    /// (and on a build with no tab enumeration), so the picker's tab
    /// section simply shows its heading and note.
    pub share_tabs: Vec<BrowserTabInfo>,
    /// Whether a browser-tab scan is in flight for the open picker.
    pub share_tabs_loading: bool,
    /// Generation of the latest browser-tab scan. A scan stamps its reply
    /// with the generation it was spawned under; a reply whose generation
    /// no longer matches (the picker closed, or a newer scan superseded
    /// it) is dropped instead of landing over a closed or refreshed picker.
    pub share_tabs_gen: u64,
    /// Monotonic sequence of join/create requests sent to the net worker.
    /// Each request stamps its reply with the sequence it was sent under;
    /// a reply whose sequence no longer matches is a late answer to an
    /// abandoned request and is ignored.
    pub join_seq: u64,
    pub phase: JoinPhase,
    pub notice: Option<Notice>,
    /// The one-shot that dismisses the notice after [`NOTICE_TTL`]. Hovering
    /// the notice pauses it; leaving restarts the full countdown.
    pub notice_delay: Option<Delay>,
    /// Whether the pointer is over the notice, which pauses its countdown.
    pub notice_hovered: bool,
    /// The copy button whose label is currently "Copied", and the clock that
    /// puts it back.
    pub copy: Option<(CopyKind, Delay)>,
    /// `Some` only in a budget run; `None` in every normal launch.
    pub probe: Option<Probe>,
    /// The participant has acknowledged the headphones warning for this meeting.
    /// In memory only, never written to disk: it is a statement about *this*
    /// meeting ("I am listening on headphones now"), not a stored preference, so
    /// a fresh launch — and the next meeting — warns again. It hides the red
    /// echo-cancellation line the send path shows while a microphone is live.
    pub headphones_ack: bool,
    /// Whether the meeting shows its measurement lines. Off by default: the
    /// decode report and the camera's counters are for a diagnosis, and six
    /// lines of them cost the Stage a third of the window on every launch.
    pub show_stats: bool,
    /// Whether the window is currently fullscreen. The Stage's control is the
    /// only thing that sets it and [`restore_windowed`] the only thing that
    /// clears it, so every path that drops a live session gives the window
    /// back rather than leaving the next Stage reading `false` over a
    /// still-fullscreen window.
    pub window_fullscreen: bool,
    /// The fullscreen Stage HUD's auto-hide state (see [`StageHud`]).
    pub stage_hud: StageHud,
    /// Whether this client's own window is maximized, as last reported by
    /// the SelfMaximized query a window/tab share start makes. A share
    /// start reads it to un-maximize the window before capturing, so the
    /// shared window is not covered by this Stage.
    pub window_maximized: bool,
    /// The network quality the media thread's estimator last reported
    /// (W2-L16), for the meeting header's chip. App-level rather than on
    /// the Live session (screens/mod.rs is outside this change's file
    /// list), so a quality event still lands while the meeting's live
    /// handle is mid-rebuild.
    pub net_quality: NetQuality,
    /// Latest RTT to the SFU (ms) from the media thread's transport
    /// stats, for the chip's metrics suffix. `None` until feedback lands.
    pub net_rtt_ms: Option<f32>,
    /// Latest windowed loss (percent) from the transport stats, for the
    /// chip's metrics suffix. `None` until feedback lands.
    pub net_loss_pct: Option<f32>,
    /// The reconnect attempt currently in flight (Some while the media
    /// thread is reconnecting), for the chip's attempt count.
    pub reconnect_attempt: Option<u32>,
    /// Whether the reconnect budget ran out: the header shows its terminal
    /// banner with Retry, and the meeting stays up (the media thread keeps
    /// the screen; only the pipes are down).
    pub reconnect_failed: bool,
    /// The worst audio jitter p95 (ms) in the last snapshot, for the weak
    /// chip's detail line.
    pub net_jitter_p95_ms: f32,
    /// The visible video pictures the last presented frame drew, or `None`
    /// before one has been recorded. [`wants_frame_events`] diffs it against
    /// the meeting's current pictures to decide whether the per-vsync
    /// `frames()` subscription is worth paying for (see
    /// [`should_redraw_video`]). Seeded on the first grid tick and written on
    /// every present.
    video_presented: Option<VideoFrameSet>,
    /// Whether this client's own window is currently excluded from desktop
    /// capture ([`crate::affinity`]). Set while a local share runs, so the
    /// captured display cannot contain the Stage mirroring itself, and cleared
    /// when the share stops. When the exclusion cannot be applied the Stage
    /// draws a static card in place of the live preview.
    pub capture_excluded: bool,
    /// The value the last [`crate::affinity`] task asked the window thread for.
    /// A refusal clears `capture_excluded` and, once per share session, this
    /// field too, so the next media event re-issues the call one time (see
    /// `capture_exclusion_retried`); a second refusal leaves it latched.
    pub capture_exclusion_attempted: Option<bool>,
    /// Whether the one retry after a refused exclusion has been spent for
    /// the current share session. Reset when no share is running, so the
    /// next session gets its own retry.
    pub capture_exclusion_retried: bool,
    /// Whether the gate-off (`OPENROOM_SHARE_EXCLUDE_SELF=0`) one-shot `WDA_NONE`
    /// task has been issued for the current share session. Reset alongside
    /// `capture_exclusion_retried` when no share is running.
    pub capture_exclusion_none_sent: bool,
    /// Whether a local share capture is wanted right now: set when a share
    /// start issues (BeginCapture, before the capture opens) and cleared
    /// on every explicit stop, leave and error-end path. The capture
    /// exclusion follows this intent rather than the media thread's last
    /// reply, so the claiming replies between the command and the first
    /// frame cannot flicker the exclusion off mid-start.
    pub share_capture_intent: bool,
    /// The target whose share start is in flight: recorded when the picker
    /// row is chosen, carried through the restore/foreground chain, and
    /// spent by the CaptureExcluded reply that finally sends SetScreen.
    /// None whenever no start is pending.
    pub pending_capture_target: Option<CaptureTarget>,
    /// Monotonic counter of share starts. Every start takes the next id;
    /// every cancel, stop, leave and terminal Screen reply bumps it past
    /// the id it ends, so an id is never reused within a process.
    pub share_start_id: u64,
    /// The id of the share start currently in flight (its
    /// SelfMaximized / foreground / affinity chain, and then its claim),
    /// or None when no start is in flight. Chain replies carry an id and
    /// are honoured only while it equals this field: a stale BeginCapture
    /// from a previous room can never auto-share in the next one.
    pub active_share_start_id: Option<u64>,
    /// The last device inventory the media thread reported, for the device
    /// modal's rows. Empty until the first `RefreshDevices` answer arrives.
    pub devices: DeviceInventory,
    /// Whether the device modal is open. Only one overlay is up at a time:
    /// opening this closes the share picker, and opening the picker closes this.
    pub devices_open: bool,
    /// The persisted user settings (W2-L15): the device picks and the AEC /
    /// NS / hardware-encode toggles the settings overlay edits. Loaded once
    /// in App::new and written back on every settings change; the live
    /// atomics on the media handle are what a meeting actually runs, seeded
    /// from the environment-resolved values of these at meeting start.
    pub settings: UserSettings,
    /// In-session settings toggles, recorded by the settings overlay.
    /// Without these, a lobby toggle made while OPENROOM_AEC / OPENROOM_NS /
    /// OPENROOM_HW_VIDEO is set would snap straight back: the accessors resolve
    /// env over file, so the press would appear to do nothing until the
    /// next launch. An in-session toggle wins for this process (and seeds
    /// the next meeting's media atomics); at the next launch the override
    /// is gone and the environment re-wins over the persisted choice, as
    /// the settings overlay's env notes already say.
    pub aec_session_override: Option<bool>,
    pub ns_session_override: Option<bool>,
    pub hw_session_override: Option<HwEncodeChoice>,
    /// Where the settings file lives. Resolved once in App::new (see
    /// crate::settings::resolve_settings_path) and kept so every persist
    /// writes the same file the load read.
    pub settings_path: PathBuf,
    /// Whether the settings overlay is open. Only one overlay is up at a
    /// time, like devices_open: opening either closes the other (and the
    /// share picker), and Esc closes this one first of all (see on_escape).
    pub settings_open: bool,
    /// The microphone, speaker and camera the participant picked, remembered so
    /// the modal can mark the active row. `Default` follows the OS default.
    pub mic_device: DeviceSelection,
    pub speaker_device: DeviceSelection,
    pub camera_device: DeviceSelection,
    /// The one-line fallback a live switch or a hot-plug loss raised, held while
    /// the modal is open. Cleared when the modal opens or a new pick is made.
    pub device_notice: Option<(DeviceKind, FallbackReason)>,
    /// The pre-join lobby's local-only preview: the camera and the microphone
    /// opened on this machine while the user sits on the pre-join screen, with
    /// no socket and no room. `Some` only on that screen, and released - the
    /// devices closed, bounded - before the meeting's media thread starts, so
    /// Windows' exclusive camera is never asked for twice at once.
    pub lobby: Option<lobby::Handle>,
    /// The lobby preview's newest camera state, for the preview's lost-camera
    /// line. `None` until the preview reports one.
    pub lobby_camera: Option<CameraState>,
    /// The lobby's last speaker-test answer, or `None` before the test is
    /// pressed (and after it is cleared).
    pub lobby_speaker: Option<lobby::SpeakerTest>,
    /// The microphone level sampled on the last frame-clock tick, `0.0..=1.0`,
    /// for the dock's meter. Read lock-free from the media handle's meter slot —
    /// a display, not a signal, so it rides the tick rather than a message.
    pub mic_level: f32,
    /// Whether push-to-talk is held: true from a `Space` press until its release,
    /// cleared early by a window blur, by the share picker opening, by leaving
    /// the meeting, or by a strict host mute arriving. While set, the dock's cue
    /// reads "Talking".
    pub ptt_active: bool,
    /// The microphone's effective `sending` state when push-to-talk began, put
    /// back when it ends. `None` while push-to-talk is idle.
    ptt_restore: Option<bool>,
    /// The room's live roster (participants, with hand and speaking flags), from
    /// the media thread's `Event::Room`. Empty until the first snapshot, and
    /// cleared when the meeting ends.
    pub roster: Vec<openroom_proto::ws::RosterEntry>,
    /// The room's recent chat, oldest first, from the media thread's
    /// `Event::Room`. Bounded by the server's own ring; cleared on leave.
    pub chat: Vec<openroom_proto::ws::ChatLine>,
    /// This client's own hand. Optimistic on the dock control; the room's
    /// `hand_raised` frame (through `Event::Room`) is the truth that follows.
    pub hand_raised: bool,
    /// The last hand value the *server* stated for this client. A `Room` event
    /// arrives for a chat line or a peer's speech too, carrying the last hand
    /// value rather than a fresh one; comparing against this means such a
    /// snapshot cannot flip an optimistic press back down before its echo
    /// catches up, while a real statement (a join, or a host lowering the hand)
    /// still applies.
    server_hand: bool,
    /// Which face of the in-meeting side drawer is showing, or `None` when it is
    /// closed. One panel at a time, so it is an `Option<PanelTab>` rather than two
    /// flags that could both be set.
    pub panel: Option<PanelTab>,
    /// Chat lines that arrived from others while the Chat tab was closed. Cleared
    /// when Chat opens, and on leave; it is what the dock's Chat control badges.
    pub chat_unread: usize,
    /// The chat composer's text, owned here so the input survives a redraw.
    pub chat_input: String,
    /// The id of the last chat line folded into `chat`, so the next snapshot can
    /// tell which lines are new without the vector's length (which the ring
    /// buffer can shrink) deciding it.
    chat_seen: ChatSeen,
    /// Whether the room is locked, from the seat's `room_locked` frame through
    /// [`media::Event::Room`]. Room-wide, so every participant shows the badge
    /// and a moderator's control names the state the server confirmed.
    pub room_locked: bool,
    /// The participant a moderator has armed for removal, awaiting confirmation.
    /// `None` when no confirmation is pending; one at a time, so this is an
    /// `Option<String>` rather than a set that could arm several rows.
    pub remove_pending: Option<String>,
    /// The server's reason for the last refused moderation call, shown on the
    /// meeting screen until dismissed or replaced by the next press. `None`
    /// when nothing was refused this session.
    pub moderation_notice: Option<String>,
    /// Live reaction badges (Wave 4): who reacted, with what, and when —
    /// added on a broadcast, pruned on the reaction ticker (and
    /// opportunistically on the frame tick). Cleared with the presence.
    pub reaction_overlay: ReactionOverlayState,
    /// Whether the dock's reaction picker is open. One overlay at a time,
    /// like the share picker: opening it closes the others, and Esc closes
    /// it in its own tier.
    pub reactions_picker_open: bool,
    /// The reaction animation clock: started on the first live reaction,
    /// dropped as soon as the overlay empties, so a quiet room pays no
    /// tick for badges nobody is drawing (see `subscription`).
    pub reaction_ticker: Option<crate::grid::Ticker>,
    /// The merged data-channel readiness `[rt, rel, files]` the media
    /// thread reports, kept for the dock's care and tests. The write path
    /// in the media thread is authoritative; this is its mirror.
    pub data_channels_ready: (bool, bool, bool),
    /// The whiteboard mirror: board state, the core scene, toolbar
    /// selection and pointer state (see `crate::whiteboard`). Reset with
    /// the presence on every teardown.
    pub wb: WbState,
    /// The screen-annotation mirror: the share layer's state, the core
    /// scene for the current share session, the presenter's Win32 overlay
    /// and the viewer toolbar (see `crate::whiteboard`'s `AnnState`).
    /// Reset with the presence on every teardown.
    pub ann: AnnState,
    /// The always-on pen: the floating dock, its per-surface local ink layers
    /// and the in-flight stroke (see `crate::pen`). Local only - nothing here
    /// reaches the wire - and reset with the presence on teardown.
    pub pen: PenState,
    /// The annotation bar's drag in progress, if any: the pointer's
    /// window-space press point and the card's origin when it started. Kept on
    /// the app (not the grip canvas) so the drag survives the pointer leaving
    /// the grip band, and cleared on release, cancel or focus loss.
    pub ann_drag: Option<crate::pen::DragState>,
    /// The annotation bar's own placement for the session: the last dragged
    /// top-left and the Stage size it was laid out in. On the app rather than
    /// a static so leaving/resetting a room returns the bar to its default
    /// seat, and the view never mutates a global.
    pub(crate) ann_bar_place: crate::screens::meeting::AnnBarPlace,
    /// The file-transfer state: the offer catalog the Chat drawer renders,
    /// the worker thread that hashes, serves and writes file bytes, and the
    /// credit state machines of every running upload and download (see
    /// [`FilesState`]). Reset with the presence on every teardown.
    pub files: FilesState,
    /// Breakout rooms: the tree/snapshot the socket reports, the transition
    /// barrier that drains one room before joining the next, the help queue,
    /// the broadcast toast and the host manager's draft (see
    /// [`crate::breakout_ui`]). Reset with the presence on every teardown.
    pub breakout: crate::breakout_ui::BreakoutUi,
}

impl App {
    /// Build the model. `process_start` is stamped in `main` so the probe's
    /// startup number is the process's own, not `wsl.exe`'s.
    pub fn new(process_start: Instant) -> Self {
        let wanted =
            std::env::var("OPENROOM_SERVER").unwrap_or_else(|_| DEFAULT_SERVER.to_string());
        let (net, server, boot_notice) = match net::Handle::spawn(&wanted) {
            Ok(handle) => {
                let server = handle.base().to_string();
                (Some(handle), server, None)
            }
            Err(error) => (
                None,
                wanted,
                Some(Notice {
                    heading: i18n::t(Lang::Vi, K::ErrNetwork).to_string(),
                    detail: Some(error.to_string()),
                    retryable: false,
                }),
            ),
        };

        let mut form = welcome::Form::default();
        if let Some((room, passcode)) = invitation_arg() {
            form.join_room = room;
            form.join_passcode = passcode;
        }
        // Seed the form from the environment when nothing else has. An invitation
        // link wins over it; these are for a scripted or two-machine bring-up,
        // where `OPENROOM_ROOM`/`OPENROOM_NAME` used to be read only by the measurement probe
        // and so did nothing for an interactive launch.
        if form.join_room.is_empty()
            && let Ok(room) = std::env::var("OPENROOM_ROOM")
        {
            form.join_room = room;
        }
        if form.name.is_empty()
            && let Ok(name) = std::env::var("OPENROOM_NAME")
        {
            form.name = name;
        }

        let mut app = Self {
            lang: Lang::Vi,
            dark: theme::PREFERRED_MODE == theme::Mode::Dark,
            server,
            net,
            mode: ModeState::Loading,
            screen: Screen::Welcome,
            form,
            share: None,
            prejoin: Prejoin::default(),
            meeting: None,
            screen_share: None,
            share_audio: None,
            share_audio_enabled: false,
            share_targets: openroom_client_media::screen_source::ScreenSource::targets(),
            share_target: CaptureTarget::Primary,
            share_picker_open: false,
            share_tabs: Vec::new(),
            share_tabs_loading: false,
            share_tabs_gen: 0,
            join_seq: 0,
            phase: JoinPhase::Idle,
            notice: boot_notice,
            notice_delay: None,
            notice_hovered: false,
            copy: None,
            probe: None,
            headphones_ack: false,
            show_stats: false,
            window_fullscreen: false,
            stage_hud: StageHud::default(),
            window_maximized: false,
            net_quality: NetQuality::Good,
            net_rtt_ms: None,
            net_loss_pct: None,
            reconnect_attempt: None,
            reconnect_failed: false,
            net_jitter_p95_ms: 0.0,
            video_presented: None,
            capture_excluded: false,
            capture_exclusion_attempted: Some(false),
            capture_exclusion_retried: false,
            capture_exclusion_none_sent: false,
            share_capture_intent: false,
            pending_capture_target: None,
            share_start_id: 0,
            active_share_start_id: None,
            devices: DeviceInventory::default(),
            devices_open: false,
            settings: UserSettings::default(),
            aec_session_override: None,
            ns_session_override: None,
            hw_session_override: None,
            settings_path: PathBuf::new(),
            settings_open: false,
            mic_device: DeviceSelection::Default,
            speaker_device: DeviceSelection::Default,
            camera_device: DeviceSelection::Default,
            device_notice: None,
            lobby: None,
            lobby_camera: None,
            lobby_speaker: None,
            mic_level: 0.0,
            ptt_active: false,
            ptt_restore: None,
            roster: Vec::new(),
            chat: Vec::new(),
            hand_raised: false,
            server_hand: false,
            panel: None,
            chat_unread: 0,
            chat_input: String::new(),
            chat_seen: ChatSeen::Uninitialized,
            room_locked: false,
            remove_pending: None,
            moderation_notice: None,
            reaction_overlay: ReactionOverlayState::default(),
            reactions_picker_open: false,
            reaction_ticker: None,
            data_channels_ready: (false, false, false),
            wb: WbState::default(),
            ann: AnnState::default(),
            pen: PenState::default(),
            ann_drag: None,
            ann_bar_place: Default::default(),
            files: FilesState::start(),
            breakout: crate::breakout_ui::BreakoutUi::default(),
        };

        // The persisted settings seed the device picks the lobby and the
        // meeting open on (the environment has no say over devices): a
        // stored id that is gone or blank reads as the OS default, through
        // the same DeviceSelection the modal writes.
        app.settings_path = crate::settings::resolve_settings_path();
        app.settings = crate::settings::load(&app.settings_path);
        app.mic_device = selection_from_stored(app.settings.microphone.as_deref());
        app.speaker_device = selection_from_stored(app.settings.speaker.as_deref());
        app.camera_device = selection_from_stored(app.settings.camera.as_deref());
        app.probe = Probe::from_env(process_start, Instant::now());
        if let Some(probe) = &app.probe {
            app.present_for_probe(probe.screen());
        }
        if let Some(handle) = &app.net {
            handle.send(net::Command::Mode);
        }
        app
    }

    /// Show a notice and arm its auto-dismiss. The timer belongs to the notice,
    /// so a new message always replaces a pending countdown instead of inheriting it.
    pub fn show_notice(&mut self, notice: Notice) {
        self.notice = Some(notice);
        self.notice_hovered = false;
        self.notice_delay = Some(Delay::start(NOTICE_TTL));
    }

    /// Re-arm or drop the countdown after a hover change: a hovered notice has
    /// no deadline, and leaving it restarts the full NOTICE_TTL (the web rule).
    fn arm_notice(&mut self) {
        self.notice_delay = if self.notice.is_some() && !self.notice_hovered {
            Some(Delay::start(NOTICE_TTL))
        } else {
            None
        };
    }

    /// This client's own participant id, from the seat the join left behind.
    /// `None` on a synthetic grid with no seat (a budget probe), where no roster
    /// row is this client's own.
    pub fn me(&self) -> Option<&str> {
        match &self.phase {
            JoinPhase::Seated(seated) => Some(seated.participant_id.as_str()),
            _ => None,
        }
    }

    /// This client's own role, from the roster the server published (the truth),
    /// falling back to the seat's role before the first roster arrives. `None`
    /// on a synthetic grid with no seat, where nothing is this client's to
    /// moderate.
    pub fn my_role(&self) -> Option<Role> {
        if let Some(me) = self.me()
            && let Some(entry) = self.roster.iter().find(|e| e.participant_id == me)
        {
            return Role::parse(&entry.role);
        }
        match &self.phase {
            JoinPhase::Seated(seated) => Some(seated.role),
            _ => None,
        }
    }

    /// Whether echo cancellation is on right now: the live meeting's shared
    /// flag when a meeting is up (so an in-session toggle shows at once),
    /// else the environment-resolved persisted choice the next meeting
    /// would seed from.
    pub fn aec_enabled(&self) -> bool {
        if let Some(handle) = media_handle(self) {
            return handle
                .aec_enabled()
                .load(std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(on) = self.aec_session_override {
            return on;
        }
        media::resolve_aec_enabled(
            std::env::var("OPENROOM_AEC").ok().as_deref(),
            self.settings.aec3_enabled,
        )
    }

    /// Whether noise suppression is on right now (see aec_enabled).
    pub fn ns_enabled(&self) -> bool {
        if let Some(handle) = media_handle(self) {
            return handle
                .ns_enabled()
                .load(std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(on) = self.ns_session_override {
            return on;
        }
        media::resolve_ns_enabled(
            std::env::var("OPENROOM_NS").ok().as_deref(),
            self.settings.rnnoise_enabled,
        )
    }

    /// The screen encoder's hardware choice right now: the live atomic's
    /// choice in a meeting, else the environment-resolved persisted choice.
    /// (The camera is never on this policy: it stays on its software
    /// simulcast encoder by the W2-L12 decision.)
    pub fn hw_encode(&self) -> HwEncodeChoice {
        if let Some(handle) = media_handle(self) {
            return crate::settings::choice_from_atomic(&handle.hw_policy());
        }
        if let Some(choice) = self.hw_session_override {
            return choice;
        }
        crate::settings::resolve_hw_choice(
            std::env::var("OPENROOM_HW_VIDEO").ok().as_deref(),
            self.settings.hw_video_policy,
        )
    }

    /// The deployment's room-ID rules, or the defaults until it has answered.
    pub fn rules(&self) -> &RoomIdRules {
        match &self.mode {
            ModeState::Ready(mode) => &mode.room_id,
            _ => &DEFAULT_RULES,
        }
    }

    /// The window title, in the app's language.
    pub fn title(&self) -> String {
        i18n::t(self.lang, K::AppTitle).to_string()
    }

    /// The iced theme, derived from the token table (see `theme.rs`).
    pub fn theme(&self) -> iced::Theme {
        theme::tokens(self.dark).theme()
    }

    /// Jump straight to the screen a budget run is measuring, so the script sees
    /// the real screen without driving the UI. Called once, at boot.
    fn present_for_probe(&mut self, screen: ProbeScreen) {
        match screen {
            ProbeScreen::Welcome => {}
            ProbeScreen::Share => self.open_share("DEMO-1234", "", "Probe"),
            ProbeScreen::Prejoin => {
                self.prejoin = Prejoin {
                    room: "DEMO-1234".into(),
                    passcode: String::new(),
                    mic: true,
                    cam: true,
                };
                self.screen = Screen::Prejoin;
                start_lobby(self);
            }
            ProbeScreen::Grid => self.enter_meeting("Probe", false, true),
            ProbeScreen::Meeting => self.enter_live_meeting(),
        }
    }

    /// Join the room `OPENROOM_ROOM` names, for a measurement run.
    ///
    /// This is the pre-join path with no user in it: the same `Join` command
    /// the join button sends, so the media thread starts when the server answers
    /// and the probe's window opens when the first snapshot arrives. With no
    /// `OPENROOM_ROOM` there is nothing to join and the synthetic grid is shown
    /// instead — the M1 measurement — rather than a probe that hangs on a room
    /// that does not exist. `OPENROOM_NAME` and `OPENROOM_PASSCODE` are optional.
    fn enter_live_meeting(&mut self) {
        let Ok(room) = std::env::var("OPENROOM_ROOM") else {
            self.enter_meeting("Probe", false, true);
            return;
        };
        let name = std::env::var("OPENROOM_NAME").unwrap_or_else(|_| "Probe".to_string());
        let passcode = std::env::var("OPENROOM_PASSCODE").unwrap_or_default();
        self.form.name = name;
        self.prejoin = Prejoin {
            room,
            passcode,
            mic: true,
            cam: true,
        };
        self.screen = Screen::Prejoin;
        join_now(self);
    }

    /// Show the share screen for a room the client now holds a seat in.
    fn open_share(&mut self, room: &str, passcode: &str, name: &str) {
        let link = link::invitation(&self.server, room, passcode);
        // Encoding can fail only for input larger than a QR code can hold; the
        // screen then shows the link without a code rather than a wrong one.
        let qr = qr_code::Data::new(link.as_bytes()).ok();
        self.share = Some(Share {
            room: room.to_string(),
            passcode: passcode.to_string(),
            link,
            qr,
        });
        self.form.name = name.to_string();
        self.screen = Screen::Share;
    }

    /// Enter the meeting: build the grid, open its frame clock, and — when this
    /// client holds a seat — start the media thread that subscribes to everyone
    /// else. `cam_on` is the camera's initial state (the pre-join toggle on the
    /// join path, on for a host who just started the meeting); `mic_on` is the
    /// microphone's, likewise the lobby's answer.
    ///
    /// The pre-join lobby's preview is released first: its camera and microphone
    /// handles are closed, bounded, before the media thread opens them, which is
    /// the one stop-before-start order in the build ([lobby::handoff]).
    pub(crate) fn enter_meeting(&mut self, name: &str, cam_on: bool, mic_on: bool) {
        // The previous room's presence is over; the new one starts with an empty
        // drawer, no hand up, and no unread.
        clear_presence(self);
        self.panel = None;
        self.settings_open = false;
        self.devices_open = false;
        self.device_notice = None;
        self.share = None;
        self.copy = None;
        close_share_picker(self);
        let preview = self.lobby.take();
        let live = lobby::handoff(
            preview
                .as_ref()
                .map(|handle| handle as &dyn lobby::PreviewSession),
            || self.start_media(cam_on, mic_on),
        );
        self.lobby_camera = None;
        self.lobby_speaker = None;
        let fps = grid_fps(live.is_some(), self.probe.is_some());
        let mut grid = crate::grid::Grid::new(fps);
        grid.open(fps);
        // The render governor acts on a live meeting — the product path — and is
        // held off on the synthetic grid, which is the renderer's 25-tile
        // throughput baseline: the M2 frame budget asks whether 25 tiles fit in a
        // frame, and a governor that drew fewer would meet it dishonestly. A run
        // that sets `OPENROOM_RENDER_PIN` opts into measuring the governor itself.
        if live.is_none() {
            grid.pin_render_off();
        }
        // The echo warning's seed is the resolved toggle, not the raw
        // environment: an in-session settings flip (persisted, and applied to
        // the live flag) is what this meeting runs, and a settings choice
        // with no environment present is what the next launch runs. When AEC
        // is on, the environment's own canceller choice is kept (nlms stays
        // nlms); when it is off the meeting reads as the headset-only opt-out
        // the warning exists for.
        let aec_env = std::env::var("OPENROOM_AEC").ok();
        let aec_effective = self.aec_session_override.unwrap_or_else(|| {
            media::resolve_aec_enabled(aec_env.as_deref(), self.settings.aec3_enabled)
        });
        let aec_seed = if aec_effective {
            let choice = media::aec_choice(aec_env.as_deref());
            if choice.cancels_echo() {
                choice
            } else {
                media::AecChoice::Aec3
            }
        } else {
            media::AecChoice::HeadsetOnly
        };
        self.meeting = Some(Meeting {
            grid,
            fps,
            name: name.to_string(),
            live,
            mic: None,
            camera: None,
            stats: None,
            aec: aec_seed,
            render: Default::default(),
        });
        self.screen = Screen::Meeting;
        self.notice = None;
    }

    /// The media thread, when there is a credential to subscribe with.
    ///
    /// `None` for a budget probe or any other path to the screen without a seat:
    /// without a token there is no roster to read and nobody to offer to, so the
    /// grid stays synthetic. The token is read out with `expose` and re-wrapped
    /// because `Secret` is deliberately not `Clone`, and this is the sanctioned
    /// shape of that: the media thread is the one thing that will put it on the
    /// wire.
    fn start_media(&self, cam_on: bool, mic_on: bool) -> Option<Live> {
        let JoinPhase::Seated(seat) = &self.phase else {
            return None;
        };
        // The settings toggles seed the handle's shared atomics at their
        // resolved values (environment over persisted choice, per key): the
        // wrappers and the screen encoder read those atomics from here on,
        // and the settings overlay writes them in session.
        let aec = self.aec_session_override.unwrap_or_else(|| {
            media::resolve_aec_enabled(
                std::env::var("OPENROOM_AEC").ok().as_deref(),
                self.settings.aec3_enabled,
            )
        });
        let ns = self.ns_session_override.unwrap_or_else(|| {
            media::resolve_ns_enabled(
                std::env::var("OPENROOM_NS").ok().as_deref(),
                self.settings.rnnoise_enabled,
            )
        });
        let hw = crate::settings::hw_policy_atomic(self.hw_session_override.unwrap_or_else(|| {
            crate::settings::resolve_hw_choice(
                std::env::var("OPENROOM_HW_VIDEO").ok().as_deref(),
                self.settings.hw_video_policy,
            )
        }));
        let handle = media::Handle::start_with_policies(
            media::Start {
                base: self.server.clone(),
                room: seat.room_id.clone(),
                me: seat.participant_id.clone(),
                token: Secret::new(seat.token.expose()),
                // The name and passcode ride along so a Tier-2 rebuild can
                // re-join after the server forgets this seat; the passcode
                // source follows the role that minted the credential.
                display_name: seat.display_name.clone(),
                passcode: match seat.role {
                    Role::Host => self.form.passcode.clone(),
                    Role::CoHost | Role::Guest => self.prejoin.passcode.clone(),
                },
                cam: cam_on,
                // The lobby's answers, carried in: the meeting opens the devices
                // the user picked there and starts muted if they chose so, so the
                // handoff continues the lobby rather than resetting it.
                initial_mic_muted: !mic_on,
                mic_device: self.mic_device.clone(),
                speaker_device: self.speaker_device.clone(),
                camera_device: self.camera_device.clone(),
                camera_source_override: None,
                publish_override: None,
            },
            0,
            aec,
            ns,
            hw,
        );
        let frames = handle.frames();
        // Let an abrupt exit (Ctrl-C) stop this thread and wait, bounded, for the
        // camera to close — the SIGINT arm of F8. A clean leave clears it below.
        crate::signal::register(&handle);
        Some(Live::new(handle, frames))
    }

    /// Leave the meeting and stop the frame clock. Dropping the ticker is what
    /// stops the thread; there is no "stop" message to forget. The media thread
    /// is told first, so a leave does not wait for its next pump.
    fn leave_meeting(&mut self) -> Task<Message> {
        // A join reply still in flight (the breakout fallback is the one join
        // that can be outstanding while the meeting screen is up) must never
        // resurrect the meeting after this leave.
        bump_join_seq(self);
        if let Some(meeting) = &mut self.meeting {
            meeting.grid.close();
            if let Some(live) = &meeting.live {
                live.handle.send(media::Command::Stop);
            }
        }
        // The shared teardown: share state, presence, PTT, overlays, the
        // reconnect chip and the signal guard all belong to the meeting
        // just left. The grid was closed above and closes again inside
        // (idempotently) before the meeting is dropped.
        teardown_meeting_state(self, true);
        self.meeting = None;
        // A lobby preview could only still be up if the screen changed without a
        // stop; release its devices before the next meeting reaches for them.
        stop_lobby(self);
        // Restore the saved device picks for the next meeting: leaving
        // must not forget what the user chose, so the modal and the next
        // media thread reopen on the persisted selections.
        self.mic_device = selection_from_stored(self.settings.microphone.as_deref());
        self.speaker_device = selection_from_stored(self.settings.speaker.as_deref());
        self.camera_device = selection_from_stored(self.settings.camera.as_deref());
        self.screen = Screen::Welcome;
        self.phase = JoinPhase::Idle;
        self.notice = None;
        self.copy = None;
        // A Stage that took the window fullscreen must give it back, and the
        // window's capture exclusion goes with the share that set it.
        let capture = sync_capture_exclusion(self);
        Task::batch([restore_windowed(self), capture])
    }

    /// Re-check the deployment after a failed `GET /api/mode`.
    fn reload_mode(&mut self) {
        if let Some(handle) = &self.net {
            self.mode = ModeState::Loading;
            handle.send(net::Command::Mode);
        }
    }
}

/// Most unconfirmed offers kept. An offer the SFU refuses (rate limit, caps)
/// never comes back as a broadcast, so without a cap the list would grow for the
/// meeting's life; the oldest unconfirmed one is dropped instead.
const MAX_PENDING_OFFERS: usize = 16;

/// One file the user picked, on its way to the room: waiting for its hash,
/// then for its broadcast to come back with the room-wide file id.
#[derive(Clone, Debug)]
struct PendingOffer {
    /// The local source the user chose.
    path: PathBuf,
    /// The sanitized basename that travels on the wire.
    name: String,
    /// The MIME type guessed from the name (`""` when unknown).
    mime: String,
    /// Set once the worker has hashed it: what the returning broadcast must
    /// match to be recognised as this offer.
    size: Option<u64>,
    sha256: Option<[u8; 32]>,
}

/// The file-transfer half of a meeting: the catalog the UI renders, the
/// worker thread that does every blocking file operation, and the per-transfer
/// credit state machines from `openroom_client_core::files`.
///
/// The app is the only place the two ends meet: the worker holds no wire state,
/// and the core machines hold no disk state. A received chunk is accepted by
/// the [`IncomingTransfer`] (order, size and digest) and then handed to the
/// worker to write; a served chunk is read by the worker and then encoded and
/// queued for the `or-files` channel by the app.
pub struct FilesState {
    /// Every offer the room advertised, in file-id order (the drawer's list).
    pub catalog: FileCatalog,
    /// The `zr-files` worker thread.
    pub worker: files_worker::Handle,
    /// Running uploads, keyed by the receiver's transfer id.
    pub outgoing: HashMap<u64, OutgoingTransfer>,
    /// Running downloads, keyed by this client's transfer id.
    pub incoming: HashMap<u64, IncomingTransfer>,
    /// Running uploads (the SFU's 3-per-sender cap is what this count is for).
    pub uploads_active: usize,
    /// Running downloads (the SFU's 3-per-receiver cap).
    pub downloads_active: usize,
    /// The next per-peer offer sequence.
    pub offer_seq: u32,
    /// Next transfer id to hand out; zero is skipped so it is never valid.
    next_transfer_id: u64,
    /// Offers picked and sent but not yet echoed as a broadcast.
    pending_offers: Vec<PendingOffer>,
    /// The local source behind each of this client's offers, keyed by file
    /// id: what an upload serves from.
    upload_paths: HashMap<u64, PathBuf>,
    /// When each running transfer opened, for the completion log's elapsed.
    started_ms: HashMap<u64, u64>,
    /// Last files-domain resync, for the shared 2 s rate limit.
    last_resync_ms: Option<u64>,
    /// The one-line reason a file action was refused or an offer settled
    /// oddly (a Download press before the files channel is open, say), shown
    /// in the drawer until the next action clears it. Localised when set.
    pub notice: Option<String>,
}

impl FilesState {
    /// The state a meeting starts with: an empty catalog and a running worker.
    fn start() -> Self {
        Self::with_worker(files_worker::Handle::start())
    }

    /// A test model's state: no worker thread, so nothing touches the disk.
    #[cfg(test)]
    fn for_tests() -> Self {
        Self::with_worker(files_worker::Handle::detached())
    }

    fn with_worker(worker: files_worker::Handle) -> Self {
        Self {
            catalog: FileCatalog::new(),
            worker,
            outgoing: HashMap::new(),
            incoming: HashMap::new(),
            uploads_active: 0,
            downloads_active: 0,
            offer_seq: 0,
            next_transfer_id: 0,
            pending_offers: Vec::new(),
            upload_paths: HashMap::new(),
            started_ms: HashMap::new(),
            last_resync_ms: None,
            notice: None,
        }
    }

    /// The next transfer id, skipping zero (the wire's "no transfer" value).
    fn next_transfer_id(&mut self) -> u64 {
        self.next_transfer_id = self.next_transfer_id.wrapping_add(1);
        if self.next_transfer_id == 0 {
            self.next_transfer_id = 1;
        }
        self.next_transfer_id
    }

    /// Re-derive the two active counts from the maps, so the drawer's numbers
    /// and the cap checks can never disagree with what is actually running.
    fn sync_counts(&mut self) {
        self.uploads_active = self.outgoing.len();
        self.downloads_active = self.incoming.len();
    }

    /// End the meeting's file state: cancel every running transfer in the
    /// worker, forget the catalog and the pending offers. The worker itself
    /// survives for the next meeting.
    pub(crate) fn reset(&mut self) {
        for transfer_id in self.outgoing.keys().copied().collect::<Vec<_>>() {
            self.worker
                .send(files_worker::Command::CancelUpload { transfer_id });
        }
        for transfer_id in self.incoming.keys().copied().collect::<Vec<_>>() {
            self.worker
                .send(files_worker::Command::CancelDownload { transfer_id });
        }
        self.catalog = FileCatalog::new();
        self.outgoing.clear();
        self.incoming.clear();
        self.pending_offers.clear();
        self.upload_paths.clear();
        self.started_ms.clear();
        self.last_resync_ms = None;
        self.notice = None;
        self.sync_counts();
    }
}

impl Drop for FilesState {
    fn drop(&mut self) {
        // The worker thread outlives every meeting, so the app's file state
        // dropping (at process exit, or a test model) is what ends it: the
        // shutdown command lets it delete any running download's part file
        // before it exits, rather than relying on the thread's own teardown.
        self.worker.send(files_worker::Command::Shutdown);
    }
}

/// The device selection a stored settings id names: a present, non-empty
/// id is that device; anything else (no pick saved, or a blank one) follows
/// the OS default. The folder of the app's device fields, so the settings
/// file's ids and the modal's picks are the same DeviceSelection values.
fn selection_from_stored(id: Option<&str>) -> DeviceSelection {
    match id {
        Some(id) if !id.is_empty() => DeviceSelection::Specific(DeviceId::new(id.to_string())),
        _ => DeviceSelection::Default,
    }
}

/// Advance the join sequence, invalidating every reply still in flight.
/// Called when a request is sent (the reply is stamped with the new
/// value) and whenever the user abandons a join (PrejoinBack, Esc,
/// ShareDone), so a late answer can never yank the user out of the
/// screen they moved to.
pub(crate) fn bump_join_seq(app: &mut App) {
    app.join_seq = app.join_seq.wrapping_add(1);
    if app.join_seq == 0 {
        app.join_seq = 1;
    }
}

/// Take the next share-start id and mark it in flight. Ids are the
/// identity of one start attempt: the SelfMaximized, foreground and
/// affinity replies of a start all carry its id, and only the id that
/// is current is honoured.
fn allocate_share_start(app: &mut App) -> u64 {
    app.share_start_id = app.share_start_id.wrapping_add(1);
    if app.share_start_id == 0 {
        app.share_start_id = 1;
    }
    app.active_share_start_id = Some(app.share_start_id);
    app.share_start_id
}

/// End any in-flight share start: clear the active id and bump the
/// counter past it, so a late chain reply carrying the old id can never
/// match a future start either.
pub(crate) fn invalidate_share_start(app: &mut App) {
    app.active_share_start_id = None;
    app.share_start_id = app.share_start_id.wrapping_add(1);
    if app.share_start_id == 0 {
        app.share_start_id = 1;
    }
}

/// Whether a chain reply's id is the start currently in flight.
fn share_start_is_current(app: &App, id: u64) -> bool {
    app.active_share_start_id == Some(id)
}

/// The one meeting-teardown state reset, shared by leave_meeting,
/// Event::Removed, Event::Failed and Event::Ended. It resets state only;
/// each call site keeps its own screen, phase and notice afterwards.
/// `close_grid` is true exactly where the call site drops the meeting
/// (leave, removed): the grid's frame clock and frames go with it. On
/// the failure/end paths the meeting stays on screen over the synthetic
/// grid, so its ticker and frames must survive — closing them there
/// would leave the retained grid with no frames to tick.
pub(crate) fn teardown_meeting_state(app: &mut App, close_grid: bool) {
    if close_grid && let Some(meeting) = &mut app.meeting {
        meeting.grid.close();
    }
    app.ptt_active = false;
    app.ptt_restore = None;
    app.mic_level = 0.0;
    app.settings_open = false;
    close_share_picker(app);
    crate::signal::clear();
    app.headphones_ack = false;
    app.screen_share = None;
    app.share_audio = None;
    app.share_audio_enabled = false;
    invalidate_share_start(app);
    app.share_capture_intent = false;
    app.pending_capture_target = None;
    app.devices_open = false;
    app.device_notice = None;
    app.net_quality = NetQuality::Good;
    app.net_rtt_ms = None;
    app.net_loss_pct = None;
    app.reconnect_attempt = None;
    app.reconnect_failed = false;
    app.net_jitter_p95_ms = 0.0;
    clear_presence(app);
    app.breakout = crate::breakout_ui::BreakoutUi::default();
    app.panel = None;
}

/// The task that gives the window back from fullscreen, clearing the app's
/// record of the mode. Every path that drops a [`Live`](crate::screens::Live) —
/// a leave, a media failure, a session end — must run it: otherwise the next
/// meeting's Stage reads a windowed state while the OS window is still
/// fullscreen, and its button lies. A no-op when the window is already windowed.
fn restore_windowed(app: &mut App) -> Task<Message> {
    // The HUD's idle and hover state belong to the fullscreen mode: leaving it
    // must not leave the next fullscreen entry hidden or stuck hovered (the
    // removed MouseArea never sends its exit).
    app.stage_hud.reset();
    if std::mem::take(&mut app.window_fullscreen) {
        iced::window::latest()
            .and_then(|id| iced::window::set_mode::<Message>(id, iced::window::Mode::Windowed))
    } else {
        Task::none()
    }
}

/// The exclusion a share in state `intent` wants: excluded only while a
/// share capture is wanted and the `OPENROOM_SHARE_EXCLUDE_SELF` gate allows it.
/// Pure so the gate matrix is pinned without a window.
fn capture_exclusion_want(intent: bool, enabled: bool) -> bool {
    intent && enabled
}

/// Keep this window's capture exclusion in step with the local share: excluded
/// while a share runs, plain otherwise. A no-op unless the wanted state differs
/// from the one the last task asked for, so a stream of `Screen` reports issues
/// at most one window round-trip per transition. `capture_excluded` is set
/// optimistically before the task is issued, so a running share never flashes
/// the fallback card while the window thread answers;
/// [`Message::CaptureExcluded`] refines it if the platform refused the call.
/// With the gate off the wanted state is forced to `false` (the window is
/// never excluded), and the one `WDA_NONE` task a share start would
/// otherwise issue is still sent once per session.
fn sync_capture_exclusion(app: &mut App) -> Task<Message> {
    sync_capture_exclusion_gate(app, crate::affinity::share_exclude_self_enabled())
}

/// [`sync_capture_exclusion`] under an explicit gate value, so the gate-off
/// arm is tested without mutating the process environment.
fn sync_capture_exclusion_gate(app: &mut App, enabled: bool) -> Task<Message> {
    sync_capture_exclusion_gate_inner(app, enabled).unwrap_or_else(Task::none)
}

/// The gate's work, as an Option: Some(task) when a window round-trip was
/// issued, None when the wanted state was already the applied one and no
/// task was sent. begin_capture needs the distinction: a share start whose
/// sync comes back None has its exclusion already in force, and must
/// dispatch SetScreen at once instead of waiting forever on a
/// CaptureExcluded reply that will never arrive.
fn sync_capture_exclusion_gate_inner(app: &mut App, enabled: bool) -> Option<Task<Message>> {
    // The want follows the capture intent (set at BeginCapture, before the
    // capture opens), not the media thread's last reply: a claiming reply
    // between the SetScreen command and the first frame must not flicker
    // the exclusion off and on. Logging happens only in affinity::apply,
    // after the platform call and its readback.
    let intent = app.share_capture_intent;
    if !intent {
        // No share wanted: the next session gets a fresh refusal retry and
        // a fresh gate-off one-shot.
        app.capture_exclusion_retried = false;
        app.capture_exclusion_none_sent = false;
    }
    let want = capture_exclusion_want(intent, enabled);
    // Replies carry the in-flight start id (or, with none in flight, the
    // last issued id, which no current-start check will match).
    let msg_id = app.active_share_start_id.unwrap_or(app.share_start_id);
    if app.capture_exclusion_attempted == Some(want) {
        if !enabled && intent && !app.capture_exclusion_none_sent {
            app.capture_exclusion_none_sent = true;
            app.capture_excluded = false;
            return Some(
                crate::affinity::task(false)
                    .map(move |applied| Message::CaptureExcluded(msg_id, applied)),
            );
        }
        return None;
    }
    app.capture_exclusion_attempted = Some(want);
    app.capture_excluded = want;
    Some(crate::affinity::task(want).map(move |applied| Message::CaptureExcluded(msg_id, applied)))
}

/// Every interaction the app understands. A screen returns one of these; it
/// never mutates the model itself.
#[derive(Clone, Debug)]
pub enum Message {
    /// An answer from the signalling worker.
    Net(net::Event),
    /// An event from the meeting's media thread.
    Media(media::Event),
    /// An event from the file-transfer worker thread: a hash finished, a
    /// chunk was read, a download progressed or ended.
    FilesWorker(files_worker::Event),
    /// An event from the pre-join lobby's local-only preview thread.
    Lobby(lobby::Event),
    /// One frame-clock tick from the grid's ticker.
    Tick,
    /// A presented frame, for the budget probe.
    Presented(Instant),
    /// A key event, for the navigation shortcuts (Esc, Tab) and push-to-talk.
    Key(keyboard::Event),
    /// A window focus change. Losing focus ends push-to-talk: the key-up that
    /// would end it is delivered to whatever window took focus, not to this one.
    WindowFocused(bool),
    /// A pointer move while a dock or annotation-bar drag is in flight, in
    /// window space. Subscribed only while a drag is live, so an ordinary
    /// pointer move costs nothing.
    GlobalDrag(iced::Point),
    /// The left button came up: end any drag.
    GlobalDragEnd,
    /// The drag was abandoned (window lost focus): end it where it is.
    GlobalDragCancel,

    ToggleLanguage,
    ToggleTheme,
    DismissError,
    /// The notice's countdown elapsed: dismiss it.
    NoticeExpired,
    /// The pointer entered (`true`) or left (`false`) the notice, pausing or
    /// restarting its countdown.
    NoticeHover(bool),

    WelcomeName(String),
    WelcomeRoom(String),
    WelcomePasscode(String),
    WelcomeJoinRoom(String),
    WelcomeJoinPasscode(String),
    WelcomeRandom,
    WelcomeCreate,
    WelcomeJoin,

    ShareCopy(CopyKind),
    CopyExpired,
    ShareEnter,
    ShareDone,

    PrejoinMic(bool),
    PrejoinCam(bool),
    PrejoinJoin,
    PrejoinBack,
    /// The lobby's speaker test: play a short local tone on the picked speaker.
    TestSpeaker,

    LeaveMeeting,
    /// The dock's microphone control.
    ToggleMic,
    /// The dock's camera control: turn the meeting's camera on (opening a
    /// device) or off (releasing it). The media thread's supervisor does the
    /// opening and closing; this only flips the switch.
    ToggleCam,
    /// The camera-recovery row's Retry: re-assert the camera on so the
    /// supervisor starts a fresh attempt budget at once. It is deliberately not
    /// [`ToggleCam`](Self::ToggleCam): a camera in `Lost`/`Retrying` is already
    /// `is_on()`, so the toggle would compute `false` and release the device
    /// instead of retrying it.
    RetryCam,
    /// The failed-reconnect banner's Retry (W2-L16): ask the media thread
    /// to spend a fresh reconnect attempt now. The meeting stays up either
    /// way; a press with no live handle is a no-op.
    RetryReconnect,
    /// The dock's dismissal of the share status line, the way a notice's
    /// close works: the sentence clears without waiting for the next report.
    DismissShareError,
    /// The dock's Return-to-shared-tab action on a paused tab share: bring
    /// the shared tab back to the front in its browser window.
    ReturnToSharedTab,
    /// The return-to-shared-tab attempt finished (its outcome was logged on
    /// the worker thread); there is nothing for the model to change.
    TabReturnAttempted,
    /// Dismiss the meeting's moderation-refusal line: the sentence clears so a
    /// later refusal is a fresh statement, not the same stale one.
    DismissModeration,
    /// The dock's screen-share control: claim the room's presenter slot and
    /// start capturing, or give the slot back and stop. The media thread owns
    /// the claim, the capture and the frames; this only flips the switch. While
    /// idle it opens the target picker rather than auto-starting a display.
    ToggleShare,
    /// The Share Picker's system-audio checkbox: record the preference. It
    /// reaches the media thread when a share starts, not here.
    SetShareAudio(bool),
    /// The active-share cue: flip the system-audio preference and tell the
    /// running share at once.
    ToggleShareAudio,
    /// The picker chose a target: select it, close the picker and start sharing
    /// it. Ignored when the picker is not open.
    StartShare(CaptureTarget),
    /// The picker's Cancel: close it without starting anything.
    CloseSharePicker,
    /// The picker's Refresh: re-enumerate the displays and windows, keeping the
    /// current choice when it still exists.
    RefreshShareTargets,
    /// A background browser-tab scan finished: replace the picker's tab
    /// rows and clear its loading line.
    ShareTabsReady(u64, Vec<BrowserTabInfo>),
    /// This window's maximized state, queried before a window/tab share
    /// starts: the reply the restore chain branches on.
    SelfMaximized(u64, bool),
    /// The restore and foreground chain finished: begin the capture on
    /// this target now. The optional outcome is a browser tab's activation
    /// verdict (the method that worked, or the error), logged on the reply.
    BeginCapture(u64, CaptureTarget, Option<Result<&'static str, String>>),
    /// The meeting header's device control: open the modal (re-enumerating the
    /// machine's microphones, speakers and cameras) or close it.
    ToggleDevices,
    /// The device modal's Close: hide it without changing any device.
    CloseDevices,
    /// The device modal's Refresh: re-enumerate and answer with `Devices`.
    RefreshDevices,
    /// The device modal chose a microphone, speaker or camera. The media thread
    /// performs the switch; a pick that cannot be opened falls back with a notice.
    PickMic(DeviceSelection),
    PickSpeaker(DeviceSelection),
    PickCamera(DeviceSelection),
    /// The settings overlay's control (pre-join card and meeting header):
    /// open it, or close it when it is already up. One overlay at a time,
    /// like the device modal beside it.
    ToggleSettings,
    /// The settings overlay's Close.
    CloseSettings,
    /// The settings overlay's AEC checkbox: apply the toggle to the live
    /// send path at once (when a meeting is up), remember it in the
    /// persisted settings, and re-seed the meeting's echo warning.
    SetAec(bool),
    /// The settings overlay's NS checkbox, applied the same way.
    SetNs(bool),
    /// The settings overlay's hardware-encode radio (Auto / GPU / CPU):
    /// applied to the live screen encoder through the shared policy atomic
    /// and persisted for the next launch, where the environment re-wins.
    SetHwEncode(HwEncodeChoice),
    /// The participant confirmed they are on headphones, hiding the echo warning
    /// for the rest of this meeting (ADR-0030's echo-off arm, made visible rather
    /// than assumed; it stands only under the `OPENROOM_AEC=off` opt-out).
    AckHeadphones,
    /// The Stage's own controls: the fit, the 1:1 pan, and fullscreen.
    Stage(meeting::StageMsg),
    /// The gallery pager turned by this many pages: the Prev/Next buttons
    /// under the camera grid, and PageUp/PageDown in the grid.
    GalleryPageDelta(i32),
    /// The meeting header's opt-in for the measurement lines.
    ToggleStats,
    /// The result of applying (or clearing) this window's capture exclusion
    /// ([`crate::affinity`]). `false` means the platform refused it, so the
    /// Stage shows a static card instead of a live preview that would mirror
    /// the captured display into itself.
    CaptureExcluded(u64, bool),
    /// Open the in-meeting side drawer on a tab, or close it when that tab is
    /// already showing (the dock toggle's own two-state press). Opening Chat
    /// clears its unread count.
    TogglePanel(PanelTab),
    /// Close the side drawer.
    ClosePanel,
    /// A host/co-host moderation action: a room-wide switch (lock, share
    /// policy) or a per-participant one (mute, release, remove, host transfer,
    /// co-host), or stopping another participant's share.
    Moderate(net::ModAction),
    /// A moderator armed a participant for removal; the roster row shows the
    /// confirmation until it is confirmed or cancelled.
    ArmRemove(String),
    /// The removal confirmation was dismissed.
    CancelRemove,
    /// The dock's raise/lower hand control. Optimistic: the flag flips here and
    /// the room's `hand_raised` frame is the truth that follows.
    ToggleHand,
    /// The dock's Reactions control: open the picker, or close it when it is
    /// already up. One overlay at a time, like the share picker.
    ToggleReactions,
    /// The picker chose a gesture (or its digit shortcut fired): send it.
    /// Auto-closes the picker; the SFU's broadcast drives every overlay.
    SendReaction(ReactionKind),
    /// One reaction-clock tick: prune expired badges and drop the ticker
    /// when the overlay empties.
    ReactionTick,
    /// A whiteboard interaction from the sheet/tablet: a canvas pointer
    /// event, a toolbar or filmstrip press, or the inline text field.
    Whiteboard(WbMsg),
    /// One whiteboard-clock tick: prune expired live strokes/lasers and
    /// drop the whiteboard ticker when the overlay empties.
    WhiteboardTick,
    /// A screen-annotation interaction from the viewer canvas or its
    /// toolbar (see `crate::whiteboard::AnnMsg`).
    Ann(AnnMsg),
    /// An interaction with the always-on pen dock or its local ink layer
    /// (see `crate::pen::PenMsg`).
    Pen(PenMsg),
    /// The chat composer's text changed.
    ChatInput(String),
    /// Send the composer's text to the room, trimming first; empty is ignored.
    ChatSubmit,
    /// The Attach control in the chat composer: open the native picker and
    /// offer the file it returns.
    FilePick,
    /// A file dragged onto the window: offer it.
    FilesDropped(PathBuf),
    /// The Download control on an offered file.
    FileDownload(u64),
    /// The Cancel control on a running download.
    FileCancel(u64),
    /// The Withdraw control on this client's own offer.
    FileWithdraw(u64),
    /// Reveal a completed download in the OS file manager (never run it).
    FileShowInFolder(PathBuf),
    /// The window asked to close. Handled here (rather than by iced's default
    /// immediate exit) so leaving — and the bounded camera shutdown on the way
    /// out — runs first; see `main.rs` and F8.
    CloseRequested,
    /// The breakout-rooms UI: the dock control, the host manager, the member
    /// HUD and the transition barrier's timer (see [`crate::breakout_ui`]).
    Breakout(crate::breakout_ui::BreakoutMsg),
}

/// The Stage slot and the generation of the picture it currently shows, if any.
///
/// The buffer's `u64` advances on every published picture and is stored beside
/// it, so a value that has not changed is the same picture still on screen. A
/// probe sample is only taken when this changes; a still share therefore adds no
/// gaps and cannot look smooth by standing still. The slot is returned with the
/// generation because a presenter change switches it: the probe must rebase
/// there, not bill the switch as a gap between two incomparable slots.
fn screen_generation(meeting: &Meeting) -> Option<(usize, u64)> {
    let slot = meeting.stage_slot()?;
    let live = meeting.live.as_ref()?;
    let frames = live.frames.lock().ok()?;
    frames
        .get(slot)
        .and_then(|cell| cell.as_ref())
        .map(|(generation, _)| (slot, *generation))
}

/// What the present tick hands [`Probe::frame_seen`](crate::probe::Probe::frame_seen):
/// the Stage's slot and picture generation, or `None` when there is no meeting
/// (or no picture). `None` is not "no sample" — the probe clears its baseline on
/// it, so leaving a meeting or a share stopping never bills the absence as one
/// enormous stall on the first picture after the return.
fn stage_picture(meeting: Option<&Meeting>) -> Option<(usize, u64)> {
    meeting.and_then(screen_generation)
}

/// The level the dock's meter shows on a tick: the capture level sampled from
/// the lock-free slot, but only while the media thread reports the microphone as
/// sending.
///
/// The slot can still hold the last live block for the span of a muting pass —
/// the capture tap writes it before the send loop's mute gate zeroes it — so a
/// truthful meter refuses a level it cannot back. It applies the same rule the
/// dock uses to decide whether to draw a microphone control at all: no reply, no
/// control, no level; and a mute, no level. `0.0` when no meeting is live.
fn dock_mic_level(meeting: Option<&Meeting>) -> f32 {
    let Some(meeting) = meeting else {
        return 0.0;
    };
    if !meeting.mic.is_some_and(|mic| mic.sending) {
        return 0.0;
    }
    meeting
        .live
        .as_ref()
        .map_or(0.0, |live| media::read_mic_level(&live.mic))
}

pub fn update(app: &mut App, message: Message) -> Task<Message> {
    // A room switch in flight owns the meeting: the old room's dock actions
    // (mic, share, chat, files, stage) would address a session that is
    // already draining. Leave and the window close stay live.
    if crate::breakout_ui::blocks_controls(app, &message) {
        return Task::none();
    }
    match message {
        Message::Net(event) => on_net(app, event),
        Message::Media(event) => return on_media(app, event),
        Message::FilesWorker(event) => return on_files_worker(app, event),
        Message::Lobby(event) => on_lobby(app, event),
        Message::Breakout(msg) => return crate::breakout_ui::on_msg(app, msg),
        Message::Tick => {
            // The dock's meter is a display, not a signal: sample the capture
            // level once per frame-clock tick. `dock_mic_level` refuses a level
            // the microphone is not sending, closing the mid-pass window the
            // capture tap leaves open. On the pre-join screen there is no
            // meeting, so the lobby preview's own slot is the meter.
            app.mic_level = if let Some(meeting) = &app.meeting {
                dock_mic_level(Some(meeting))
            } else if let Some(lobby) = &app.lobby {
                media::read_mic_level(&lobby.mic_level())
            } else {
                0.0
            };
            if let Some(probe) = &app.probe {
                probe.ticked();
            }
            let mut render = None;
            if let Some(meeting) = &mut app.meeting {
                // Measure this tick's frame cost and, once per interval, step the
                // render governor; then apply its decision to the tiles.
                meeting.sample_render();
                // The grid's synthetic frames are the picture only with no
                // session, or — before the subscriber layout arrives — in a
                // session with no self-view. Once a layout exists the decoded
                // frames are drawn instead, and a self-view draws the person, so
                // ticking the grid regenerates 25 frames per tick for nothing.
                // Measured on this host
                // (`.opencode/zr-cua-loop/step6c-all3-smooth/diag.md`):
                // the handler's own work drops from p50 0.66 ms to 0.10 ms a tick,
                // 0.034 of a core — small, but it is work nothing draws.
                if meeting.shows_grid_frames() {
                    meeting.grid.tick();
                }
                render = Some((meeting.grid.render_pressure(), meeting.grid.render_load()));
            }
            if let (Some(probe), Some((level, load))) = (&app.probe, render) {
                probe.render(level, load);
            }
            // Feed the probe the Stage's current picture generation. The 60 Hz
            // tick is the present clock, so a gap between successive generations
            // is exactly the stall the operator saw — measured on frames that
            // actually arrived, not on the UI's redraw cadence. `None` is passed
            // when there is no meeting at all, so leaving one clears the gap
            // baseline instead of billing the whole absence as a stall on the
            // first picture after a rejoin.
            if let Some(probe) = &app.probe {
                probe.frame_seen(stage_picture(app.meeting.as_ref()));
            }
            // This housekeeping tick is itself a redraw (iced redraws after
            // every non-empty message batch), so record the pictures it shows
            // as the presented baseline: a picture that reached the buffer
            // since the last nudge/tick is on screen now, and advancing the
            // baseline keeps `should_redraw_video` false so no per-vsync pump
            // is armed on its account. (Probe and fullscreen runs keep
            // `frames()` armed through their own terms; `Presented` updates
            // the baseline there too.)
            record_video_presented(app);
            // Opportunistic reaction pruning: the gated reaction ticker is
            // the compliance clock, but a frame tick that lands first must
            // not leave an expired badge drawn either.
            prune_reactions(app);
            // Keep the annotation canvas's picture aspect current as Stage
            // frames arrive; a no-op outside an active annotation layer.
            if app.ann.active {
                refresh_ann_aspect(app);
            }
            // The file transfers' stall check rides the same ticker: 15 s of
            // silence mid-transfer, 120 s once fully transferred (waiting for
            // the completion handshake or the worker's fsync+rename). Past its
            // deadline a transfer is aborted and its part file cancelled,
            // rather than left running forever.
            files_tick(app, reaction_now_ms());
            // Breakout toast expiry and a barrier tick that the jitter Delay
            // may have missed; a no-op outside a session.
            crate::breakout_ui::on_tick(app);
            // The fullscreen Stage HUD's idle clock: the bar hides itself
            // after STAGE_HUD_IDLE without a pointer move, but stays awake
            // while drawing/text-editing/dragging or while hovered.
            if app.window_fullscreen {
                let held = stage_hud_held(app);
                app.stage_hud.tick(held);
            }
        }
        Message::Presented(at) => {
            if let Some(probe) = &app.probe {
                probe.presented(at);
            }
            // A presented frame shows the current pictures: record them as the
            // baseline. In ordinary windowed meetings `frames()` is not armed
            // for motion (the media `VideoFrame` nudge drives redraws), so
            // this path serves the probe and fullscreen pumps.
            record_video_presented(app);
        }
        Message::Key(event) => return on_key(app, event),
        Message::WindowFocused(focused) => {
            // Losing focus ends push-to-talk: the key-up that would end it is
            // delivered to whatever window took focus, not to us. A drag in
            // flight is abandoned for the same reason: its release lands in
            // the other window, so waiting for it would stick the dock or the
            // annotation bar to the pointer.
            if !focused {
                end_global_drag(app);
                // A pen stroke's button-up lands in the other window too:
                // abandon it and reset the canvas's down flag so refocus hover
                // does not keep drawing/erasing/lasing without a press.
                app.pen.cancel_pointer();
                return on_ptt_release(app);
            }
        }
        Message::GlobalDrag(at) => {
            if app.pen.drag.is_some() {
                app.pen.drag_to(at);
            }
            if app.ann_drag.is_some() {
                meeting::ann_bar_drag_to(app, at);
            }
        }
        Message::GlobalDragEnd | Message::GlobalDragCancel => end_global_drag(app),

        Message::ToggleLanguage => app.lang = app.lang.toggle(),
        Message::ToggleTheme => app.dark = !app.dark,
        Message::DismissError => {
            app.notice = None;
            app.notice_delay = None;
            if matches!(app.mode, ModeState::Failed) {
                app.reload_mode();
            }
        }
        Message::NoticeExpired => {
            // An expiry can be queued before the hover that pauses it lands:
            // never dismiss a notice the pointer is holding open.
            if !app.notice_hovered {
                app.notice = None;
            }
            app.notice_delay = None;
        }
        Message::NoticeHover(hovered) => {
            app.notice_hovered = hovered;
            app.arm_notice();
        }

        Message::WelcomeName(value) => app.form.name = value,
        Message::WelcomeRoom(value) => app.form.room = value,
        Message::WelcomePasscode(value) => app.form.passcode = value,
        Message::WelcomeJoinRoom(value) => app.form.join_room = value,
        Message::WelcomeJoinPasscode(value) => app.form.join_passcode = value,
        Message::WelcomeRandom => app.form.room = welcome::random_room_id(),
        Message::WelcomeCreate => create(app),
        Message::WelcomeJoin => to_prejoin(app),

        Message::ShareCopy(kind) => return copy(app, kind),
        Message::CopyExpired => app.copy = None,
        Message::ShareEnter => {
            let name = app.form.name.trim().to_string();
            // A host who just created the room joins with the camera on, the
            // product's default; the pre-join toggle is the guest's path.
            app.enter_meeting(&name, true, true);
        }
        Message::ShareDone => {
            app.share = None;
            app.screen = Screen::Welcome;
            app.phase = JoinPhase::Idle;
            app.notice = None;
            app.copy = None;
            bump_join_seq(app);
        }

        Message::PrejoinMic(on) => {
            app.prejoin.mic = on;
            if let Some(lobby) = &app.lobby {
                lobby.send(lobby::Command::SetMicMuted(!on));
            }
        }
        Message::PrejoinCam(on) => {
            // A build with no camera source cannot back the toggle: coerce to
            // off so neither the model nor the preview claims the camera is on.
            let on = on && crate::camera::backend_available();
            app.prejoin.cam = on;
            if let Some(lobby) = &app.lobby {
                lobby.send(lobby::Command::SetCam(on));
            }
        }
        Message::PrejoinJoin => join_now(app),
        Message::PrejoinBack => {
            bump_join_seq(app);
            stop_lobby(app);
            app.screen = Screen::Welcome;
            app.notice = None;
            app.phase = JoinPhase::Idle;
        }
        Message::TestSpeaker => {
            app.lobby_speaker = None;
            if let Some(lobby) = &app.lobby {
                lobby.send(lobby::Command::TestSpeaker);
            } else if app.meeting.is_some() {
                // In a meeting there is no lobby preview thread to play it:
                // play on the picked speaker from a detached thread, exactly
                // as the lobby does off its loop. play_test_tone debounces
                // concurrent presses internally.
                let sel = app.speaker_device.clone();
                std::thread::spawn(move || {
                    if let Err(error) = crate::media::play_test_tone(&sel) {
                        tracing::warn!(device = ?sel, error = %error, "speaker test failed");
                    }
                });
            }
        }

        Message::LeaveMeeting => return app.leave_meeting(),
        Message::ToggleMic => toggle_mic(app),
        Message::ToggleCam => toggle_cam(app),
        Message::RetryCam => retry_cam(app),
        Message::RetryReconnect => retry_reconnect(app),
        Message::TogglePanel(tab) => {
            app.panel = if app.panel == Some(tab) {
                None
            } else {
                Some(tab)
            };
            // Opening Chat is reading the messages: the unread count is spent.
            if app.panel == Some(PanelTab::Chat) {
                app.chat_unread = 0;
            }
        }
        Message::ClosePanel => app.panel = None,
        Message::Moderate(action) => moderate(app, action),
        Message::ArmRemove(id) => app.remove_pending = Some(id),
        Message::CancelRemove => app.remove_pending = None,
        Message::ToggleHand => toggle_hand(app),
        Message::ToggleReactions => toggle_reactions(app),
        Message::SendReaction(kind) => send_reaction(app, kind),
        Message::ReactionTick => prune_reactions(app),
        Message::Whiteboard(msg) => return on_whiteboard_msg(app, msg),
        Message::WhiteboardTick => whiteboard_tick(app),
        Message::Ann(msg) => return on_ann_msg(app, msg),
        Message::Pen(msg) => return on_pen_msg(app, msg),
        Message::ChatInput(value) => app.chat_input = value,
        Message::ChatSubmit => submit_chat(app),
        Message::FilePick => {
            // No live meeting, no channel to offer on: do not even open the
            // modal picker (the drawer is only drawn in a live meeting, so
            // this is the defensive case).
            if media_handle(app).is_some()
                && let Some(path) = crate::file_dialog_win::pick_file(app.lang)
            {
                offer_file(app, path);
            }
        }
        Message::FilesDropped(path) => offer_file(app, path),
        Message::FileDownload(file_id) => file_download(app, file_id),
        Message::FileCancel(file_id) => file_cancel(app, file_id),
        Message::FileWithdraw(file_id) => file_withdraw(app, file_id),
        Message::FileShowInFolder(path) => {
            if let Err(error) = crate::file_dialog_win::reveal_in_folder(&path) {
                tracing::debug!(
                    path = %path.display(),
                    error = %error,
                    "cannot reveal a saved file in the file manager"
                );
            }
        }
        Message::ToggleShare => return toggle_share(app),
        Message::SetShareAudio(on) => app.share_audio_enabled = on,
        Message::ToggleShareAudio => return toggle_share_audio(app),
        Message::StartShare(target) => {
            // A chosen row only takes effect while the picker is open and the
            // meeting can back a share; a stale message lands harmlessly.
            if app.share_picker_open && share_can_start(app) {
                app.share_target = target;
                close_share_picker(app);
                return start_share(app);
            }
        }
        Message::CloseSharePicker => {
            close_share_picker(app);
        }
        Message::RefreshShareTargets => return refresh_share_targets(app),
        Message::ShareTabsReady(tabs_gen, tabs) => {
            if tabs_gen == app.share_tabs_gen {
                app.share_tabs = tabs;
                app.share_tabs_loading = false;
            }
        }
        Message::SelfMaximized(id, maximized) => return on_self_maximized(app, id, maximized),
        Message::BeginCapture(id, target, activation) => {
            return begin_capture(app, id, target, activation);
        }
        Message::ToggleDevices => toggle_devices(app),
        Message::CloseDevices => app.devices_open = false,
        Message::RefreshDevices => refresh_devices(app),
        Message::PickMic(sel) => pick_device(app, DeviceKind::Mic, sel),
        Message::PickSpeaker(sel) => pick_device(app, DeviceKind::Speaker, sel),
        Message::PickCamera(sel) => pick_device(app, DeviceKind::Camera, sel),
        Message::ToggleSettings => toggle_settings(app),
        Message::CloseSettings => app.settings_open = false,
        Message::SetAec(on) => set_aec(app, on),
        Message::SetNs(on) => set_ns(app, on),
        Message::SetHwEncode(choice) => set_hw_encode(app, choice),
        Message::DismissShareError => {
            if let Some(screen) = app.screen_share.as_mut() {
                screen.error = None;
                screen.target_closed = false;
                screen.tab_closed = false;
            }
        }
        Message::ReturnToSharedTab => return return_to_shared_tab_task(app),
        Message::TabReturnAttempted => return Task::none(),
        Message::DismissModeration => app.moderation_notice = None,
        Message::AckHeadphones => app.headphones_ack = true,
        Message::CaptureExcluded(id, applied) => {
            // A reply for a start that is no longer in flight (left,
            // stopped, or superseded) is dropped whole: it must neither
            // spend another start's pending capture nor flip its refusal
            // retry state.
            if share_start_is_current(app, id) {
                // Only a refusal matters: a success is already the optimistic state
                // `sync_capture_exclusion` set before it issued the task, and a
                // result that lands after the share stopped is harmless either way.
                // The refusal drops the applied flag. While the share still wants
                // exclusion it also clears `capture_exclusion_attempted` — once
                // per share session (`capture_exclusion_retried`) — so the next
                // media event re-issues the call a single time; a second refusal
                // leaves the attempt latched and the Stage keeps its static card.
                if !applied {
                    app.capture_excluded = false;
                    let want = capture_exclusion_want(
                        app.share_capture_intent,
                        crate::affinity::share_exclude_self_enabled(),
                    );
                    if want && !app.capture_exclusion_retried {
                        app.capture_exclusion_retried = true;
                        app.capture_exclusion_attempted = None;
                    }
                }
                // The affinity reply a share start was waiting on: the window
                // exclusion is applied (or refused) BEFORE the capture opens,
                // so the SetScreen command goes out only now, never before it.
                // A stop, leave or error between BeginCapture and this reply
                // clears the intent and the pending target, and the send is
                // dropped with them.
                if let Some(target) = app.pending_capture_target.take()
                    && app.share_capture_intent
                    && target == app.share_target
                    && share_can_start(app)
                    && let Some(handle) = media_handle(app)
                {
                    handle.send(media::Command::SetScreen { on: true, target });
                }
            }
        }

        Message::Stage(message) => return meeting::on_stage(app, message),
        Message::GalleryPageDelta(delta) => return meeting::on_gallery_page(app, delta),
        Message::ToggleStats => app.show_stats = !app.show_stats,
        // Leaving runs the same path the Leave button does; `stop_meeting` then
        // waits, bounded, for the media thread to close its camera before iced
        // takes the process down, so a window close does not outrun the device
        // (F8's window-close arm).
        Message::CloseRequested => {
            // Row50 s5-opus20 ended silently with no shutdown/panic trace,
            // so a graceful close and an abrupt end were indistinguishable
            // (`leave_meeting`, which logs nothing, shares this arm's exit
            // path). Log at entry, before any teardown, so the close is on
            // record even if a later step faults; behaviour is otherwise
            // unchanged.
            tracing::info!("window close requested; leaving meeting and exiting");
            crate::signal::stop_meeting();
            let _ = app.leave_meeting();
            return iced::exit();
        }
    }
    Task::none()
}

pub fn view(app: &App) -> Element<'_, Message> {
    let tokens: Tokens = theme::tokens(app.dark);
    match app.screen {
        Screen::Welcome => welcome::view(app, tokens),
        Screen::Share => share::view(app, tokens),
        Screen::Prejoin => prejoin::view(app, tokens),
        Screen::Meeting => meeting::view(app, tokens),
    }
}

/// One drawn gallery cell, by the identity that distinguishes it across
/// redraws.
///
/// A picture is its texture id and the generation of the frame in it — exactly
/// the pair the renderer compares to decide whether to upload again. A card is
/// a separate variant because it is a cell with no picture at all; the camera
/// slot and a hash of the label tell one card from another, so a camera
/// turning off (a picture becoming a card) and a renamed or swapped card both
/// read as a change without cloning a display name on the comparison path.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum VideoCell {
    Picture(u64, u64),
    Card { slot: usize, name_hash: u64 },
}

/// The visible video pictures as one comparable value.
///
/// This is what [`should_redraw_video`] diffs to decide whether the per-vsync
/// `frames()` subscription is wanted: everything the meeting paints from a
/// picture buffer — every gallery cell (built by [`Meeting::video_frame_key`]
/// without allocating names: each picture by its [`crate::tile::Tile::id`] and
/// [`crate::tile::Tile::generation`], each placeholder by camera slot + label
/// hash), the two local preview slots (the camera self-view and a local
/// share's Stage), the Stage's slot and generation, and the shared frame
/// generation the media thread bumps on every published picture and buffer
/// purge. The derived equality is the whole comparison; a still meeting
/// compares equal.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(crate) struct VideoFrameSet {
    /// One entry per gallery cell, in draw order.
    pub(crate) cells: Vec<VideoCell>,
    /// The Stage's slot and picture generation, when a presenter is on it.
    pub(crate) stage: Option<(usize, u64)>,
    /// The local self-view camera's newest generation, when it has one.
    pub(crate) camera_preview: Option<u64>,
    /// The local share's preview generation, when this client presents.
    pub(crate) screen_preview: Option<u64>,
    /// The shared frame-generation counter this key was read at.
    pub(crate) frame_gen: u64,
}

impl VideoFrameSet {
    /// Reset for a fresh fill, keeping the cell buffer's capacity so a
    /// steady-state key allocation-free after warm-up.
    pub(crate) fn clear(&mut self) {
        self.cells.clear();
        self.stage = None;
        self.camera_preview = None;
        self.screen_preview = None;
        self.frame_gen = 0;
    }

    pub(crate) fn push_picture(&mut self, id: u64, generation: u64) {
        self.cells.push(VideoCell::Picture(id, generation));
    }

    pub(crate) fn push_card(&mut self, slot: usize, name_hash: u64) {
        self.cells.push(VideoCell::Card { slot, name_hash });
    }
}

// Reused scratch buffer for the video key: [`should_redraw_video`] takes
// `&App`, and the presentation key is read once per message (the media
// thread's per-picture nudge, the 5 Hz housekeeping tick, `Presented` in
// probe/fullscreen runs), so reusing one thread-local buffer keeps steady
// state allocation-free as long as the meeting's cell count is stable.
thread_local! {
    static VIDEO_KEY_SCRATCH: std::cell::RefCell<VideoFrameSet> =
        std::cell::RefCell::new(VideoFrameSet::default());
}

/// Fill `out` with the meeting's visible video picture key. Pure over the
/// model, so a test can drive it without a window.
fn video_frame_key(app: &App, out: &mut VideoFrameSet) {
    out.clear();
    if let Some(meeting) = &app.meeting {
        meeting.video_frame_key(out);
    }
}

/// Gather the meeting's visible video pictures into a fresh value (tests and
/// cold paths; the hot path fills the thread-local scratch via
/// [`video_frame_key`]).
#[cfg(test)]
fn video_frame_set(app: &App) -> VideoFrameSet {
    let mut out = VideoFrameSet::default();
    video_frame_key(app, &mut out);
    out
}

/// Whether the meeting's visible video has moved since the last baseline.
///
/// The baseline is [`App::video_presented`], seeded on the first tick and
/// advanced whenever a redraw is requested for the new picture (the media
/// thread's [`media::Event::VideoFrame`] nudge, the housekeeping tick, or a
/// presented frame in probe/fullscreen runs); a meeting whose pictures have
/// not changed compares equal and wants no redraw. `None` — nothing recorded
/// yet — reads as "no change": there is nothing to diff against.
///
/// The comparison fills the thread-local scratch rather than calling
/// [`Meeting::tiles`], so it allocates nothing once the cell buffer is warm
/// and clones no participant names. Test/diagnostic key proxy only: ordinary
/// presentation is driven by the coalesced media `Event::VideoFrame` nudge,
/// never by arming the per-vsync `frames()` pump.
#[cfg(test)]
fn should_redraw_video(app: &App) -> bool {
    let Some(presented) = &app.video_presented else {
        return false;
    };
    VIDEO_KEY_SCRATCH.with(|cell| {
        let mut key = cell.borrow_mut();
        video_frame_key(app, &mut key);
        presented != &*key
    })
}

/// Record the current visible pictures as the presented baseline, reusing
/// the old baseline's cell buffer as the next scratch (no steady-state
/// allocation). Called whenever a message batch requests the redraw that
/// shows the picture: the media `VideoFrame` nudge, the housekeeping `Tick`,
/// and `Presented` for probe/fullscreen pumps.
fn record_video_presented(app: &mut App) {
    VIDEO_KEY_SCRATCH.with(|cell| {
        let mut key = cell.borrow_mut();
        video_frame_key(app, &mut key);
        match &mut app.video_presented {
            Some(presented) => std::mem::swap(presented, &mut *key),
            None => app.video_presented = Some(std::mem::take(&mut *key)),
        }
    });
}

/// The pure decision behind [`wants_frame_events`], split out so the probe and
/// fullscreen terms are unit-testable without a real `Probe`.
///
/// Video motion is deliberately NOT a term: the media loop's coalesced
/// `Event::VideoFrame` nudge (≤30 Hz) is itself the presentation message, and
/// each message already causes one redraw. Arming `window::frames()` on motion
/// re-created a 60 Hz per-vsync pump during any active share (the key's slot
/// generations change faster than the vsync baseline advances), defeating the
/// coalescer. `should_redraw_video` remains the test/diagnostic key proxy only.
fn wants_frame_events_terms(probe: bool, fullscreen_meeting: bool) -> bool {
    probe || fullscreen_meeting
}

/// Whether the app asks iced for an event after every presented frame.
///
/// iced redraws a window for the message a subscription emits —
/// `iced_winit` calls `request_redraw` after every non-empty message batch —
/// so rendering is message-driven: a live meeting's new pictures arrive as
/// the media thread's coalesced [`media::Event::VideoFrame`] nudge (one
/// message, and therefore one redraw, per new picture, at the arrival rate),
/// and its housekeeping runs on the coarse [`HOUSEKEEPING_FPS`] grid ticker.
/// No continuous per-vsync pump is needed for ordinary video motion, and a
/// still meeting asks for none.
///
/// `frames()` (which emits one `Message::Presented` per presented frame) is
/// asked for only when:
/// - a budget probe wants that stream to time presented frames
///   ([`Probe::wants_frame_events`]);
/// - the window is fullscreen inside a meeting: a single `Resized` redraw's
///   present may not compose on DX12 borderless fullscreen
///   (`.opencode/zr-cua-loop/phase2a2-dx12/diag-fullscreen-freeze.md`), so the
///   pump re-presents per vsync until it does; gated on `meeting.is_some()`
///   so the lobby never pumps.
///
/// Ordinary video motion does NOT ask for this pump: the coalesced media
/// `VideoFrame` nudge (≤30 Hz) presents each new picture, and the 5 Hz grid
/// ticker carries housekeeping. The old always-armed "live meeting has
/// publishers/presenter" term and the Sprint-1 motion-bridge term are both
/// gone; the bridge kept the 60 Hz pump armed whenever slot generations moved
/// faster than the vsync baseline.
pub fn wants_frame_events(app: &App) -> bool {
    wants_frame_events_terms(
        app.probe
            .as_ref()
            .is_some_and(|probe| probe.wants_frame_events()),
        app.window_fullscreen && app.meeting.is_some(),
    )
}

/// Whether the pre-join lobby's preview needs the per-vsync frame clock.
///
/// The preview is a picture and a meter with no event stream of its own: once
/// the camera reaches `Running` the lobby sends nothing more, so without a
/// frame clock the well would hold one stale frame and the bar would never
/// move. True exactly while a preview is up; the meeting's own clock is the
/// grid ticker, so the two never both apply ([`App::enter_meeting`] releases the
/// lobby before the grid is built).
pub fn wants_lobby_frame_clock(app: &App) -> bool {
    app.lobby.is_some()
}

/// End any dock or annotation-bar drag in flight: a release, a cancel, or a
/// window that lost focus (the release then lands in the other window).
fn end_global_drag(app: &mut App) {
    app.pen.drag_end();
    meeting::ann_bar_drag_end(&mut app.ann_drag);
}

pub fn subscription(app: &App) -> Subscription<Message> {
    let mut subs = Vec::new();

    if let Some(handle) = &app.net {
        subs.push(net::subscription(handle).map(Message::Net));
    }
    if let Some(live) = app.meeting.as_ref().and_then(|m| m.live.as_ref()) {
        subs.push(media::subscription(&live.handle).map(Message::Media));
    }
    // The file worker runs for the whole process: its answers (a hash, a served
    // chunk, a download's progress) arrive as their own messages.
    subs.push(files_worker::subscription(&app.files.worker).map(Message::FilesWorker));
    if let Some(lobby) = &app.lobby {
        subs.push(lobby::subscription(lobby).map(Message::Lobby));
    }
    if wants_lobby_frame_clock(app) {
        // One tick per vsync; the meeting's own clock is the grid ticker below.
        subs.push(iced::window::frames().map(|_| Message::Tick));
    }
    if let Some(meeting) = &app.meeting
        && let Some(ticker) = meeting.grid.ticker()
    {
        // The tick's timestamp is not needed: the grid counts its own frames,
        // and the probe reads the wall clock when a frame is presented.
        subs.push(ticker.subscription().map(|_| Message::Tick));
    }
    if let Some((_, delay)) = &app.copy {
        subs.push(delay.subscription().map(|_| Message::CopyExpired));
    }
    if let Some(delay) = &app.notice_delay {
        subs.push(delay.subscription().map(|_| Message::NoticeExpired));
    }
    if let Some(delay) = &app.breakout.jitter {
        // The anti-herd wait is a one-shot sleep, not a busy loop: the
        // barrier's connect is driven when this fires (and on the tick, if
        // it fires late).
        subs.push(
            delay
                .subscription()
                .map(|_| Message::Breakout(crate::breakout_ui::BreakoutMsg::JitterElapsed)),
        );
    }
    if let Some(ticker) = &app.reaction_ticker {
        subs.push(ticker.subscription().map(|_| Message::ReactionTick));
    }
    if let Some(ticker) = &app.wb.wb_ticker {
        subs.push(ticker.subscription().map(|_| Message::WhiteboardTick));
    }
    if wants_frame_events(app) {
        subs.push(iced::window::frames().map(Message::Presented));
    }
    // The keys the app handles: Esc, Tab, F for fullscreen, and Space for
    // push-to-talk. The subscription only sees keys no widget consumed, so a
    // focused text field's Space stays a space and never becomes a talk press.
    subs.push(iced::keyboard::listen().map(Message::Key));
    // A drag follows the pointer wherever it goes, including outside the grip
    // that started it: while one is live, the global pointer stream is the
    // only reliable move source. `listen_with` takes a fn pointer, so the
    // closure captures nothing.
    if app.pen.drag.is_some() || app.ann_drag.is_some() {
        subs.push(iced::event::listen_with(
            |event, _status, _window| match event {
                iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
                    Some(Message::GlobalDrag(position))
                }
                iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
                    iced::mouse::Button::Left,
                )) => Some(Message::GlobalDragEnd),
                iced::Event::Window(iced::window::Event::Unfocused) => {
                    Some(Message::GlobalDragCancel)
                }
                _ => None,
            },
        ));
    }
    // Focus is what ends a held push-to-talk when the key-up lands elsewhere.
    // `window::events` is the only place a blur is observable.
    subs.push(
        iced::window::events().filter_map(|(_id, event)| match event {
            iced::window::Event::Focused => Some(Message::WindowFocused(true)),
            iced::window::Event::Unfocused => Some(Message::WindowFocused(false)),
            // A file dragged onto the window: offered exactly as the Attach
            // picker would offer it. iced emits one event per dropped file.
            iced::window::Event::FileDropped(path) => Some(Message::FilesDropped(path)),
            _ => None,
        }),
    );
    // The window-close request, subscribed unconditionally: the app decides
    // whether leaving and the bounded camera shutdown run first (main.rs sets
    // `exit_on_close_request(false)` so this is where a close lands).
    subs.push(iced::window::close_requests().map(|_| Message::CloseRequested));

    Subscription::batch(subs)
}

// -- the update branches ------------------------------------------------------

fn on_net(app: &mut App, event: net::Event) {
    // A create/join reply stamped with a sequence that is no longer
    // current answers a request the user abandoned (back, Esc, done):
    // drop it whole, whatever it carries. A late Ok must not yank the
    // user out of Welcome or another room; a late Err must not force
    // the pre-join screen and clear the lobby.
    if let net::Event::Created(seq, _) | net::Event::Joined(seq, _) = &event
        && *seq != app.join_seq
    {
        return;
    }
    match event {
        net::Event::Mode(result) => match result {
            Ok(mode) => app.mode = ModeState::Ready(mode),
            Err(error) => {
                app.mode = ModeState::Failed;
                app.show_notice(notice_for_api(app.lang, &error));
            }
        },
        net::Event::Created(_, result) => match result {
            Ok(issued) => {
                let name = app.form.name.trim().to_string();
                app.phase = JoinPhase::Seated(seat(&issued, Role::Host, &name));
                let passcode = app.form.passcode.clone();
                app.open_share(&issued.room_id, &passcode, &name);
            }
            Err(error) => {
                app.phase = JoinPhase::Failed(net::describe(&error));
                app.show_notice(notice_for_api(app.lang, &error));
                app.screen = Screen::Welcome;
            }
        },
        net::Event::Joined(_, result) => {
            // A join sent by the breakout transition (the target room, or the
            // fallback to Main) is answered by the breakout module: it owns the
            // seat swap and the barrier's acknowledgement.
            if crate::breakout_ui::wants_join_reply(app) {
                crate::breakout_ui::on_join_reply(app, result);
                return;
            }
            match result {
                Ok(issued) => {
                    let name = app.form.name.trim().to_string();
                    app.phase = JoinPhase::Seated(seat(&issued, Role::Guest, &name));
                    let cam = app.prejoin.cam;
                    let mic = app.prejoin.mic;
                    app.enter_meeting(&name, cam, mic);
                }
                Err(error) => {
                    app.phase = JoinPhase::Failed(net::describe(&error));
                    app.show_notice(notice_for_api(app.lang, &error));
                    app.screen = Screen::Prejoin;
                }
            }
        }
        net::Event::Moderated(result) => {
            // A refusal is shown to the moderator on the meeting screen, with the
            // server's own reason; a success needs no UI here, because the room
            // fans the resulting state change back out through the roster, the
            // lock frame or the share state.
            if let Err(error) = result {
                app.moderation_notice = Some(moderation_refusal(app.lang, &error));
            }
        }
    }
}

/// The media thread's answers.
///
/// The dock's microphone control.
///
/// The media thread owns the policy; this sends the intended state and the
/// thread answers with [`media::Event::Mic`], so the label always shows what the
/// send path will actually do. A strict host mute disables the control — it is
/// not the participant's to press — and a meeting with no publisher has no
/// control to press.
fn toggle_mic(app: &mut App) {
    let Some(meeting) = &app.meeting else { return };
    let Some(live) = &meeting.live else { return };
    let Some(mic) = meeting.mic else { return };
    if !mic.control_enabled {
        return;
    }
    // `sending` is false when the capture is down for any reason — a self-mute,
    // or an allow-mode host mute the participant may still spend — so the
    // command mutes when the mic is live and unmutes when it is not. Reading
    // `self_muted` alone would send the wrong action under an allow-mode host
    // mute, where `self_muted` is false but nothing is being sent.
    live.handle.send(media::Command::SetMicMuted(mic.sending));
}

/// The camera control: flip the switch the media supervisor reads. The command
/// names the *new* state, derived from the supervisor's own last report, so a
/// double press cannot land twice in the same direction. A meeting with no
/// supervisor — no camera backend in this build — has no control to press, and
/// `meeting.camera` is `None` there, exactly as `mic` is on a subscribe-only
/// meeting.
fn toggle_cam(app: &mut App) {
    let Some(meeting) = &app.meeting else { return };
    let Some(live) = &meeting.live else { return };
    // `CameraReply` carries the failure sentence (`Option<String>`), so it is no
    // longer `Copy`: borrow it rather than moving it out of `&App`.
    let Some(camera) = meeting.camera.as_ref() else {
        return;
    };
    live.handle
        .send(media::Command::SetCamEnabled(!camera.is_on()));
}

/// The recovery row's Retry: re-assert the camera on.
///
/// A camera in `Lost`/`Retrying` is already `is_on()`, so the dock's toggle
/// (`!is_on()`) would send `false` and *release* the device. Retry is always
/// `true`: the supervisor treats a manual on as fresh intent, resets the grown
/// backoff and the attempt budget, and starts a new attempt at once (see
/// `camera_supervisor.rs`'s `a_camera_that_never_opens_pauses_and_a_retry_restarts_it`).
fn retry_cam(app: &mut App) {
    let Some(meeting) = &app.meeting else { return };
    let Some(live) = &meeting.live else { return };
    if meeting.camera.is_none() {
        return;
    }
    live.handle.send(media::Command::SetCamEnabled(true));
}

/// The failed-reconnect banner's Retry (W2-L16): tell the media thread to
/// retry now and clear the terminal latch, so the banner gives way to the
/// chip's reconnecting state. A meeting with no live handle has no thread
/// to ask, and the press is a no-op there.
fn retry_reconnect(app: &mut App) {
    let Some(meeting) = &app.meeting else { return };
    let Some(live) = &meeting.live else { return };
    live.handle.send(media::Command::RetryReconnect);
    app.reconnect_failed = false;
}

/// Raise or lower this participant's hand. Optimistic on the model — the dock
/// control flips at once — and the room's `hand_raised` fan-out is the truth
/// that follows through `Event::Room`. A meeting with no live thread has no
/// socket to tell, so the press is a no-op there.
fn toggle_hand(app: &mut App) {
    let Some(meeting) = &app.meeting else { return };
    let Some(live) = &meeting.live else { return };
    let raised = !app.hand_raised;
    live.handle.send(media::Command::SetHand(raised));
    app.hand_raised = raised;
}

/// The reaction overlay's monotonic clock, in milliseconds. One process
/// origin for every producer (broadcast arrival, ticker prune, view
/// progress), so ages compare across all of them.
pub(crate) fn reaction_now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Prune expired reactions and drop the reaction ticker when the overlay
/// empties. The ticker's own handler and the opportunistic frame-tick prune
/// both land here, so the two clocks can never disagree about expiry.
fn prune_reactions(app: &mut App) {
    app.reaction_overlay.prune_expired(reaction_now_ms());
    if !app.reaction_overlay.is_animating() && app.reaction_ticker.take().is_some() {
        tracing::debug!("reaction ticker stopped (idle)");
    }
}

/// Start the reaction ticker on the first live reaction (see the field).
fn start_reaction_ticker(app: &mut App) {
    if app.reaction_ticker.is_none() {
        tracing::debug!("reaction ticker started");
        app.reaction_ticker = Some(crate::grid::Ticker::start(LIVE_FPS));
    }
}

/// The dock's Reactions control: open the picker, or close it when already
/// up. Opening it closes the other overlays (settings, devices, share
/// picker) — one overlay at a time, like every other picker here — and is
/// refused with no live meeting, exactly like the hand control beside it.
fn toggle_reactions(app: &mut App) {
    if app.reactions_picker_open {
        app.reactions_picker_open = false;
        return;
    }
    let Some(meeting) = &app.meeting else { return };
    if meeting.live.is_none() {
        return;
    }
    app.settings_open = false;
    app.devices_open = false;
    close_share_picker(app);
    app.reactions_picker_open = true;
}

/// The participant ids with a picture tile on screen, the set the reaction
/// lane partitions against (see `reaction_lane` in `screens/meeting.rs`).
/// Kept in step with that renderer by construction: both keep only
/// `GalleryTile::Picture` cells with a non-empty participant id. Only called
/// when a reaction arrives, never per frame.
fn visible_participant_ids(app: &App) -> Vec<String> {
    let Some(meeting) = &app.meeting else {
        return Vec::new();
    };
    meeting
        .tiles()
        .into_iter()
        .filter_map(|cell| match cell {
            crate::tile::GalleryTile::Picture(named) if !named.participant_id.is_empty() => {
                Some(named.participant_id)
            }
            _ => None,
        })
        .collect()
}

/// Send one reaction gesture to the media thread and close the picker. The
/// SFU's broadcast (which reaches this client too) is what puts the badge
/// on every overlay, so nothing is added locally here. A press with no
/// live handle is a no-op — and still closes the picker it came from.
fn send_reaction(app: &mut App, kind: ReactionKind) {
    app.reactions_picker_open = false;
    let Some(meeting) = &app.meeting else { return };
    let Some(live) = &meeting.live else { return };
    tracing::debug!(kind = ?kind, "reaction send");
    live.handle.send(media::Command::SendReaction(kind));
}

/// Encode and dispatch one canvas message through the media thread: the
/// whiteboard encoder picks the channel (realtime for laser/stroke
/// deltas, reliable for the rest) and the publisher's write path applies
/// its backpressure. No live meeting, no send — the board simply does not
/// exist without one.
fn send_canvas_msg(app: &App, msg: &CanvasMsg) {
    let (kind, bytes) = crate::whiteboard::encode_outgoing(msg);
    if let Some(live) = app
        .meeting
        .as_ref()
        .and_then(|meeting| meeting.live.as_ref())
    {
        live.handle.send(media::Command::SendCanvas { kind, bytes });
    }
}

fn send_canvas_msgs(app: &App, msgs: &[CanvasMsg]) {
    for msg in msgs {
        send_canvas_msg(app, msg);
    }
}

/// Record this participant's FNV sender id as the whiteboard's local
/// author, from the seat. Called on demand (every canvas entry point), so
/// a reseat or a first broadcast before any toggle still attributes local
/// commits and undo correctly.
fn ensure_wb_author(app: &mut App) {
    if let Some(me) = app.me() {
        app.wb.set_local_author(sender_id_for_participant(me));
    }
}

/// Whether this participant may draw right now (board open, and privileged
/// or participant drawing allowed), refreshing the local author first.
fn wb_can_draw(app: &mut App) -> bool {
    ensure_wb_author(app);
    app.wb.can_draw()
}

/// Ask the SFU for a snapshot, rate-limited to one per
/// [`crate::whiteboard::RESYNC_RATE_LIMIT_MS`] window. Used by every path
/// that discovers its local view may be divergent (revision gap, unconfirmed
/// optimistic commit, incomplete snapshot).
fn request_wb_resync(app: &mut App, now_ms: u64) {
    if !crate::whiteboard::resync_allowed(app.wb.last_resync_ms, now_ms) {
        return;
    }
    app.wb.last_resync_ms = Some(now_ms);
    send_canvas_msg(
        app,
        &CanvasMsg::ResyncRequest {
            domain: crate::whiteboard::RESYNC_DOMAIN_WHITEBOARD,
        },
    );
}

/// Start the whiteboard ticker when something needs the clock: a live
/// streak, a laser, an unconfirmed optimistic commit or an incomplete
/// snapshot (the reaction ticker's gating: started on first activity,
/// dropped at zero, so an idle board costs no tick at all).
fn start_wb_ticker(app: &mut App) {
    let now = reaction_now_ms();
    let wb_needed = crate::whiteboard::wb_ticker_needed(&app.wb, now);
    let ann_needed = crate::whiteboard::ann_ticker_needed(&app.ann, now);
    let pen_needed = app.pen.ticker_needed(now);
    if app.wb.wb_ticker.is_none() && (wb_needed || ann_needed || pen_needed) {
        if wb_needed {
            tracing::debug!("whiteboard ticker started");
        } else if ann_needed {
            tracing::debug!("annotation ticker started");
        } else {
            tracing::debug!("pen ticker started");
        }
        app.wb.wb_ticker = Some(crate::grid::Ticker::start(LIVE_FPS));
    }
}

/// One whiteboard-clock tick: prune expired live strokes/lasers, refresh
/// the live geometry, and drop the ticker once nothing is active.
fn whiteboard_tick(app: &mut App) {
    whiteboard_tick_at(app, reaction_now_ms());
}

/// [`whiteboard_tick`] on an injected clock: the expiry decisions are
/// tested without waiting for real time.
fn whiteboard_tick_at(app: &mut App, now: u64) {
    if app.wb.take_expired_snapshot(now) {
        app.wb.snapshot.reset();
        request_wb_resync(app, now);
        tracing::debug!("whiteboard snapshot incomplete past its deadline; resync requested");
    }
    let expired = app.wb.expired_pending_commits(now);
    if !expired.is_empty() {
        for id in expired {
            app.wb.scene.apply_erase_broadcast(id);
            tracing::debug!(
                author = id.author,
                seq = id.local_seq,
                "optimistic whiteboard commit unconfirmed; rolled back"
            );
        }
        app.wb.sync_from_scene();
        app.wb.invalidate_committed();
        request_wb_resync(app, now);
    }
    let pruned = app.wb.scene.prune_ephemeral(now);
    if pruned {
        app.wb.invalidate_live();
    }
    ann_tick_at(app, now);
    // The pen's laser trails share the same clock: they fade on this tick and
    // keep it alive while any point is still fresh.
    app.pen.expire_lasers(now);
    if !crate::whiteboard::wb_ticker_needed(&app.wb, now)
        && !crate::whiteboard::ann_ticker_needed(&app.ann, now)
        && !app.pen.ticker_needed(now)
        && app.wb.wb_ticker.take().is_some()
    {
        tracing::debug!("whiteboard ticker stopped");
    }
}

/// Undo on the active page (see `crate::whiteboard::undo`). A no-op while
/// the board is closed or the text field owns the keyboard.
fn whiteboard_undo(app: &mut App) {
    if !wb_can_draw(app) || crate::whiteboard::shortcuts_suppressed(app.wb.text_edit.is_some()) {
        return;
    }
    if let Some(msg) = crate::whiteboard::undo(&mut app.wb) {
        send_canvas_msg(app, &msg);
    }
}

/// Redo on the active page (see `crate::whiteboard::redo`).
fn whiteboard_redo(app: &mut App) {
    if !wb_can_draw(app) || crate::whiteboard::shortcuts_suppressed(app.wb.text_edit.is_some()) {
        return;
    }
    if let Some(msg) = crate::whiteboard::redo(&mut app.wb) {
        send_canvas_msg(app, &msg);
        // The re-commit is optimistic: the ticker must run so it can be
        // rolled back (and resynced) if no echo arrives.
        start_wb_ticker(app);
    }
}

/// Stop this client's own screen share at once — the toggle-share live
/// branch's own sequence. The whiteboard calls it to take the stage; a room
/// switch calls it to drain the old room. The intent fields are cleared even
/// with no live thread, so a late capture reply cannot re-arm a start.
pub(crate) fn stop_own_share_for_whiteboard(app: &mut App) {
    if let Some(handle) = media_handle(app) {
        handle.send(media::Command::SetScreen {
            on: false,
            target: app.share_target.clone(),
        });
    }
    app.share_capture_intent = false;
    app.pending_capture_target = None;
    invalidate_share_start(app);
}

/// The dock/toolbar whiteboard toggle — the stage arbiter on this side:
///
/// - closing sends `BoardControl::Close` and clears local drawing state;
/// - opening while this client presents stops this client's share first;
/// - opening while another peer presents is refused for a non-host (the
///   dock draws the control disabled on the same predicate, and the server
///   refuses `Open` while a screen is authorized);
/// - a host/co-host opening over a peer's share still sends `Open`, but the
///   local mirror waits for the server's board-state broadcast rather than
///   claiming a board the server may refuse.
///
/// Board state from the server is authoritative over the optimistic mirror
/// in every case (see `handle_canvas_msg`).
fn toggle_whiteboard(app: &mut App) -> Task<Message> {
    ensure_wb_author(app);
    if app.wb.open {
        send_canvas_msg(
            app,
            &CanvasMsg::BoardControl {
                action: BoardAction::Close,
            },
        );
        app.wb.open = false;
        app.wb.text_edit = None;
        crate::whiteboard::cancel_drawing(&mut app.wb);
        tracing::debug!("whiteboard closed");
        return Task::none();
    }
    if app
        .meeting
        .as_ref()
        .and_then(|meeting| meeting.live.as_ref())
        .is_none()
    {
        return Task::none();
    }
    if crate::whiteboard::open_blocked(app) {
        tracing::debug!("whiteboard open refused while another participant presents");
        return Task::none();
    }
    if app
        .screen_share
        .as_ref()
        .is_some_and(|screen| screen.sharing)
    {
        stop_own_share_for_whiteboard(app);
    }
    send_canvas_msg(
        app,
        &CanvasMsg::BoardControl {
            action: BoardAction::Open,
        },
    );
    let presenting = app
        .meeting
        .as_ref()
        .is_some_and(|meeting| meeting.is_presenting());
    if !presenting {
        app.wb.open = true;
    }
    // One overlay at a time, like every other picker here.
    app.reactions_picker_open = false;
    app.devices_open = false;
    app.settings_open = false;
    close_share_picker(app);
    tracing::debug!(presenting, "whiteboard open requested");
    Task::none()
}

/// Export the active page as a PNG under `%USERPROFILE%/Downloads/OpenRoom/`
/// through the core's atomic writer, and toast the full path. Synchronous
/// on purpose: the raster is bounded (one page, software), and the toast
/// must name the file that was actually written.
fn export_whiteboard_png(app: &mut App) -> Task<Message> {
    ensure_wb_author(app);
    let page = app.wb.active_page;
    let path = crate::whiteboard::export_path_for(
        &crate::whiteboard::user_profile_dir(),
        page,
        crate::whiteboard::unix_ms_now(),
    );
    let result = match app.wb.scene.page(page) {
        Some(page_obj) => {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            openroom_client_core::canvas::write_page_png_atomic(
                &path,
                page_obj,
                openroom_client_core::canvas::EXPORT_WIDTH,
                openroom_client_core::canvas::EXPORT_HEIGHT,
            )
        }
        None => Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no such whiteboard page",
        )),
    };
    match result {
        Ok(()) => {
            let shown = path.display().to_string();
            tracing::debug!(path = %shown, "whiteboard PNG export");
            app.wb.export_toast = Some(shown);
        }
        Err(error) => {
            tracing::debug!(error = %error, "whiteboard PNG export failed");
            app.wb.export_toast = Some(format!("Export failed: {error}"));
        }
    }
    Task::none()
}

/// Every whiteboard interaction: pointer translation lives in
/// `crate::whiteboard` (the functions return the messages to send); this
/// owns the media dispatch, the cache/ticker bookkeeping, and the Text
/// tool's editor open/focus.
fn on_whiteboard_msg(app: &mut App, msg: WbMsg) -> Task<Message> {
    match msg {
        WbMsg::Toggle => return toggle_whiteboard(app),

        WbMsg::PointerPressed(p) => {
            if !wb_can_draw(app) {
                return Task::none();
            }
            if app.wb.tool == WbTool::Text {
                // The inline editor opens at the click and takes focus at
                // once: a native TextInput, so IME/Unikey composition works
                // and Enter submits through its on_submit.
                app.wb.text_edit = Some(WbTextEdit {
                    pos: p,
                    value: String::new(),
                });
                return operation::focus(meeting::wb_text_input_id());
            }
            if app.wb.text_edit.is_some() {
                return Task::none();
            }
            let now = reaction_now_ms();
            let out = crate::whiteboard::pointer_pressed(&mut app.wb, p, now);
            send_canvas_msgs(app, &out);
            start_wb_ticker(app);
        }
        WbMsg::PointerMoved(p, down) => {
            if app.wb.text_edit.is_some() || !wb_can_draw(app) {
                return Task::none();
            }
            let now = reaction_now_ms();
            let out = crate::whiteboard::pointer_moved(&mut app.wb, p, down, now);
            send_canvas_msgs(app, &out);
            start_wb_ticker(app);
        }
        WbMsg::PointerReleased(p) => {
            if app.wb.text_edit.is_some() || !wb_can_draw(app) {
                return Task::none();
            }
            let now = reaction_now_ms();
            let out = crate::whiteboard::pointer_released(&mut app.wb, p, now);
            send_canvas_msgs(app, &out);
            start_wb_ticker(app);
        }
        WbMsg::TextInput(value) => {
            if let Some(edit) = &mut app.wb.text_edit {
                edit.value = value;
            }
        }
        WbMsg::TextSubmit => {
            if wb_can_draw(app) {
                if let Some(msg) = crate::whiteboard::commit_text_edit(&mut app.wb) {
                    send_canvas_msg(app, &msg);
                    // Same as every other optimistic commit: arm the ticker
                    // that expires it if the SFU never echoes.
                    start_wb_ticker(app);
                }
            } else {
                app.wb.text_edit = None;
            }
        }
        WbMsg::TextCancel => app.wb.text_edit = None,
        WbMsg::ClearPage => {
            if wb_can_draw(app) {
                let msg = crate::whiteboard::clear(&mut app.wb, ClearMode::ClearPage);
                send_canvas_msg(app, &msg);
            }
        }
        WbMsg::SelectPage(page) => {
            if wb_can_draw(app)
                && let Some(msg) = crate::whiteboard::select_page(&mut app.wb, page)
            {
                send_canvas_msg(app, &msg);
            }
        }
        WbMsg::AddPage => {
            if wb_can_draw(app)
                && let Some(msg) = crate::whiteboard::add_page(&mut app.wb)
            {
                send_canvas_msg(app, &msg);
            }
        }
        WbMsg::SetAllowDraw(allow) => {
            ensure_wb_author(app);
            if crate::whiteboard::is_privileged(app) {
                app.wb.allow_draw = allow;
                send_canvas_msg(
                    app,
                    &CanvasMsg::BoardControl {
                        action: BoardAction::SetAllowParticipantsDraw { allow },
                    },
                );
            }
        }
        WbMsg::ExportPng => return export_whiteboard_png(app),
        WbMsg::DismissToast => app.wb.export_toast = None,
    }
    Task::none()
}

/// Fold one decoded canvas broadcast into the whiteboard mirror. Server
/// state is authoritative: board-state and snapshot application set the
/// mirror's metadata outright, commits/erases/clears go through the core
/// scene's apply APIs, live strokes/lasers feed the ephemeral overlay,
/// and snapshot chunks reassemble through the core assembler. A commit
/// whose revision jumps past the last seen one requests a (rate-limited)
/// resync before the gap is folded in.
fn handle_canvas_msg(app: &mut App, msg: CanvasMsg) {
    ensure_wb_author(app);
    ensure_ann_author(app);
    let now = reaction_now_ms();
    // The presenter overlay reports on a channel, so drain it on every canvas
    // message as well as on the tick: a pill press lands even if the ticker
    // has not started yet.
    poll_ann_overlay_events(app);
    if handle_ann_canvas_msg(app, &msg, now) {
        return;
    }
    match msg {
        CanvasMsg::BoardStateBroadcast {
            open,
            active_page,
            page_count,
            owner_id,
            allow_participants_draw,
            revision,
        } => {
            app.wb.scene.apply_board_state(
                open,
                active_page,
                page_count,
                owner_id,
                allow_participants_draw,
                revision,
            );
            let was_open = app.wb.open;
            app.wb.open = open;
            app.wb.allow_draw = allow_participants_draw;
            app.wb.owner_id = owner_id;
            app.wb.sync_from_scene();
            if !open {
                app.wb.text_edit = None;
                crate::whiteboard::cancel_drawing(&mut app.wb);
            }
            app.wb.invalidate_committed();
            if open != was_open {
                tracing::debug!(open, "whiteboard open/close broadcast");
            } else {
                tracing::debug!(revision, "whiteboard state broadcast");
            }
        }
        CanvasMsg::ObjectCommitBroadcast {
            scope,
            author,
            local_seq,
            z_order,
            revision,
            data,
        } => {
            let page = match scope {
                CanvasScope::Whiteboard { page } => page,
                CanvasScope::ScreenAnnotation { .. } => {
                    tracing::debug!("screen-annotation commit ignored by the whiteboard");
                    return;
                }
            };
            if crate::whiteboard::revision_gap(app.wb.last_seen_revision, revision) {
                request_wb_resync(app, now);
                tracing::debug!(
                    revision,
                    last_seen = app.wb.last_seen_revision,
                    "whiteboard revision gap; resync requested"
                );
            }
            let id = ObjectId { author, local_seq };
            app.wb.confirm_pending_commit(id);
            app.wb
                .scene
                .apply_commit_broadcast_on_page(page, id, z_order, revision, data.clone());
            if author == app.wb.local_author() {
                app.wb
                    .scene
                    .note_local_commit_on_page(page, id, data.clone());
            }
            if revision > app.wb.last_seen_revision {
                app.wb.last_seen_revision = revision;
            }
            app.wb.sync_from_scene();
            app.wb.invalidate_committed();
            tracing::debug!(
                author,
                seq = local_seq,
                page,
                revision,
                "whiteboard object commit received"
            );
        }
        CanvasMsg::ObjectEraseBroadcast {
            target_author,
            target_seq,
            revision,
            ..
        } => {
            let target = ObjectId {
                author: target_author,
                local_seq: target_seq,
            };
            app.wb.confirm_pending_commit(target);
            app.wb
                .scene
                .apply_erase_broadcast_with_revision(target, revision);
            if revision > app.wb.last_seen_revision {
                app.wb.last_seen_revision = revision;
            }
            app.wb.sync_from_scene();
            app.wb.invalidate_committed();
            tracing::debug!(
                author = target_author,
                seq = target_seq,
                revision,
                "whiteboard object erase received"
            );
        }
        CanvasMsg::BoardClearBroadcast {
            scope,
            clear_mode,
            actor_id,
            revision,
        } => {
            let page = match scope {
                CanvasScope::Whiteboard { page } => page,
                CanvasScope::ScreenAnnotation { .. } => return,
            };
            if page == app.wb.scene.active_page() {
                app.wb
                    .scene
                    .apply_clear_with_revision(clear_mode, actor_id, revision);
            } else {
                app.wb.scene.apply_clear_on_page(page, clear_mode, actor_id);
            }
            if revision > app.wb.last_seen_revision {
                app.wb.last_seen_revision = revision;
            }
            app.wb.sync_from_scene();
            app.wb.invalidate_committed();
            tracing::debug!(mode = ?clear_mode, actor_id, revision, "whiteboard clear received");
        }
        CanvasMsg::StrokeDeltaBroadcast {
            scope,
            author,
            local_seq,
            tool,
            style,
            is_start,
            points,
        } => {
            // Live strokes have no page in the core overlay, so a delta for
            // another page is not previewed here; its commit still lands on
            // that page and shows on selection.
            if scope != app.wb.scope() {
                return;
            }
            app.wb
                .scene
                .feed_live_stroke(author, local_seq, tool, style, &points, is_start, now);
            app.wb.invalidate_live();
            start_wb_ticker(app);
        }
        CanvasMsg::LaserBroadcast {
            scope,
            sender_id,
            seq,
            x,
            y,
        } => {
            if scope != app.wb.scope() {
                return;
            }
            app.wb
                .scene
                .feed_laser(sender_id, seq, NormPoint { x, y }, now);
            app.wb.invalidate_live();
            start_wb_ticker(app);
        }
        CanvasMsg::BoardSnapshotChunk {
            snapshot_id,
            revision,
            chunk_idx,
            total_chunks,
            payload,
        } => {
            // The ticker is the deadline's clock: it runs while an assembly
            // is incomplete, so a lost chunk followed by silence still
            // expires and resyncs.
            if app.wb.snapshot_started_ms.is_none() {
                app.wb.snapshot_started_ms = Some(now);
                start_wb_ticker(app);
            }
            let accepted = app
                .wb
                .snapshot
                .begin(snapshot_id, revision, total_chunks)
                .and_then(|()| app.wb.snapshot.chunk(chunk_idx, &payload));
            if let Err(error) = accepted {
                tracing::debug!(?error, "whiteboard snapshot dropped; resync requested");
                app.wb.snapshot.reset();
                app.wb.snapshot_started_ms = None;
                request_wb_resync(app, now);
                return;
            }
            if app.wb.snapshot.is_complete()
                && let Some(bytes) = app.wb.snapshot.assemble()
            {
                app.wb.snapshot_started_ms = None;
                match crate::whiteboard::apply_snapshot_payload(&mut app.wb, &bytes) {
                    Ok(true) => {
                        app.wb.invalidate_committed();
                        app.wb.invalidate_live();
                    }
                    Ok(false) => {
                        tracing::debug!("whiteboard snapshot stale; not applied");
                    }
                    Err(error) => {
                        tracing::debug!(error = %error, "whiteboard snapshot parse failed");
                        request_wb_resync(app, now);
                    }
                }
            }
        }
        // The annotation layer's messages are folded by
        // `handle_ann_canvas_msg` before this match; the arm exists for
        // exhaustiveness (a no-op if one ever reaches here).
        CanvasMsg::AnnotationControl { .. } | CanvasMsg::AnnotationStateBroadcast { .. } => {
            tracing::debug!("annotation message reached the whiteboard fold; ignored");
        }
        // The client-to-SFU verbs (and a stray resync request): this client
        // only ever receives their broadcast forms, so anything else is not
        // state to fold in.
        CanvasMsg::LaserMove { .. }
        | CanvasMsg::StrokeDelta { .. }
        | CanvasMsg::BoardControl { .. }
        | CanvasMsg::ObjectCommit { .. }
        | CanvasMsg::ObjectErase { .. }
        | CanvasMsg::BoardClear { .. }
        | CanvasMsg::ResyncRequest { .. } => {
            tracing::debug!("whiteboard client verb received; ignored");
        }
    }
}

// ---- screen annotation (viewer canvas + presenter overlay) ------------------

/// Record this participant's FNV sender id as the annotation layer's local
/// author. Called from every annotation entry point, so a reseat or a first
/// broadcast before any toolbar press still attributes local commits right.
fn ensure_ann_author(app: &mut App) {
    if let Some(me) = app.me() {
        let author = sender_id_for_participant(me);
        if app.ann.local_author != author {
            app.ann.set_local_author(author);
        }
    }
}

/// The display name a "who is drawing" tag shows for `author`: the roster's
/// name, then the subscriber layout's, then this client's own meeting name,
/// and the whiteboard's short-hex form when the id names nobody known.
pub(crate) fn ann_author_name(app: &App, author: u64) -> String {
    if let Some(entry) = app
        .roster
        .iter()
        .find(|entry| sender_id_for_participant(&entry.participant_id) == author)
    {
        let name = entry.name.trim();
        if !name.is_empty() {
            return name.to_string();
        }
    }
    if let Some(live) = app
        .meeting
        .as_ref()
        .and_then(|meeting| meeting.live.as_ref())
    {
        if let Some(id) = live
            .layout
            .publishers
            .iter()
            .find(|id| sender_id_for_participant(id.as_str()) == author)
            && let Some(name) = live.layout.name_for(id)
            && !name.trim().is_empty()
        {
            return name.trim().to_string();
        }
        if sender_id_for_participant(&live.me) == author
            && let Some(meeting) = &app.meeting
            && !meeting.name.trim().is_empty()
        {
            return meeting.name.trim().to_string();
        }
    }
    format!("{:04x}", author & 0xFFFF)
}

/// The salient point of a committed object, for its author tag: the stroke
/// head, the arrow's end, the rect's far corner, the text's origin.
fn object_anchor(data: &CanvasObjectData) -> Option<NormPoint> {
    match data {
        CanvasObjectData::Freehand { points, .. } => points.last().copied(),
        CanvasObjectData::Arrow { end, .. } => Some(*end),
        CanvasObjectData::Rect { max, .. } => Some(*max),
        CanvasObjectData::Text { pos, .. } => Some(*pos),
    }
}

/// A packed `0xRRGGBBAA` colour as the `[r, g, b, a]` the overlay's frame and
/// pill state carry.
fn rgba_bytes(rgba: u32) -> [u8; 4] {
    [
        (rgba >> 24) as u8,
        (rgba >> 16) as u8,
        (rgba >> 8) as u8,
        rgba as u8,
    ]
}

/// The inverse of [`rgba_bytes`].
fn rgba_packed(rgba: [u8; 4]) -> u32 {
    u32::from_be_bytes(rgba)
}

/// The pill's state as the app wants it shown: the toolbar selection, the
/// overlay mode and the broadcast allow-viewers flag.
fn ann_pill_state(app: &App) -> PillState {
    PillState {
        mode: app.ann.mode,
        tool: app.ann.tool.to_tool_kind().unwrap_or(ToolKind::Pen),
        color_rgba: rgba_bytes(app.ann.color_rgba),
        width_bp: app.ann.width_bp,
        allow_viewers: app.ann.allow_viewers,
    }
}

/// Push the current pill state to a running overlay (a no-op without one).
fn send_ann_pill(app: &App) {
    if let Some(overlay) = &app.ann.overlay {
        overlay.send(OverlayCommand::PillState(ann_pill_state(app)));
    }
}

/// Set the annotation mode (mouse passthrough vs annotate), telling a running
/// overlay and refreshing its pill. The overlay itself already switched when
/// the press came from its pill; `set_mode` is idempotent there.
fn set_ann_mode(app: &mut App, mode: OverlayMode) {
    app.ann.mode = mode;
    if let Some(overlay) = &app.ann.overlay {
        overlay.send(OverlayCommand::SetMode(mode));
    }
    send_ann_pill(app);
}

/// Rebuild the presenter overlay's drawing frame from the annotation scene's
/// overlay projection and push it. A no-op for a viewer (no overlay).
///
/// Tag names resolve through the roster ([`ann_author_name`]); the frame
/// animates while any live stroke, laser trail or author tag is active, which
/// is exactly what keeps the overlay's own 16 ms timer alive.
fn sync_presenter_overlay(app: &App) {
    let Some(overlay) = &app.ann.overlay else {
        return;
    };
    overlay.send(OverlayCommand::Frame(presenter_overlay_frame(app)));
}

/// The overlay frame the annotation scene projects right now: committed
/// objects in z-order, live strokes, laser trails, author tags (named through
/// the roster), and whether anything still animates. Pure over the model, so a
/// test can pin the projection without a window.
fn presenter_overlay_frame(app: &App) -> OverlayFrame {
    let now = reaction_now_ms();
    let projection = app.ann.scene.overlay_objects(now);
    OverlayFrame {
        objects: projection.objects,
        live: projection
            .live_strokes
            .into_iter()
            .map(|stroke| LiveView {
                tool: stroke.tool,
                color_rgba: rgba_bytes(stroke.style.color_rgba),
                width_bp: stroke.style.width_bp,
                points: stroke.points,
            })
            .collect(),
        lasers: projection
            .lasers
            .into_iter()
            .map(|trail| LaserView {
                points: trail.points,
            })
            .collect(),
        tags: projection
            .author_tags
            .into_iter()
            .map(|(author, at)| TagView {
                name: ann_author_name(app, author),
                at,
            })
            .collect(),
        animate: app.ann.scene.has_live_strokes(now)
            || app.ann.scene.has_active_lasers(now)
            || app.ann.scene.has_active_author_tags(now),
    }
}

/// Start the presenter overlay on the monitor the current share target
/// covers. Called for a fresh share session of this client's own share only;
/// a failed start is logged and the in-window views still mirror the layer.
fn start_ann_overlay(app: &mut App) {
    // Only a live meeting can carry a share: without one there is nothing to
    // annotate, so no overlay is created. (This also keeps unit tests, which
    // build the model with no media thread, from opening real windows.)
    if app
        .meeting
        .as_ref()
        .and_then(|meeting| meeting.live.as_ref())
        .is_none()
    {
        return;
    }
    let rect = annotation_monitor_rect(&app.share_target);
    let (tx, rx) = std::sync::mpsc::channel();
    match crate::screen_overlay_win::start(rect, tx) {
        Some(handle) => {
            app.ann.overlay = Some(handle);
            app.ann.overlay_events = rx;
            app.ann.mode = OverlayMode::Mouse;
            tracing::info!(monitor = ?rect, "presenter annotation overlay started");
        }
        None => {
            app.ann.overlay_events = rx;
            tracing::warn!(
                monitor = ?rect,
                "presenter annotation overlay unavailable; the in-window view still mirrors the layer"
            );
        }
    }
}

/// Drain every overlay event queued so far. The receiver is disconnected when
/// no overlay ever ran, so this is a cheap no-op for viewers.
fn poll_ann_overlay_events(app: &mut App) {
    while let Ok(event) = app.ann.overlay_events.try_recv() {
        on_ann_overlay_event(app, event);
    }
}

/// One event from the Win32 presenter overlay: pointer/stroke input, text
/// commits, and the pill's own controls (which answer with a pill-state push
/// and, where the room must learn, a canvas message).
fn on_ann_overlay_event(app: &mut App, event: OverlayEvent) {
    match event {
        OverlayEvent::Pointer { phase, norm } => match phase {
            PointerPhase::Down => {
                ensure_ann_author(app);
                if !app.ann.can_draw() {
                    return;
                }
                app.ann.pointer_down = true;
                let now = reaction_now_ms();
                let out = crate::whiteboard::ann_pointer_pressed(&mut app.ann, norm, now);
                send_canvas_msgs(app, &out);
            }
            PointerPhase::Move => {
                let down = app.ann.pointer_down;
                let now = reaction_now_ms();
                let out = crate::whiteboard::ann_pointer_moved(&mut app.ann, norm, down, now);
                send_canvas_msgs(app, &out);
            }
            PointerPhase::Up => {
                app.ann.pointer_down = false;
                let out = crate::whiteboard::ann_pointer_released(&mut app.ann, norm);
                send_canvas_msgs(app, &out);
            }
        },
        OverlayEvent::LaserAt(norm) => {
            let now = reaction_now_ms();
            let out = crate::whiteboard::ann_laser_at(&mut app.ann, norm, now);
            send_canvas_msgs(app, &out);
        }
        OverlayEvent::TextCommit { at, text } => {
            if let Some(msg) = crate::whiteboard::ann_commit_text(&mut app.ann, at, &text) {
                send_canvas_msg(app, &msg);
            }
        }
        OverlayEvent::ToolSelected(kind) => {
            app.ann.tool = WbTool::from_tool_kind(kind);
            app.ann.text_edit = None;
            app.ann.cancel_stroke();
            send_ann_pill(app);
        }
        OverlayEvent::LaserSelected => {
            app.ann.tool = WbTool::Laser;
            app.ann.cancel_stroke();
            send_ann_pill(app);
        }
        OverlayEvent::EraserSelected => {
            app.ann.tool = WbTool::Eraser;
            app.ann.cancel_stroke();
            send_ann_pill(app);
        }
        OverlayEvent::ColorSelected(color) => {
            app.ann.color_rgba = rgba_packed(color);
            send_ann_pill(app);
        }
        OverlayEvent::WidthSelected(width) => {
            app.ann.width_bp = width.clamp(15, 400);
            send_ann_pill(app);
        }
        OverlayEvent::ModeToggle(mode) => {
            // Leaving annotation mid-stroke: the release will never arrive on
            // a click-through surface, so the preview is dropped rather than
            // left to expire.
            if mode == OverlayMode::Mouse && app.ann.stroke_in_progress {
                app.ann.cancel_stroke();
            }
            set_ann_mode(app, mode);
        }
        OverlayEvent::UndoPressed => {
            if let Some(msg) = crate::whiteboard::ann_undo(&mut app.ann) {
                send_canvas_msg(app, &msg);
            }
        }
        OverlayEvent::RedoPressed => {
            if let Some(msg) = crate::whiteboard::ann_redo(&mut app.ann) {
                send_canvas_msg(app, &msg);
            }
        }
        OverlayEvent::ClearPressed(mode) => {
            if let Some(msg) = crate::whiteboard::ann_clear(&mut app.ann, mode) {
                send_canvas_msg(app, &msg);
            }
        }
        OverlayEvent::AllowViewersToggled(allow) => {
            // The pill flips optimistically (the overlay already redrew it);
            // the app's allow flag and every scene change follow the SFU's
            // broadcast echo, exactly like the whiteboard's allow-draw.
            send_canvas_msg(
                app,
                &CanvasMsg::AnnotationControl {
                    allow_viewers_annotate: allow,
                },
            );
        }
    }
    start_wb_ticker(app);
    sync_presenter_overlay(app);
}

/// A viewer-canvas or viewer-toolbar interaction (see `AnnMsg`).
fn on_ann_msg(app: &mut App, msg: AnnMsg) -> Task<Message> {
    ensure_ann_author(app);
    match msg {
        AnnMsg::PointerPressed(p) => {
            if !app.ann.can_draw() {
                return Task::none();
            }
            if app.ann.tool == WbTool::Text {
                // The inline editor opens at the click and takes focus at
                // once, exactly like the whiteboard's text tool.
                app.ann.text_edit = Some(crate::whiteboard::AnnTextEdit {
                    pos: p,
                    value: String::new(),
                });
                return operation::focus(meeting::ann_text_input_id());
            }
            let now = reaction_now_ms();
            let out = crate::whiteboard::ann_pointer_pressed(&mut app.ann, p, now);
            send_canvas_msgs(app, &out);
        }
        AnnMsg::PointerMoved(p, down) => {
            let now = reaction_now_ms();
            let out = crate::whiteboard::ann_pointer_moved(&mut app.ann, p, down, now);
            send_canvas_msgs(app, &out);
        }
        AnnMsg::PointerReleased(p) => {
            let out = crate::whiteboard::ann_pointer_released(&mut app.ann, p);
            send_canvas_msgs(app, &out);
        }
        AnnMsg::Tool(tool) => {
            app.ann.tool = tool;
            if tool != WbTool::Text {
                app.ann.text_edit = None;
            }
            app.ann.cancel_stroke();
        }
        AnnMsg::Color(rgba) => app.ann.color_rgba = rgba,
        AnnMsg::Width(bp) => app.ann.width_bp = bp.clamp(15, 400),
        AnnMsg::Undo => {
            if let Some(msg) = crate::whiteboard::ann_undo(&mut app.ann) {
                send_canvas_msg(app, &msg);
            }
        }
        AnnMsg::Redo => {
            if let Some(msg) = crate::whiteboard::ann_redo(&mut app.ann) {
                send_canvas_msg(app, &msg);
            }
        }
        AnnMsg::ClearMine => {
            if let Some(msg) = crate::whiteboard::ann_clear(&mut app.ann, ClearMode::ClearMine) {
                send_canvas_msg(app, &msg);
            }
        }
        AnnMsg::TextInput(value) => {
            if let Some(edit) = &mut app.ann.text_edit {
                edit.value = value;
            }
        }
        AnnMsg::TextSubmit => {
            if let Some(edit) = app.ann.text_edit.take()
                && let Some(msg) =
                    crate::whiteboard::ann_commit_text(&mut app.ann, edit.pos, &edit.value)
            {
                send_canvas_msg(app, &msg);
            }
        }
        AnnMsg::TextCancel => app.ann.text_edit = None,
    }
    start_wb_ticker(app);
    sync_presenter_overlay(app);
    Task::none()
}

/// The drawing surface that follows the meeting: the open whiteboard page
/// first, then a live share session, then the plain Stage. Precedence is one
/// rule so the layers never overlap.
fn pen_surface(app: &App) -> PenSurface {
    if app.wb.open {
        return PenSurface::Whiteboard {
            page: app.wb.active_page,
        };
    }
    if app.ann.active {
        return PenSurface::Share {
            session: app.ann.session,
        };
    }
    PenSurface::Stage
}

/// The pen dock's tool as the whiteboard's own: the two palettes are the same
/// seven tools, so one dock can drive the sheet after its toolbar was reduced
/// to board actions.
pub(crate) fn pen_tool_as_wb(tool: PenTool) -> WbTool {
    match tool {
        PenTool::Pen => WbTool::Pen,
        PenTool::Highlighter => WbTool::Highlighter,
        PenTool::Arrow => WbTool::Arrow,
        PenTool::Rect => WbTool::Rect,
        PenTool::Text => WbTool::Text,
        PenTool::Laser => WbTool::Laser,
        PenTool::Eraser => WbTool::Eraser,
    }
}

/// The pen's three thicknesses as the board's wire presets (S/M/L are the
/// whiteboard's own thin/medium/thick).
pub(crate) fn pen_size_as_wb(size: PenSize) -> u16 {
    let index = match size {
        PenSize::S => 0,
        PenSize::M => 1,
        PenSize::L => 2,
    };
    crate::whiteboard::WIDTH_PRESETS_BP[index]
}

/// The pen's six swatches as whiteboard palette entries: ink is the board's
/// near-black default, silver its grey, and the rest their hue.
pub(crate) fn pen_color_as_wb(color: PenColor) -> u32 {
    let index = match color {
        PenColor::Ink => 0,
        PenColor::Red => 1,
        PenColor::Amber => 2,
        PenColor::Green => 3,
        PenColor::Blue => 4,
        PenColor::Silver => 6,
    };
    crate::whiteboard::WB_COLORS[index]
}

/// A pen-dock or ink-layer interaction. The pen is local: this changes the
/// model and, for the inline text tool, focuses a widget - it never sends on
/// the wire.
fn on_pen_msg(app: &mut App, msg: PenMsg) -> Task<Message> {
    // Any pen interaction (tool/colour/width choice, stroke, text, drag)
    // restarts the fullscreen HUD's idle window: a tool press must not leave
    // the HUD about to vanish mid-use. Done first so the early focus return
    // below still pokes it.
    app.stage_hud.poke();
    app.pen.set_surface(pen_surface(app));
    match msg {
        // The selected tool's button is a toggle: pressing it again puts the
        // ink layer away so the Stage is clickable without hunting for Esc.
        PenMsg::Tool(tool) => {
            if app.wb.open {
                // The whiteboard toolbar's tool buttons select directly; the
                // arm toggle belongs to the floating Stage dock, which is not
                // drawn while the sheet owns the stage. Keep the pen's own
                // armed flag as the user left it.
                let was_armed = app.pen.armed;
                app.pen.select_tool(tool);
                app.pen.armed = was_armed;
                app.wb.tool = pen_tool_as_wb(tool);
                if app.wb.tool != WbTool::Text {
                    app.wb.text_edit = None;
                }
                crate::whiteboard::cancel_drawing(&mut app.wb);
            } else if app.pen.armed && app.pen.tool == tool {
                app.pen.toggle_armed();
            } else {
                app.pen.select_tool(tool);
            }
        }
        PenMsg::Size(size) => {
            app.pen.select_size(size);
            if app.wb.open {
                app.wb.width_bp = pen_size_as_wb(size);
            }
        }
        PenMsg::Color(color) => {
            app.pen.select_color(color);
            if app.wb.open {
                app.wb.color_rgba = pen_color_as_wb(color);
            }
        }
        // On the whiteboard the dock's undo/redo are the board's (the sheet
        // has no toolbar buttons for them left); elsewhere they are the pen's.
        PenMsg::Undo => {
            if app.wb.open {
                whiteboard_undo(app);
            } else {
                app.pen.undo();
            }
        }
        PenMsg::Redo => {
            if app.wb.open {
                whiteboard_redo(app);
            } else {
                app.pen.redo();
            }
        }
        // Over the whiteboard the dock's clear is the board's: the pen's
        // whiteboard layer can never hold ink (its canvas is not mounted under
        // the sheet), so clearing it would be a button that does nothing.
        PenMsg::Clear => {
            if app.wb.open {
                if wb_can_draw(app) {
                    let out = crate::whiteboard::clear(&mut app.wb, ClearMode::ClearMine);
                    send_canvas_msg(app, &out);
                }
            } else {
                app.pen.clear();
            }
        }
        PenMsg::Fold => app.pen.toggle_fold(),
        PenMsg::PointerPressed(at) => {
            app.pen.press(at, reaction_now_ms());
            if app.pen.tool == PenTool::Text {
                return operation::focus(meeting::pen_text_input_id());
            }
        }
        PenMsg::PointerMoved(at) => app.pen.drag_point(at, reaction_now_ms()),
        PenMsg::PointerReleased(at) => app.pen.release(at),
        PenMsg::DragStart { anchor, bounds } => app.pen.drag_start(anchor, bounds),
        PenMsg::DragTo(local) => app.pen.drag_to(local),
        PenMsg::DragEnd => app.pen.drag_end(),
        PenMsg::TextInput(value) => app.pen.text_input(value),
        PenMsg::TextSubmit => app.pen.text_submit(),
        PenMsg::TextCancel => app.pen.text_cancel(),
    }
    start_wb_ticker(app);
    Task::none()
}

/// Where one annotation broadcast belongs: this session's scene, a stale
/// annotation session (swallowed), or the whiteboard (left to its fold).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnnScopeRoute {
    Mine,
    Stale,
    Whiteboard,
}

fn ann_scope_route(app: &App, scope: CanvasScope) -> AnnScopeRoute {
    match scope {
        CanvasScope::ScreenAnnotation { share_session } => {
            if share_session == app.ann.session {
                AnnScopeRoute::Mine
            } else {
                AnnScopeRoute::Stale
            }
        }
        CanvasScope::Whiteboard { .. } => AnnScopeRoute::Whiteboard,
    }
}

/// Fold one canvas message into the annotation mirror. Returns true when the
/// message belonged to the annotation domain (including a stale annotation
/// session, deliberately swallowed), false when the whiteboard's fold should
/// handle it.
///
/// Snapshot routing: `BoardSnapshotChunk` carries no scope, so it goes to the
/// annotation assembler whenever the annotation layer is live (or an
/// annotation assembly is in flight) and to the whiteboard's otherwise. That
/// is unambiguous in a real room because a screen share and a whiteboard
/// never coexist (the SFU's stage arbiter), and it is documented here rather
/// than guessed per chunk. The annotation stream's first frame is an
/// `AnnotationStateBroadcast` (`0x2D`), the whiteboard's a
/// `BoardStateBroadcast` (`0x25`); `apply_ann_snapshot_payload` refuses any
/// other frame, so a misrouted stream is dropped and resynced, never applied
/// half-way.
fn handle_ann_canvas_msg(app: &mut App, msg: &CanvasMsg, now: u64) -> bool {
    match msg {
        CanvasMsg::AnnotationStateBroadcast {
            active,
            share_session,
            presenter_id,
            allow_viewers_annotate,
            revision,
        } => {
            apply_ann_state(
                app,
                *active,
                *share_session,
                *presenter_id,
                *allow_viewers_annotate,
                *revision,
                now,
            );
        }
        CanvasMsg::AnnotationControl {
            allow_viewers_annotate,
        } => {
            apply_ann_control(app, *allow_viewers_annotate);
        }
        CanvasMsg::BoardSnapshotChunk {
            snapshot_id,
            revision,
            chunk_idx,
            total_chunks,
            payload,
        } => {
            if !app.ann.active && app.ann.snapshot_started_ms.is_none() {
                return false;
            }
            handle_ann_snapshot_chunk(
                app,
                *snapshot_id,
                *revision,
                *chunk_idx,
                *total_chunks,
                payload,
                now,
            );
        }
        CanvasMsg::LaserBroadcast {
            scope,
            sender_id,
            seq,
            x,
            y,
        } => match ann_scope_route(app, *scope) {
            AnnScopeRoute::Mine => {
                let at = NormPoint { x: *x, y: *y };
                app.ann.scene.feed_laser(*sender_id, *seq, at, now);
                app.ann.scene.note_remote_author(*sender_id, at, now);
                sync_presenter_overlay(app);
                start_wb_ticker(app);
            }
            AnnScopeRoute::Stale => {}
            AnnScopeRoute::Whiteboard => return false,
        },
        CanvasMsg::StrokeDeltaBroadcast {
            scope,
            author,
            local_seq,
            tool,
            style,
            is_start,
            points,
        } => match ann_scope_route(app, *scope) {
            AnnScopeRoute::Mine => {
                app.ann
                    .scene
                    .feed_live_stroke(*author, *local_seq, *tool, *style, points, *is_start, now);
                if let Some(head) = points.last() {
                    app.ann.scene.note_remote_author(*author, *head, now);
                }
                sync_presenter_overlay(app);
                start_wb_ticker(app);
            }
            AnnScopeRoute::Stale => {}
            AnnScopeRoute::Whiteboard => return false,
        },
        CanvasMsg::ObjectCommitBroadcast {
            scope,
            author,
            local_seq,
            z_order,
            revision,
            data,
        } => match ann_scope_route(app, *scope) {
            AnnScopeRoute::Mine => {
                let id = ObjectId {
                    author: *author,
                    local_seq: *local_seq,
                };
                if crate::whiteboard::revision_gap(app.ann.last_seen_revision, *revision) {
                    request_ann_resync(app, now);
                }
                app.ann.confirm_pending_commit(id);
                app.ann
                    .scene
                    .apply_commit_broadcast(id, *z_order, *revision, data.clone());
                if let Some(anchor) = object_anchor(data) {
                    app.ann.scene.note_remote_author(*author, anchor, now);
                }
                if *author == app.ann.local_author {
                    app.ann.scene.note_local_commit(id, data.clone());
                }
                if *revision > app.ann.last_seen_revision {
                    app.ann.last_seen_revision = *revision;
                }
                sync_presenter_overlay(app);
            }
            AnnScopeRoute::Stale => {}
            AnnScopeRoute::Whiteboard => return false,
        },
        CanvasMsg::ObjectEraseBroadcast {
            scope,
            target_author,
            target_seq,
            revision,
        } => match ann_scope_route(app, *scope) {
            AnnScopeRoute::Mine => {
                let target = ObjectId {
                    author: *target_author,
                    local_seq: *target_seq,
                };
                app.ann.confirm_pending_commit(target);
                app.ann
                    .scene
                    .apply_erase_broadcast_with_revision(target, *revision);
                if *revision > app.ann.last_seen_revision {
                    app.ann.last_seen_revision = *revision;
                }
                sync_presenter_overlay(app);
            }
            AnnScopeRoute::Stale => {}
            AnnScopeRoute::Whiteboard => return false,
        },
        CanvasMsg::BoardClearBroadcast {
            scope,
            clear_mode,
            actor_id,
            revision,
        } => match ann_scope_route(app, *scope) {
            AnnScopeRoute::Mine => {
                app.ann
                    .scene
                    .apply_clear_with_revision(*clear_mode, *actor_id, *revision);
                if *revision > app.ann.last_seen_revision {
                    app.ann.last_seen_revision = *revision;
                }
                sync_presenter_overlay(app);
            }
            AnnScopeRoute::Stale => {}
            AnnScopeRoute::Whiteboard => return false,
        },
        _ => return false,
    }
    true
}

/// Apply an `AnnotationStateBroadcast` (standalone, or the snapshot stream's
/// first frame): the authoritative active/session/presenter/allow state.
///
/// An inactive broadcast forgets everything (scene, tags, overlay, canvas
/// state). A new session starts a fresh scene in that session's scope and
/// restarts the presenter overlay so its monitor geometry is re-resolved
/// against the current share target. A presenter starts (or keeps) the Win32
/// overlay; a viewer never has one. A revoke that lands mid-stroke cancels the
/// local live stroke and says so in the viewer toolbar.
fn apply_ann_state(
    app: &mut App,
    active: bool,
    share_session: u32,
    presenter_id: u64,
    allow_viewers_annotate: bool,
    revision: u64,
    _now: u64,
) {
    ensure_ann_author(app);
    if !active {
        if app.ann.active || app.ann.overlay.is_some() || app.ann.session != 0 {
            app.ann.reset_all();
            tracing::debug!("screen annotation layer inactive; state reset");
        }
        return;
    }
    if app.ann.session != share_session {
        // A new share is a new layer: nothing from the old session may leak
        // into it, and the overlay is restarted below so its monitor rect is
        // re-resolved for the target now being shared.
        if let Some(overlay) = app.ann.overlay.take() {
            overlay.send(OverlayCommand::Shutdown);
            drop(overlay);
        }
        app.ann.begin_session(share_session);
        tracing::debug!(share_session, "screen annotation session started");
    }
    app.ann.active = true;
    app.ann.presenter_id = presenter_id;
    app.ann.allow_viewers = allow_viewers_annotate;
    app.ann
        .scene
        .apply_board_state(true, 0, 1, presenter_id, allow_viewers_annotate, revision);
    if revision > app.ann.last_seen_revision {
        app.ann.last_seen_revision = revision;
    }
    if !allow_viewers_annotate && !app.ann.is_presenter() {
        if app.ann.stroke_in_progress {
            app.ann.cancel_stroke();
            app.ann.status = Some(K::AnnDrawingDisabled);
            tracing::debug!("annotation drawing revoked mid-stroke; local stroke cancelled");
        }
        // Same reason as in `apply_ann_control`: an invisible editor must
        // not keep the keyboard suppressed.
        app.ann.text_edit = None;
    }
    if app.ann.is_presenter() {
        refresh_ann_aspect(app);
        if app.ann.overlay.is_none() {
            start_ann_overlay(app);
        }
        send_ann_pill(app);
    } else {
        if app.ann.overlay.take().is_some() {
            tracing::debug!("annotation overlay released (this client is not the presenter)");
        }
        app.ann.mode = OverlayMode::Mouse;
    }
    sync_presenter_overlay(app);
    start_wb_ticker(app);
}

/// Apply an `AnnotationControl` broadcast: the presenter's allow-viewers flag.
/// The flag is never set optimistically from the pill press; this broadcast is
/// the one authority both ends agree on.
fn apply_ann_control(app: &mut App, allow_viewers_annotate: bool) {
    app.ann.allow_viewers = allow_viewers_annotate;
    if !allow_viewers_annotate && !app.ann.is_presenter() {
        if app.ann.stroke_in_progress {
            app.ann.cancel_stroke();
            app.ann.status = Some(K::AnnDrawingDisabled);
        }
        // The inline text field is no longer rendered once drawing is
        // revoked; leaving it set would keep every keyboard shortcut
        // suppressed behind an invisible editor.
        app.ann.text_edit = None;
    }
    send_ann_pill(app);
    sync_presenter_overlay(app);
}

/// Ask the SFU for the annotation layer's state and snapshot, rate-limited to
/// one per [`crate::whiteboard::RESYNC_RATE_LIMIT_MS`] window.
fn request_ann_resync(app: &mut App, now_ms: u64) {
    if !crate::whiteboard::resync_allowed(app.ann.last_resync_ms, now_ms) {
        return;
    }
    app.ann.last_resync_ms = Some(now_ms);
    send_canvas_msg(
        app,
        &CanvasMsg::ResyncRequest {
            domain: openroom_proto::canvas::RESYNC_DOMAIN_SCREEN_ANNOTATION,
        },
    );
}

/// One chunk of an annotation snapshot: reassemble into the ann assembler (the
/// whiteboard's is untouched), then apply the whole stream on completion. The
/// ticker is the deadline's clock, exactly as for the whiteboard.
fn handle_ann_snapshot_chunk(
    app: &mut App,
    snapshot_id: u32,
    revision: u64,
    chunk_idx: u16,
    total_chunks: u16,
    payload: &[u8],
    now: u64,
) {
    if app.ann.snapshot_started_ms.is_none() {
        app.ann.snapshot_started_ms = Some(now);
        start_wb_ticker(app);
    }
    let accepted = app
        .ann
        .snapshot
        .begin(snapshot_id, revision, total_chunks)
        .and_then(|()| app.ann.snapshot.chunk(chunk_idx, payload));
    if let Err(error) = accepted {
        tracing::debug!(?error, "annotation snapshot dropped; resync requested");
        app.ann.snapshot.reset();
        app.ann.snapshot_started_ms = None;
        request_ann_resync(app, now);
        return;
    }
    if app.ann.snapshot.is_complete()
        && let Some(bytes) = app.ann.snapshot.assemble()
    {
        app.ann.snapshot_started_ms = None;
        match apply_ann_snapshot_payload(app, &bytes, now) {
            Ok(()) => {
                app.ann.snapshot.reset();
                tracing::debug!("annotation snapshot applied");
            }
            Err(error) => {
                tracing::debug!(error = %error, "annotation snapshot parse failed; resync requested");
                request_ann_resync(app, now);
            }
        }
    }
}

/// Apply one assembled annotation snapshot stream: the first frame is the
/// annotation state broadcast, every later frame an object-commit broadcast
/// in z-order (the SFU's `AnnotationRoomState::build_snapshot_stream`). Any
/// other frame refuses the whole stream.
fn apply_ann_snapshot_payload(app: &mut App, payload: &[u8], now: u64) -> Result<(), String> {
    let msgs = crate::whiteboard::parse_snapshot_stream(payload)?;
    let mut state: Option<(bool, u32, u64, bool, u64)> = None;
    let mut commits: Vec<(ObjectId, u64, u64, CanvasObjectData)> = Vec::new();
    for msg in msgs {
        match msg {
            CanvasMsg::AnnotationStateBroadcast {
                active,
                share_session,
                presenter_id,
                allow_viewers_annotate,
                revision,
            } => {
                state = Some((
                    active,
                    share_session,
                    presenter_id,
                    allow_viewers_annotate,
                    revision,
                ));
            }
            CanvasMsg::ObjectCommitBroadcast {
                scope: CanvasScope::ScreenAnnotation { .. },
                author,
                local_seq,
                z_order,
                revision,
                data,
            } => commits.push((ObjectId { author, local_seq }, z_order, revision, data)),
            other => {
                return Err(format!(
                    "unexpected message in annotation snapshot stream: {other:?}"
                ));
            }
        }
    }
    let Some((active, session, presenter_id, allow, revision)) = state else {
        return Err("annotation snapshot stream has no state frame".to_string());
    };
    apply_ann_state(app, active, session, presenter_id, allow, revision, now);
    if !active {
        // The layer is gone; its state frame already reset everything and
        // there is nothing to install.
        return Ok(());
    }
    // The stream is the whole layer, not a delta: replace the scene
    // atomically (objects, undo/redo, live strokes, lasers and author tags),
    // exactly as the whiteboard's snapshot does. Replaying the commits
    // additively would keep objects cleared while this viewer was away as
    // permanent ghosts.
    let mut newest = revision;
    let mut objects = Vec::with_capacity(commits.len());
    for (id, z_order, commit_revision, data) in commits {
        newest = newest.max(commit_revision);
        objects.push(CanvasObject {
            id,
            z_order,
            revision: commit_revision,
            data,
        });
    }
    let board = BoardState {
        revision,
        active_page: 0,
        pages: vec![objects],
    };
    if !app.ann.scene.apply_board_snapshot(board.clone()) {
        // A local optimistic commit pushed the scene past the snapshot's
        // revision; a resync is authoritative anyway, so start the layer's
        // scene fresh and install the snapshot there.
        app.ann.begin_session(session);
        app.ann
            .scene
            .apply_board_state(true, 0, 1, presenter_id, allow, revision);
        let _ = app.ann.scene.apply_board_snapshot(board);
    }
    // The core replacement cleared the scene's ephemera; the optimistic
    // commit bookkeeping is this layer's to clear.
    app.ann.pending_commits.clear();
    if newest > app.ann.last_seen_revision {
        app.ann.last_seen_revision = newest;
    }
    sync_presenter_overlay(app);
    Ok(())
}

/// One tick of the annotation clock: expire an incomplete snapshot and
/// unconfirmed optimistic commits (resyncing), prune ephemera, refresh the
/// picture aspect, and drain the overlay's event channel.
fn ann_tick_at(app: &mut App, now: u64) {
    if app.ann.take_expired_snapshot(now) {
        app.ann.snapshot.reset();
        request_ann_resync(app, now);
        tracing::debug!("annotation snapshot incomplete past its deadline; resync requested");
    }
    let expired = app.ann.expired_pending_commits(now);
    let had_expired = !expired.is_empty();
    if had_expired {
        for id in expired {
            app.ann.scene.apply_erase_broadcast(id);
            tracing::debug!(
                author = id.author,
                seq = id.local_seq,
                "optimistic annotation commit unconfirmed; rolled back"
            );
        }
        request_ann_resync(app, now);
    }
    let pruned = app.ann.scene.prune_ephemeral(now);
    if app.ann.active {
        refresh_ann_aspect(app);
    }
    poll_ann_overlay_events(app);
    if pruned || had_expired {
        sync_presenter_overlay(app);
    }
}

/// Record the shared picture's aspect from the newest Stage frame, so the
/// annotation canvas maps through the same rectangle the picture is drawn in.
/// A no-op until a picture exists.
fn refresh_ann_aspect(app: &mut App) {
    let source = app.meeting.as_ref().and_then(|meeting| {
        meeting
            .stage_tile()
            .or_else(|| meeting.local_stage())
            .map(|tile| tile.source())
    });
    if let Some((width, height)) = source
        && width > 0
        && height > 0
    {
        app.ann.screen_aspect = width as f32 / height as f32;
    }
}

/// Whether the annotation canvas is mounted over the Stage: the layer is live
/// and the Stage shows the whole picture (`Contain`), so normalised annotation
/// coordinates match the picture's rectangle. In any other fit the canvas
/// would be drawn over a cropped or panned picture and a click would land on
/// the wrong content, so it is not mounted at all.
pub(crate) fn annotation_mounted(app: &App) -> bool {
    app.ann.active
        && app
            .meeting
            .as_ref()
            .and_then(|meeting| meeting.live.as_ref())
            .is_some_and(|live| live.fit == crate::tile::Fit::Contain)
}

/// The monitor rect of the current share target, in physical pixels, for the
/// presenter overlay.
///
/// The Windows query lives in
/// [`crate::screen_overlay_win::resolve_monitor_rect`], which justifies every
/// unsafe call there; this wrapper keeps the app's default rect for platforms
/// without monitor enumeration or a failed query.
fn annotation_monitor_rect(target: &CaptureTarget) -> MonitorRect {
    crate::screen_overlay_win::resolve_monitor_rect(target)
        .unwrap_or_else(|| MonitorRect::new(0, 0, 1920, 1080, 1.0))
}

/// The participant whose reaction a broadcast names: the roster entry whose
/// proto sender id matches (this client's own roster row included), or
/// `None` when the id names nobody here — an unknown sender cannot anchor
/// a badge, so its broadcast is dropped rather than attributed by guess.
fn reaction_sender(app: &App, sender_id: u64) -> Option<&str> {
    app.roster
        .iter()
        .find(|entry| sender_id_for_participant(&entry.participant_id) == sender_id)
        .map(|entry| entry.participant_id.as_str())
        .or_else(|| {
            app.me()
                .filter(|me| sender_id_for_participant(me) == sender_id)
        })
}

/// Send the chat composer's text to the room, trimming first. Empty or
/// whitespace-only is a no-op: the server rejects it anyway, and a wasted
/// round-trip would only bounce an error back. The composer clears on send; the
/// transcript shows the server's own `chat` line when it fans back.
fn submit_chat(app: &mut App) {
    let text = app.chat_input.trim().to_string();
    if text.is_empty() {
        return;
    }
    let Some(meeting) = &app.meeting else { return };
    let Some(live) = &meeting.live else { return };
    live.handle.send(media::Command::SendChat(text));
    app.chat_input.clear();
}

// ---- files (the in-meeting file transfer) -----------------------------------

/// This client's FNV sender id, the id every file frame names it by, or
/// `None` on a synthetic grid with no seat.
fn my_file_sender_id(app: &App) -> Option<u64> {
    app.me().map(sender_id_for_participant)
}

/// The first four digest bytes as hex, for log lines that name a transfer
/// without printing the whole digest.
fn sha_prefix(sha256: &[u8; 32]) -> String {
    sha256
        .iter()
        .take(4)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Write one encoded file control message through the publisher's reliable
/// channel. A meeting with no live thread has no channel, so it is dropped
/// (the same rule reactions and canvas messages follow).
fn send_file_control(app: &App, bytes: Vec<u8>) {
    if let Some(handle) = media_handle(app) {
        handle.send(media::Command::SendFileControl(bytes));
    }
}

/// Queue one encoded file chunk for the publisher's paced `or-files` stream.
fn send_file_chunk(app: &App, bytes: Vec<u8>) {
    if let Some(handle) = media_handle(app) {
        handle.send(media::Command::SendFileChunk(bytes));
    }
}

/// Ask the SFU to replay the room's file offers (resync domain 3), rate-limited
/// to one per [`crate::whiteboard::RESYNC_RATE_LIMIT_MS`] window exactly like
/// the whiteboard and annotation resyncs.
fn request_files_resync(app: &mut App) {
    let now = reaction_now_ms();
    if !crate::whiteboard::resync_allowed(app.files.last_resync_ms, now) {
        return;
    }
    app.files.last_resync_ms = Some(now);
    send_canvas_msg(
        app,
        &CanvasMsg::ResyncRequest {
            domain: RESYNC_DOMAIN_FILES,
        },
    );
    tracing::debug!("file offers resync requested");
}

/// Offer one local file to the room. The worker hashes it first (a 50 MiB file
/// must not stall the UI thread), and its answer sends the actual offer.
fn offer_file(app: &mut App, path: PathBuf) {
    if media_handle(app).is_none() {
        tracing::debug!(path = %path.display(), "file offer ignored: no live meeting");
        return;
    }
    let raw_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = openroom_client_core::files::sanitize_filename(&raw_name);
    let mime = files_worker::mime_for_name(&name).to_string();
    tracing::debug!(path = %path.display(), name = %name, "file picked; hashing");
    if app.files.pending_offers.len() >= MAX_PENDING_OFFERS {
        let dropped = app.files.pending_offers.remove(0);
        tracing::debug!(
            path = %dropped.path.display(),
            "oldest unconfirmed file offer forgotten"
        );
    }
    app.files.pending_offers.push(PendingOffer {
        path: path.clone(),
        name,
        mime,
        size: None,
        sha256: None,
    });
    app.files
        .worker
        .send(files_worker::Command::OfferFile { path });
}

/// The display name a file offer's sender is shown under: the roster's name for
/// that id, then this meeting's own name, then a short hex id for a sender who
/// already left.
fn file_sender_name(app: &App, sender_id: u64) -> String {
    if let Some(participant) = reaction_sender(app, sender_id) {
        if let Some(entry) = app
            .roster
            .iter()
            .find(|entry| entry.participant_id == participant)
        {
            let name = entry.name.trim();
            if !name.is_empty() {
                return name.to_string();
            }
        }
        if let Some(meeting) = &app.meeting {
            let name = meeting.name.trim();
            if !name.is_empty() {
                return name.to_string();
            }
        }
    }
    format!("{:04x}", sender_id & 0xFFFF)
}

/// Hand every chunk the transfer's credits allow to the worker. One credit is
/// spent per chunk taken, so the receiver's window is what paces this.
fn serve_file_chunks(app: &mut App, transfer_id: u64) {
    let now = reaction_now_ms();
    loop {
        let chunk_idx = {
            let Some(transfer) = app.files.outgoing.get_mut(&transfer_id) else {
                break;
            };
            let Some(chunk_idx) = transfer.take_chunk_slot() else {
                break;
            };
            transfer.note_activity(now);
            chunk_idx
        };
        app.files.worker.send(files_worker::Command::ServeChunk {
            transfer_id,
            chunk_idx,
        });
    }
}

/// A localised sentence for an abort reason, stored in the catalog's failed
/// status (the catalog holds plain strings, so it is resolved once, here).
///
/// Every wire reason is mapped: the enum's ten variants each have a sentence.
/// The trailing arm exists only for a variant added later, and is unreachable
/// today (the decoder is strict, so an unknown reason byte never reaches the
/// app); it keeps a future variant's Debug name as a non-empty detail rather
/// than a blank line.
#[allow(unreachable_patterns)] // the future-variant fallback arm; see the doc above
fn file_abort_reason_text(lang: Lang, reason: FileAbortReason) -> String {
    match reason {
        FileAbortReason::Cancelled => i18n::t(lang, K::RoomFileCancelled).to_string(),
        FileAbortReason::SenderLeft => i18n::t(lang, K::RoomFileSenderLeft).to_string(),
        FileAbortReason::OfferNotFound => i18n::t(lang, K::RoomFileOfferGone).to_string(),
        FileAbortReason::Busy => i18n::t(lang, K::RoomFileBusy).to_string(),
        FileAbortReason::SourceModified => i18n::t(lang, K::RoomFileIoError).to_string(),
        FileAbortReason::HashMismatch => i18n::t(lang, K::RoomFileChecksum).to_string(),
        FileAbortReason::Backpressure => i18n::t(lang, K::RoomFileBackpressure).to_string(),
        FileAbortReason::Timeout => i18n::t(lang, K::RoomFileTimeout).to_string(),
        FileAbortReason::ProtocolError => i18n::t(lang, K::RoomFileProtocolError).to_string(),
        FileAbortReason::IoError => i18n::t(lang, K::RoomFileIoError).to_string(),
        // Every variant above is covered, so this arm is unreachable until the
        // enum grows; the function-level allow keeps the future-proof fallback
        // while the gate still denies warnings today.
        other => format!("{other:?}"),
    }
}

/// Cancel every download of `file_id` in this client's maps and in the worker,
/// marking the offer failed with `reason`.
fn abandon_incoming_for_file(app: &mut App, file_id: u64, reason: String) {
    let transfer_ids: Vec<u64> = app
        .files
        .incoming
        .iter()
        .filter(|(_, transfer)| transfer.file_id == file_id)
        .map(|(id, _)| *id)
        .collect();
    for transfer_id in transfer_ids {
        app.files.incoming.remove(&transfer_id);
        app.files.started_ms.remove(&transfer_id);
        app.files
            .worker
            .send(files_worker::Command::CancelDownload { transfer_id });
        app.files.catalog.mark_failed(file_id, reason.clone());
    }
    app.files.sync_counts();
}

/// Fold one decoded file message from the room's data channels into the file
/// state: the catalog for broadcasts, the credit machines for pulls/acks/
/// aborts/completes, and the worker for the chunk bytes.
fn handle_file_msg(app: &mut App, msg: FileMsg) {
    let now = reaction_now_ms();
    match msg {
        FileMsg::FileOfferBroadcast {
            file_id,
            sender_id,
            size_bytes,
            chunk_size: _,
            sha256,
            name,
            mime,
        } => {
            // The name is peer-chosen: the catalog holds only its sanitized
            // basename, and `dangerous` is derived from that.
            let safe_name = openroom_client_core::files::sanitize_filename(&name);
            let sender_name = file_sender_name(app, sender_id);
            let mut offer =
                FileOffer::new(file_id, sender_id, &sender_name, &safe_name, size_bytes);
            offer.mime = mime;
            offer.sha256 = sha256;
            match app.files.catalog.note_broadcast(offer) {
                Ok(is_new) => {
                    tracing::debug!(file_id, sender_id, new = is_new, "file offer catalogued")
                }
                Err(error) => {
                    tracing::debug!(file_id, sender_id, ?error, "file offer not admitted")
                }
            }
            // Our own offer coming back carries the room-wide id: bind the
            // picked path to it so a receiver's pull can be served.
            if Some(sender_id) == my_file_sender_id(app)
                && let Some(position) = app.files.pending_offers.iter().position(|pending| {
                    pending.sha256 == Some(sha256) && pending.size == Some(size_bytes)
                })
            {
                let pending = app.files.pending_offers.remove(position);
                app.files.upload_paths.insert(file_id, pending.path);
            }
        }
        FileMsg::FileWithdrawBroadcast {
            file_id,
            sender_id,
            reason,
        } => {
            match reason {
                WithdrawReason::SenderLeft => {
                    let settled = app.files.catalog.mark_sender_left(sender_id);
                    tracing::debug!(file_id, sender_id, settled, "file sender left");
                }
                WithdrawReason::WithdrawnBySender => {
                    app.files.catalog.withdraw(file_id);
                    tracing::debug!(file_id, sender_id, "file offer withdrawn");
                }
            }
            // A download of that file has no sender left; an upload of it is
            // over too (the SFU aborts both legs on a withdraw).
            let reason_text = file_abort_reason_text(app.lang, FileAbortReason::Cancelled);
            abandon_incoming_for_file(app, file_id, reason_text);
            let uploads: Vec<u64> = app
                .files
                .outgoing
                .iter()
                .filter(|(_, transfer)| transfer.file_id == file_id)
                .map(|(id, _)| *id)
                .collect();
            for transfer_id in uploads {
                app.files.outgoing.remove(&transfer_id);
                app.files.started_ms.remove(&transfer_id);
                app.files
                    .worker
                    .send(files_worker::Command::CancelUpload { transfer_id });
            }
            app.files.upload_paths.remove(&file_id);
            app.files.sync_counts();
        }
        FileMsg::FilePullStart {
            file_id,
            transfer_id,
            peer_id,
            initial_credits,
        } => {
            // A receiver wants this file: open the sending side. The SFU only
            // sends this to the offer's sender, so a miss here is defensive.
            let Some(offer) = app.files.catalog.get(file_id).cloned() else {
                send_file_control(
                    app,
                    encode_file_abort(transfer_id, peer_id, FileAbortReason::OfferNotFound),
                );
                return;
            };
            if Some(offer.sender_id) != my_file_sender_id(app)
                || app.files.outgoing.contains_key(&transfer_id)
            {
                return;
            }
            let Some(path) = app.files.upload_paths.get(&file_id).cloned() else {
                tracing::debug!(file_id, transfer_id, "file pull with no bound source");
                send_file_control(
                    app,
                    encode_file_abort(transfer_id, peer_id, FileAbortReason::OfferNotFound),
                );
                return;
            };
            let mut transfer = OutgoingTransfer::new(
                transfer_id,
                file_id,
                peer_id,
                chunk_count(offer.size_bytes),
                offer.sha256,
                now,
            );
            transfer.grant(initial_credits);
            app.files.outgoing.insert(transfer_id, transfer);
            app.files.started_ms.insert(transfer_id, now);
            app.files.sync_counts();
            app.files
                .worker
                .send(files_worker::Command::BindUpload { transfer_id, path });
            tracing::debug!(
                transfer_id,
                file_id,
                receiver_id = peer_id,
                initial_credits,
                active_uploads = app.files.uploads_active,
                "file pull started"
            );
            serve_file_chunks(app, transfer_id);
        }
        FileMsg::FileAck {
            transfer_id,
            peer_id: _,
            next_expected_chunk: _,
            grant_credits,
        } => {
            // The receiver's window: credits for the next chunks. The
            // channel is ordered, so the expected index needs no action.
            if let Some(transfer) = app.files.outgoing.get_mut(&transfer_id) {
                transfer.grant(grant_credits);
                transfer.note_activity(now);
            }
            serve_file_chunks(app, transfer_id);
        }
        FileMsg::FileAbort {
            transfer_id,
            peer_id,
            reason,
        } => {
            let outgoing = app.files.outgoing.remove(&transfer_id);
            let incoming = app.files.incoming.remove(&transfer_id);
            app.files.started_ms.remove(&transfer_id);
            if outgoing.is_some() {
                app.files
                    .worker
                    .send(files_worker::Command::CancelUpload { transfer_id });
            }
            if let Some(transfer) = &incoming {
                app.files
                    .worker
                    .send(files_worker::Command::CancelDownload { transfer_id });
                let reason_text = file_abort_reason_text(app.lang, reason);
                app.files.catalog.mark_failed(transfer.file_id, reason_text);
            }
            app.files.sync_counts();
            if outgoing.is_none() && incoming.is_none() {
                tracing::debug!(
                    transfer_id,
                    peer_id,
                    ?reason,
                    "file abort for an unknown transfer"
                );
            } else {
                tracing::debug!(transfer_id, peer_id, ?reason, "file transfer aborted");
            }
        }
        FileMsg::FileComplete {
            transfer_id,
            peer_id,
            verified_sha256,
        } => {
            let outgoing = app.files.outgoing.remove(&transfer_id);
            app.files
                .worker
                .send(files_worker::Command::CancelUpload { transfer_id });
            let elapsed_ms = app
                .files
                .started_ms
                .remove(&transfer_id)
                .map(|started| now.saturating_sub(started));
            app.files.sync_counts();
            tracing::debug!(
                transfer_id,
                peer_id,
                file_id = ?outgoing.as_ref().map(|transfer| transfer.file_id),
                sha = %sha_prefix(&verified_sha256),
                elapsed_ms = elapsed_ms.unwrap_or(0),
                "file upload complete"
            );
        }
        FileMsg::FileChunk {
            transfer_id,
            dest_peer_id,
            chunk_idx,
            is_final,
            data,
        } => {
            // The SFU relays only to the registered receiver; the id check is
            // this end's own, defensive one.
            if Some(dest_peer_id) != my_file_sender_id(app) {
                tracing::debug!(
                    transfer_id,
                    dest_peer_id,
                    "file chunk for another peer dropped"
                );
                return;
            }
            let Some(transfer) = app.files.incoming.get_mut(&transfer_id) else {
                return;
            };
            let sender_id = transfer.sender_id;
            let file_id = transfer.file_id;
            let outcome = match transfer.accept_chunk(chunk_idx, &data, is_final) {
                Ok(outcome) => {
                    transfer.note_activity(now);
                    outcome
                }
                Err(error) => {
                    // Refused chunks change no state; the ordered channel means
                    // this is a protocol fault, not loss.
                    tracing::debug!(transfer_id, chunk_idx, ?error, "file chunk refused");
                    return;
                }
            };
            // Accepted: the bytes go to the worker to be written, and the
            // window's ack goes back to the sender.
            app.files.worker.send(files_worker::Command::WriteChunk {
                transfer_id,
                chunk_idx,
                is_final,
                data,
            });
            if let Some((next_expected, grant)) = outcome.ack_due {
                send_file_control(
                    app,
                    encode_file_ack(
                        transfer_id,
                        my_file_sender_id(app).unwrap_or(0),
                        next_expected,
                        grant,
                    ),
                );
            }
            if outcome.complete {
                // Every accepted chunk noted activity, this last one too, so
                // the finalize deadline ([`FILE_FINALIZE_TIMEOUT_MS`]) starts
                // at the last byte, not at the pull.
                tracing::debug!(
                    transfer_id,
                    file_id,
                    sender_id,
                    chunk_idx,
                    "file download reached its last chunk; the worker verifies it"
                );
            }
        }
        // Client-to-SFU verbs: a client only ever receives their broadcast
        // forms, so anything here is not state to fold in.
        FileMsg::FileOfferSend { .. } | FileMsg::FileWithdraw { .. } => {
            tracing::debug!("file client verb received; ignored");
        }
    }
}

/// The file worker's answers: hashes, served chunks, download progress and
/// ends. Mirrors [`on_media`]'s role for the media thread.
fn on_files_worker(app: &mut App, event: files_worker::Event) -> Task<Message> {
    let now = reaction_now_ms();
    match event {
        files_worker::Event::OfferHashed { path, size, sha256 } => {
            let prepared = {
                let Some(pending) = app
                    .files
                    .pending_offers
                    .iter_mut()
                    .find(|pending| pending.path == path && pending.sha256.is_none())
                else {
                    tracing::debug!(path = %path.display(), "hash for a forgotten offer dropped");
                    return Task::none();
                };
                pending.size = Some(size);
                pending.sha256 = Some(sha256);
                let seq = app.files.offer_seq;
                app.files.offer_seq = app.files.offer_seq.wrapping_add(1);
                (seq, pending.name.clone(), pending.mime.clone())
            };
            let (seq, name, mime) = prepared;
            let bytes = encode_file_offer_send(seq, size, FILE_CHUNK_SIZE, sha256, &name, &mime);
            tracing::debug!(
                path = %path.display(),
                size,
                sha = %sha_prefix(&sha256),
                seq,
                "file offer sent"
            );
            send_file_control(app, bytes);
        }
        files_worker::Event::OfferFailed { path, reason } => {
            app.files
                .pending_offers
                .retain(|pending| pending.path != path || pending.sha256.is_some());
            tracing::debug!(path = %path.display(), error = %reason, "file offer failed");
        }
        files_worker::Event::ChunkReady {
            transfer_id,
            chunk_idx,
            is_final,
            data,
        } => {
            let Some(transfer) = app.files.outgoing.get(&transfer_id) else {
                return Task::none();
            };
            let dest_peer_id = transfer.receiver_id;
            let bytes = encode_file_chunk(transfer_id, dest_peer_id, chunk_idx, is_final, &data);
            tracing::debug!(
                transfer_id,
                chunk_idx,
                bytes = data.len(),
                is_final,
                "file chunk queued"
            );
            send_file_chunk(app, bytes);
        }
        files_worker::Event::UploadDone { transfer_id } => {
            tracing::debug!(transfer_id, "file upload served every chunk");
        }
        files_worker::Event::UploadFailed {
            transfer_id,
            reason,
        } => {
            let transfer = app.files.outgoing.remove(&transfer_id);
            app.files.started_ms.remove(&transfer_id);
            app.files.sync_counts();
            if transfer.is_some() {
                send_file_control(
                    app,
                    encode_file_abort(
                        transfer_id,
                        my_file_sender_id(app).unwrap_or(0),
                        FileAbortReason::IoError,
                    ),
                );
            }
            tracing::debug!(transfer_id, error = %reason, "file upload failed");
        }
        files_worker::Event::DownloadProgress {
            transfer_id,
            received,
            total,
        } => {
            if let Some(transfer) = app.files.incoming.get_mut(&transfer_id) {
                transfer.note_activity(now);
            }
            if let Some(file_id) = app
                .files
                .incoming
                .get(&transfer_id)
                .map(|transfer| transfer.file_id)
            {
                let progress = if total == 0 {
                    0.0
                } else {
                    received as f32 / total as f32
                };
                app.files.catalog.mark_progress(file_id, progress);
            }
        }
        files_worker::Event::DownloadDone {
            transfer_id,
            saved_path,
            sha256: worker_sha,
        } => {
            let Some(mut transfer) = app.files.incoming.remove(&transfer_id) else {
                return Task::none();
            };
            app.files.sync_counts();
            let elapsed_ms = app
                .files
                .started_ms
                .remove(&transfer_id)
                .map(|started| now.saturating_sub(started))
                .unwrap_or(0);
            match transfer.finalize() {
                Ok(verified) => {
                    send_file_control(
                        app,
                        encode_file_complete(
                            transfer_id,
                            my_file_sender_id(app).unwrap_or(0),
                            verified,
                        ),
                    );
                    app.files
                        .catalog
                        .mark_completed(transfer.file_id, saved_path.clone());
                    tracing::debug!(
                        transfer_id,
                        file_id = transfer.file_id,
                        sha = %sha_prefix(&verified),
                        worker_sha = %sha_prefix(&worker_sha),
                        elapsed_ms,
                        saved = %saved_path.display(),
                        "file transfer complete"
                    );
                }
                Err(error) => {
                    // The one reason core names is localised; anything else is
                    // its own diagnostic text.
                    let reason = match error {
                        IncomingError::DigestMismatch => {
                            i18n::t(app.lang, K::RoomFileChecksum).to_string()
                        }
                        other => format!("{other:?}"),
                    };
                    app.files.catalog.mark_failed(transfer.file_id, reason);
                    send_file_control(
                        app,
                        encode_file_abort(
                            transfer_id,
                            my_file_sender_id(app).unwrap_or(0),
                            FileAbortReason::HashMismatch,
                        ),
                    );
                    tracing::debug!(
                        transfer_id,
                        file_id = transfer.file_id,
                        ?error,
                        "file download's digest check failed after it was saved"
                    );
                }
            }
        }
        files_worker::Event::DownloadFailed {
            transfer_id,
            reason,
            part_deleted,
        } => {
            let transfer = app.files.incoming.remove(&transfer_id);
            app.files.started_ms.remove(&transfer_id);
            app.files.sync_counts();
            if let Some(transfer) = &transfer {
                app.files
                    .catalog
                    .mark_failed(transfer.file_id, reason.clone());
                let abort_reason = if reason.contains("checksum") {
                    FileAbortReason::HashMismatch
                } else {
                    FileAbortReason::IoError
                };
                send_file_control(
                    app,
                    encode_file_abort(
                        transfer_id,
                        my_file_sender_id(app).unwrap_or(0),
                        abort_reason,
                    ),
                );
            }
            tracing::debug!(transfer_id, error = %reason, part_deleted, "file download failed");
        }
        files_worker::Event::PartDeleted { path } => {
            tracing::debug!(path = %path.display(), "file part removed");
        }
    }
    Task::none()
}

/// How long a transfer that has already sent or received every byte may wait
/// for its last steps - the peer's `FileComplete`, or the worker's fsync and
/// rename - before it is aborted. Much longer than the mid-transfer stall
/// timeout: a 50 MiB file on a slow (or OneDrive-redirected) directory can
/// spend real time in that finalize, and it is making progress, not stalled.
const FILE_FINALIZE_TIMEOUT_MS: u64 = 120_000;

/// Whether a transfer should be aborted on the tick: the 15 s inactivity
/// stall ([`openroom_client_core::files::TRANSFER_STALL_TIMEOUT_MS`]) while
/// bytes are still moving, or [`FILE_FINALIZE_TIMEOUT_MS`] once every byte has
/// been sent/received and only the completion handshake or the worker's
/// rename is left. `last_activity_ms` is reset by the final chunk itself
/// (the send slot take, the accepted chunk), so the longer deadline starts
/// there. Pure, so both deadlines are pinned without a clock.
fn transfer_timeout_reached(fully_transferred: bool, last_activity_ms: u64, now_ms: u64) -> bool {
    let age_ms = now_ms.saturating_sub(last_activity_ms);
    let deadline_ms = if fully_transferred {
        FILE_FINALIZE_TIMEOUT_MS
    } else {
        openroom_client_core::files::TRANSFER_STALL_TIMEOUT_MS
    };
    age_ms >= deadline_ms
}

/// The stall check, run from the frame tick: a transfer that has been silent
/// past its deadline ([`transfer_timeout_reached`]) is aborted (the peer is
/// told, the worker is cancelled and a download shows failed) rather than left
/// running forever. A fully-transferred one gets the longer finalize deadline,
/// so a slow fsync and rename is never billed as a stalled transfer.
fn files_tick(app: &mut App, now_ms: u64) {
    let stalled: Vec<u64> = app
        .files
        .outgoing
        .iter()
        .filter(|(_, transfer)| {
            transfer_timeout_reached(transfer.is_complete(), transfer.last_activity_ms, now_ms)
        })
        .map(|(id, _)| *id)
        .collect();
    for transfer_id in stalled {
        let Some(transfer) = app.files.outgoing.remove(&transfer_id) else {
            continue;
        };
        app.files.started_ms.remove(&transfer_id);
        app.files
            .worker
            .send(files_worker::Command::CancelUpload { transfer_id });
        send_file_control(
            app,
            encode_file_abort(
                transfer_id,
                my_file_sender_id(app).unwrap_or(0),
                FileAbortReason::Timeout,
            ),
        );
        tracing::debug!(
            transfer_id,
            file_id = transfer.file_id,
            receiver_id = transfer.receiver_id,
            "file upload timed out"
        );
    }
    let stalled: Vec<u64> = app
        .files
        .incoming
        .iter()
        .filter(|(_, transfer)| {
            // Every declared byte received: the worker is verifying and
            // renaming, so only the longer finalize deadline applies.
            transfer_timeout_reached(
                transfer.received_bytes == transfer.declared_size,
                transfer.last_activity_ms,
                now_ms,
            )
        })
        .map(|(id, _)| *id)
        .collect();
    for transfer_id in stalled {
        let Some(transfer) = app.files.incoming.remove(&transfer_id) else {
            continue;
        };
        app.files.started_ms.remove(&transfer_id);
        app.files
            .worker
            .send(files_worker::Command::CancelDownload { transfer_id });
        send_file_control(
            app,
            encode_file_abort(
                transfer_id,
                my_file_sender_id(app).unwrap_or(0),
                FileAbortReason::Timeout,
            ),
        );
        let reason = i18n::t(app.lang, K::RoomFileTimeout).to_string();
        app.files.catalog.mark_failed(transfer.file_id, reason);
        tracing::debug!(
            transfer_id,
            file_id = transfer.file_id,
            sender_id = transfer.sender_id,
            "file download timed out"
        );
    }
    app.files.sync_counts();
}

/// The Download control: start a pull of `file_id` with the full initial credit
/// window, and open the worker's part file.
fn file_download(app: &mut App, file_id: u64) {
    let Some(offer) = app.files.catalog.get(file_id).cloned() else {
        return;
    };
    if !matches!(offer.status, OfferStatus::Available) {
        return;
    }
    if Some(offer.sender_id) == my_file_sender_id(app) {
        return;
    }
    if media_handle(app).is_none()
        || app.files.downloads_active >= MAX_CONCURRENT_DOWNLOADS_PER_RECEIVER
    {
        return;
    }
    // The `or-files` channel must be open before a pull is worth asking for:
    // without it the sender's chunks have nowhere to arrive. The card stays
    // Available and a one-line reason says why the press did nothing.
    if !app.data_channels_ready.2 {
        app.files.notice = Some(i18n::t(app.lang, K::RoomFileChannelNotReady).to_string());
        tracing::debug!(
            file_id,
            "file download refused: the files channel is not open"
        );
        return;
    }
    if !app.files.catalog.mark_downloading(file_id) {
        return;
    }
    app.files.notice = None;
    let now = reaction_now_ms();
    let transfer_id = app.files.next_transfer_id();
    app.files.incoming.insert(
        transfer_id,
        IncomingTransfer::new(
            transfer_id,
            file_id,
            offer.sender_id,
            offer.size_bytes,
            offer.sha256,
            now,
        ),
    );
    app.files.started_ms.insert(transfer_id, now);
    app.files.sync_counts();
    send_file_control(
        app,
        encode_file_pull_start(
            file_id,
            transfer_id,
            my_file_sender_id(app).unwrap_or(0),
            MAX_CREDITS_PER_TRANSFER,
        ),
    );
    app.files.worker.send(files_worker::Command::StartDownload {
        transfer_id,
        file_id,
        sender_id: offer.sender_id,
        size: offer.size_bytes,
        sha256: offer.sha256,
        name: offer.name.clone(),
        dir: files_worker::download_dir(),
    });
    tracing::debug!(
        transfer_id,
        file_id,
        sender_id = offer.sender_id,
        size = offer.size_bytes,
        active_downloads = app.files.downloads_active,
        "file download requested"
    );
}

/// The Cancel control: abort the download of `file_id`, cancel the worker's
/// part file and mark the offer failed.
fn file_cancel(app: &mut App, file_id: u64) {
    let Some(transfer_id) = app
        .files
        .incoming
        .iter()
        .find(|(_, transfer)| transfer.file_id == file_id)
        .map(|(id, _)| *id)
    else {
        return;
    };
    app.files.incoming.remove(&transfer_id);
    app.files.started_ms.remove(&transfer_id);
    app.files.sync_counts();
    send_file_control(
        app,
        encode_file_abort(
            transfer_id,
            my_file_sender_id(app).unwrap_or(0),
            FileAbortReason::Cancelled,
        ),
    );
    app.files
        .worker
        .send(files_worker::Command::CancelDownload { transfer_id });
    let reason = i18n::t(app.lang, K::RoomFileCancelled).to_string();
    app.files.catalog.mark_failed(file_id, reason);
    tracing::debug!(transfer_id, file_id, "file download cancelled by the user");
}

/// The Withdraw control on this client's own offer: tell the room, mark the
/// catalog entry withdrawn, and cancel every upload of it.
fn file_withdraw(app: &mut App, file_id: u64) {
    let mine = app
        .files
        .catalog
        .get(file_id)
        .is_some_and(|offer| Some(offer.sender_id) == my_file_sender_id(app));
    if !mine {
        return;
    }
    send_file_control(app, encode_file_withdraw(file_id));
    app.files.catalog.withdraw(file_id);
    app.files.upload_paths.remove(&file_id);
    let transfer_ids: Vec<u64> = app
        .files
        .outgoing
        .iter()
        .filter(|(_, transfer)| transfer.file_id == file_id)
        .map(|(id, _)| *id)
        .collect();
    for transfer_id in transfer_ids {
        app.files.outgoing.remove(&transfer_id);
        app.files.started_ms.remove(&transfer_id);
        app.files
            .worker
            .send(files_worker::Command::CancelUpload { transfer_id });
    }
    app.files.sync_counts();
    tracing::debug!(file_id, "file offer withdrawn by the user");
}

/// Forget the room's presence: the meeting it belonged to is over. The panel and
/// its unread badge go with it, and the next meeting starts on a clean roster.
fn clear_presence(app: &mut App) {
    app.roster.clear();
    app.chat.clear();
    app.hand_raised = false;
    app.server_hand = false;
    app.chat_unread = 0;
    app.chat_input.clear();
    app.chat_seen = ChatSeen::Uninitialized;
    app.room_locked = false;
    app.remove_pending = None;
    app.moderation_notice = None;
    app.reaction_overlay.clear();
    app.reaction_ticker = None;
    app.reactions_picker_open = false;
    app.data_channels_ready = (false, false, false);
    app.wb = WbState::default();
    // Drops a presenter overlay (its handle's Drop shuts the thread down) and
    // forgets the annotation layer with the room it belonged to.
    app.ann = AnnState::default();
    // The pen's layers belonged to the meeting, not to the app: a new room
    // starts with a clean dock in its home position, and any drag in flight
    // (dock or annotation bar) goes with it.
    app.pen = PenState::default();
    app.ann_drag = None;
    // The fullscreen Stage HUD is removed with the room; its MouseArea exit
    // never arrives, so clear any hover before the next fullscreen entry.
    app.stage_hud.reset();
    // Leaving the room clears where the annotation bar was dragged, so the
    // next room opens it at the default seat again.
    app.ann_bar_place = Default::default();
    // Cancels every running transfer in the worker and forgets the offer
    // catalog with the room it belonged to.
    app.files.reset();
}

/// Close the share picker and forget any tab scan still in flight for it:
/// a late ShareTabsReady landing after the close clears no loading line
/// over a closed panel.
pub(crate) fn close_share_picker(app: &mut App) {
    app.share_picker_open = false;
    app.share_tabs_loading = false;
    app.share_tabs_gen = app.share_tabs_gen.wrapping_add(1);
}

/// The screen-share control: stop a live share at once, or - when idle -
/// enumerate the displays and windows and open the picker, so a press never
/// auto-starts the one display a laptop happens to have. A chosen row is what
/// flips the switch the send thread reads.
///
/// A meeting with no screen m-line gets a `control:false` reply: the control
/// stays pressable and a press raises the transient `RoomShareUnavailable`
/// notice (6 s auto-dismiss) instead of a dead button or permanent status line.
/// The command names the *new* state from the last report, so a double press
/// cannot land twice in one direction; the thread answers with an
/// `Event::Screen` either way, which is what keeps the label and the capture
/// from disagreeing.
fn toggle_share(app: &mut App) -> Task<Message> {
    let Some(screen) = app.screen_share.as_ref() else {
        return Task::none();
    };
    let (claiming, control, sharing) = (screen.claiming, screen.control, screen.sharing);
    // A claim in flight is already the command this press would send; a second
    // one would queue behind the first and cannot cancel it, so the press is
    // refused until the thread answers (the dock disables the button too).
    if claiming {
        return Task::none();
    }
    // A meeting with no screen source: the dock's control stays pressable so a
    // press answers with the transient "sharing unavailable" notice instead of
    // a silently dead button or a permanent status line. Done before borrowing
    // the live session (show_notice takes `&mut App`).
    if !control {
        let heading = i18n::t(app.lang, K::RoomShareUnavailable).to_string();
        app.show_notice(Notice {
            heading,
            detail: None,
            retryable: false,
        });
        return Task::none();
    }
    let Some(meeting) = &app.meeting else {
        return Task::none();
    };
    let Some(live) = &meeting.live else {
        return Task::none();
    };
    // A share start already in flight (its restore/foreground chain or its
    // affinity reply is outstanding) is the command this press would send
    // again; refuse it the same way until the thread answers.
    if app.pending_capture_target.is_some() {
        return Task::none();
    }
    // A live share's press is the stop, exactly as before. The capture
    // intent ends here, so the exclusion sync that follows the reply
    // clears the window's exclusion instead of re-asserting it.
    if sharing {
        live.handle.send(media::Command::SetScreen {
            on: false,
            target: app.share_target.clone(),
        });
        app.share_capture_intent = false;
        app.pending_capture_target = None;
        invalidate_share_start(app);
        return Task::none();
    }
    // Idle: enumerate the displays and windows and open the picker. A press
    // never auto-starts the one display a laptop happens to have, so a share
    // always begins from an explicit choice. Opening the picker ends any
    // push-to-talk: a held Space must not leave the mic open while the pointer
    // is choosing a screen.
    app.share_targets = openroom_client_media::screen_source::ScreenSource::targets();
    app.share_picker_open = true;
    // Only one overlay is up at a time.
    app.devices_open = false;
    app.settings_open = false;
    app.reactions_picker_open = false;
    let _ = on_ptt_release(app);
    // The browser-tab scan runs beside the enumeration just done: the
    // picker opens at once and its tab section fills in when the scan
    // lands (ShareTabsReady), rather than blocking the press on a walk.
    spawn_share_tab_scan(app)
}

/// Re-enumerate the picker's targets for its Refresh: the displays and
/// windows are re-read synchronously (the call the picker open already
/// makes), the current choice is kept when it survived, and a fresh
/// browser-tab scan is spawned for the new window list.
fn refresh_share_targets(app: &mut App) -> Task<Message> {
    app.share_targets = openroom_client_media::screen_source::ScreenSource::targets();
    // While a start is in flight the chosen target is load-bearing: the
    // affinity reply compares the pending target against it before
    // sending SetScreen, so a refresh that re-picked a different row
    // would swallow the start. Keep the choice until the start lands.
    if app.pending_capture_target.is_none()
        && app.active_share_start_id.is_none()
        && !app
            .share_targets
            .iter()
            .any(|(target, _)| target == &app.share_target)
    {
        app.share_target = app
            .share_targets
            .first()
            .map(|(target, _)| target.clone())
            .unwrap_or(CaptureTarget::Primary);
    }
    spawn_share_tab_scan(app)
}

/// Spawn the picker's browser-tab scan for the windows just enumerated.
/// The UIA walk blocks its caller, so it runs on its own thread behind a
/// oneshot: the UI thread only ever awaits the channel. The scan's input
/// is each window row's (hwnd, title, process_name, class_name) facts;
/// the media side filters out every non-browser window before walking.
fn spawn_share_tab_scan(app: &mut App) -> Task<Message> {
    let meta: Vec<(u64, String, String, String)> = app
        .share_targets
        .iter()
        .filter_map(|(target, label)| match (target, label) {
            (
                CaptureTarget::Window {
                    hwnd,
                    process_name,
                    class_name,
                    ..
                },
                TargetLabel::Window { title, .. },
            ) => Some((
                *hwnd,
                title.clone(),
                process_name.clone(),
                class_name.clone(),
            )),
            _ => None,
        })
        .collect();
    app.share_tabs_loading = true;
    app.share_tabs_gen = app.share_tabs_gen.wrapping_add(1);
    let tabs_gen = app.share_tabs_gen;
    Task::perform(
        async move {
            let (tx, rx) = iced::futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let tabs = openroom_client_media::window_tabs::enumerate_browser_tabs(&meta);
                let _ = tx.send(tabs);
            });
            rx.await.unwrap_or_default()
        },
        move |tabs| Message::ShareTabsReady(tabs_gen, tabs),
    )
}

/// The system-audio side of the dock's share cue: flip the preference and, with
/// a live thread running, tell it at once. The thread's `Event::ShareAudio`
/// reply is what the dock draws, so the press is optimistic only until it lands.
fn toggle_share_audio(app: &mut App) -> Task<Message> {
    app.share_audio_enabled = !app.share_audio_enabled;
    if let Some(handle) = media_handle(app) {
        handle.send(media::Command::SetShareAudio(app.share_audio_enabled));
    }
    Task::none()
}

/// The live meeting's media handle, cloned so a caller can send a command
/// without holding a borrow of `app`.
pub(crate) fn media_handle(app: &App) -> Option<media::Handle> {
    app.meeting
        .as_ref()?
        .live
        .as_ref()
        .map(|live| live.handle.clone())
}

/// Send one host/co-host moderation call. As on the media-start path, the seat's
/// credential is rewrapped in a [`Secret`] before it crosses to the worker, so
/// it never travels as a bare string; a pending removal confirmation is
/// dismissed first, because the press that sends an action is the one that
/// answers it.
fn moderate(app: &mut App, action: net::ModAction) {
    app.remove_pending = None;
    app.moderation_notice = None;
    let JoinPhase::Seated(seat) = &app.phase else {
        return;
    };
    let Some(net) = &app.net else {
        return;
    };
    net.send(net::Command::Moderate {
        room_id: seat.room_id.clone(),
        token: Secret::new(seat.token.expose()),
        action,
    });
}

/// Whether a device modal can open: some thread is up to receive the picks. The
/// modal is shared by the meeting and the pre-join lobby, so either the meeting's
/// media handle or the lobby's preview makes it reachable.
fn has_device_target(app: &App) -> bool {
    media_handle(app).is_some() || app.lobby.is_some()
}

/// Open the pre-join lobby's local preview. The camera source is the
/// environment's, so a build with no backend passes `Source::None` and the
/// preview shows the placeholder rather than failing. Any preview already up is
/// released first, so the screen holds exactly one.
fn start_lobby(app: &mut App) {
    stop_lobby(app);
    app.lobby = Some(lobby::Handle::start(
        lobby::Config {
            cam: app.prejoin.cam,
            mic_muted: !app.prejoin.mic,
            mic: app.mic_device.clone(),
            speaker: app.speaker_device.clone(),
            camera: app.camera_device.clone(),
        },
        crate::camera::source_from_env(),
    ));
}

/// Release the lobby preview's devices, bounded, and forget it. A no-op when no
/// preview is running. The meeting handoff stops the preview through
/// [`lobby::handoff`], not here, so the stop-before-start order stays in one
/// place.
fn stop_lobby(app: &mut App) {
    if let Some(preview) = app.lobby.take() {
        preview.stop(crate::camera::SHUTDOWN_BOUND);
    }
    app.lobby_camera = None;
    app.lobby_speaker = None;
}

/// The pre-join lobby's answers. The same shapes the media thread reports, so
/// the shared device modal and the preview read one vocabulary.
fn on_lobby(app: &mut App, event: lobby::Event) {
    match event {
        lobby::Event::Devices(inventory) => app.devices = inventory,
        lobby::Event::Camera(state) => app.lobby_camera = Some(state),
        lobby::Event::DeviceNotice {
            kind,
            reason,
            selection,
        } => {
            app.device_notice = Some((kind, reason));
            // A notice that carries the selection now in force corrects the
            // modal's tick: a switch that fell back must not leave the row
            // showing a device that is not open. A camera notice carries none.
            if let Some(sel) = selection {
                match kind {
                    DeviceKind::Mic => app.mic_device = sel,
                    DeviceKind::Speaker => app.speaker_device = sel,
                    DeviceKind::Camera => {}
                }
            }
        }
        lobby::Event::SpeakerTest(result) => app.lobby_speaker = Some(result),
        lobby::Event::Stopped => {}
    }
}

/// The meeting header's device control: open the device modal, re-enumerating
/// the machine's devices off the UI thread, or close it. Opening it ends any
/// push-to-talk — a held Space must not talk while the pointer picks a device —
/// and closes the share picker, so only one overlay is ever up.
fn toggle_devices(app: &mut App) {
    if app.devices_open {
        app.devices_open = false;
        return;
    }
    if !has_device_target(app) {
        return;
    }
    close_share_picker(app);
    app.reactions_picker_open = false;
    // The settings overlay is the other modal: opening this one closes it,
    // exactly as opening it closes this one (see toggle_settings).
    app.settings_open = false;
    let _ = on_ptt_release(app);
    app.device_notice = None;
    app.devices_open = true;
    refresh_devices(app);
}

/// The settings overlay's control: open the overlay or close it. Mirrors
/// toggle_devices: opening it ends any push-to-talk and closes the other
/// overlays (the device modal and the share picker), so only one is ever
/// up; a second press closes it. Reachable only where a device target is
/// up (the lobby preview or a live meeting), the same rule the modal uses.
fn toggle_settings(app: &mut App) {
    if app.settings_open {
        app.settings_open = false;
        return;
    }
    if !has_device_target(app) {
        return;
    }
    app.devices_open = false;
    app.reactions_picker_open = false;
    close_share_picker(app);
    let _ = on_ptt_release(app);
    app.settings_open = true;
}

/// Write the settings file. A failed write keeps the in-memory choice (the
/// toggle has already applied it) and warns once per attempt, rather than
/// rolling the user's press back over a filesystem problem.
fn persist_settings(app: &App) {
    if let Err(e) = crate::settings::save(&app.settings_path, &app.settings) {
        tracing::warn!(
            error = %e,
            path = %app.settings_path.display(),
            "settings save failed; the choice is kept in memory only"
        );
    }
}

/// The settings overlay's AEC checkbox. The flag store reaches the send
/// thread's wrapper on its next frame; persisted here so the next launch
/// seeds from it (where an environment setting still re-wins). The
/// meeting's echo warning follows the same press: off reads as the
/// headset-only opt-out, on restores a cancelling choice (keeping nlms
/// when that is what this meeting opened with).
fn set_aec(app: &mut App, on: bool) {
    app.settings.aec3_enabled = on;
    app.aec_session_override = Some(on);
    persist_settings(app);
    if let Some(handle) = media_handle(app) {
        handle.set_aec_enabled(on);
        tracing::info!(
            "audio dsp toggled aec3={} rnnoise={}",
            handle
                .aec_enabled()
                .load(std::sync::atomic::Ordering::Relaxed),
            handle
                .ns_enabled()
                .load(std::sync::atomic::Ordering::Relaxed)
        );
    }
    if let Some(meeting) = &mut app.meeting {
        meeting.aec = if on {
            if meeting.aec.cancels_echo() {
                meeting.aec
            } else {
                media::AecChoice::Aec3
            }
        } else {
            media::AecChoice::HeadsetOnly
        };
    }
}

/// The settings overlay's NS checkbox, applied like the AEC one.
fn set_ns(app: &mut App, on: bool) {
    app.settings.rnnoise_enabled = on;
    app.ns_session_override = Some(on);
    persist_settings(app);
    if let Some(handle) = media_handle(app) {
        handle.set_ns_enabled(on);
        tracing::info!(
            "audio dsp toggled aec3={} rnnoise={}",
            handle
                .aec_enabled()
                .load(std::sync::atomic::Ordering::Relaxed),
            handle
                .ns_enabled()
                .load(std::sync::atomic::Ordering::Relaxed)
        );
    }
}

/// The settings overlay's hardware-encode radio. The stored code reaches
/// the screen send loop on its next frame (it recreates the encoder then);
/// persisted here for the next launch, where OPENROOM_HW_VIDEO re-wins if set.
fn set_hw_encode(app: &mut App, choice: HwEncodeChoice) {
    app.settings.hw_video_policy = choice;
    app.hw_session_override = Some(choice);
    persist_settings(app);
    if let Some(handle) = media_handle(app) {
        handle.set_hw_encode(choice);
    }
}
/// Ask the active thread to re-enumerate the machine's devices: the meeting's
/// media thread, or the pre-join lobby's preview. A no-op when neither is up.
fn refresh_devices(app: &mut App) {
    if let Some(handle) = media_handle(app) {
        handle.refresh_devices();
    } else if let Some(lobby) = &app.lobby {
        lobby.send(lobby::Command::RefreshDevices);
    }
}

/// Apply a chosen device. The active thread — the meeting's media thread, or the
/// pre-join lobby's preview — performs the switch; this records the pick so the
/// modal can mark the row, and clears the fallback line a previous pick raised.
fn pick_device(app: &mut App, kind: DeviceKind, sel: DeviceSelection) {
    match media_handle(app) {
        Some(handle) => match kind {
            DeviceKind::Mic => handle.switch_mic(sel.clone()),
            DeviceKind::Speaker => handle.switch_speaker(sel.clone()),
            DeviceKind::Camera => handle.switch_camera(sel.clone()),
        },
        None => {
            let Some(lobby) = &app.lobby else {
                return;
            };
            match kind {
                DeviceKind::Mic => lobby.send(lobby::Command::SwitchMic(sel.clone())),
                DeviceKind::Speaker => lobby.send(lobby::Command::SwitchSpeaker(sel.clone())),
                DeviceKind::Camera => lobby.send(lobby::Command::SwitchCamera(sel.clone())),
            }
        }
    }
    match kind {
        DeviceKind::Mic => app.mic_device = sel,
        DeviceKind::Speaker => app.speaker_device = sel,
        DeviceKind::Camera => app.camera_device = sel,
    }
    // The pick is also the persisted one: remember its id (None for the OS
    // default) so the next launch opens on it. Written after the field
    // assignment above, from the field, so a pick that fell back at open
    // still records what the user chose — the modal's own tick is corrected
    // by the switch's notice, as before.
    match kind {
        DeviceKind::Mic => app.settings.microphone = app.mic_device.id().map(str::to_string),
        DeviceKind::Speaker => app.settings.speaker = app.speaker_device.id().map(str::to_string),
        DeviceKind::Camera => app.settings.camera = app.camera_device.id().map(str::to_string),
    }
    persist_settings(app);
    app.device_notice = None;
}

/// Whether an idle meeting could start a share right now: a screen m-line is
/// offered and no share is starting or live. Pure so the picker's choice and
/// the control share one rule.
fn share_can_start(app: &App) -> bool {
    app.screen_share
        .as_ref()
        .is_some_and(|screen| screen.control && !screen.claiming && !screen.sharing)
}

/// The command that starts a share on the target the picker chose, or `None`
/// when none may start. Split out as a value so what is dispatched is a thing a
/// test can read, with no media thread behind it.
fn share_start_command(app: &App) -> Option<media::Command> {
    share_can_start(app).then_some(media::Command::SetScreen {
        on: true,
        target: app.share_target.clone(),
    })
}

/// The system-audio command a share start dispatches before the screen start,
/// or `None` when there is no live handle to receive it. Split out as a value so
/// what is dispatched is a thing a test can read, the same way
/// [`share_start_command`] is.
fn share_audio_command(app: &App) -> Option<media::Command> {
    media_handle(app)?;
    Some(media::Command::SetShareAudio(app.share_audio_enabled))
}

/// Start a share on the chosen target. The picker row is already recorded
/// and the picker closed by the StartShare arm; this only sequences the
/// start, and is a no-op when a share is already starting or live so a
/// stale choice cannot queue a second start.
///
/// A monitor (or whole-screen) target goes straight to begin_capture: no
/// window of this client covers another display, and there is nothing to
/// bring to the front. A window or browser-tab target first asks whether
/// this window is maximized (SelfMaximized): a fullscreen or maximized
/// Stage would cover the shared window from its first frame, so the reply
/// handler restores the window, and only then does the foreground chain
/// raise the shared window (and, for a tab share, activate its tab in it)
/// and hand over to begin_capture.
fn start_share(app: &mut App) -> Task<Message> {
    // Stage arbiter: a share and the whiteboard never hold the stage at
    // once, so starting a share closes the board first (the SFU also closes
    // it server-side on a share start; this keeps the local mirror honest
    // in the same beat).
    if app.wb.open {
        send_canvas_msg(
            app,
            &CanvasMsg::BoardControl {
                action: BoardAction::Close,
            },
        );
        app.wb.open = false;
        app.wb.text_edit = None;
        crate::whiteboard::cancel_drawing(&mut app.wb);
        tracing::debug!("whiteboard closed for share start");
    }
    let target = app.share_target.clone();
    match target {
        CaptureTarget::Window { .. } | CaptureTarget::BrowserTab { .. } => {
            if share_audio_command(app).is_none() || !share_can_start(app) {
                return Task::none();
            }
            // Record the in-flight start: the SelfMaximized reply reads
            // the target from here, and BeginCapture re-records it before
            // the affinity reply spends it on the SetScreen send. The id
            // stamps every reply of this chain; leave/stop between steps
            // invalidates it and the rest of the chain is dropped.
            let id = allocate_share_start(app);
            app.pending_capture_target = Some(target);
            self_maximized_task(id)
        }
        _ => {
            let id = allocate_share_start(app);
            begin_capture(app, id, target, None)
        }
    }
}

/// Begin the capture on target, at the end of every start path: the
/// system-audio preference goes first (so the capture begins with the
/// right audio side), then the capture intent is set and the window's
/// capture exclusion is issued. The SetScreen command itself is held
/// until the affinity task replies (CaptureExcluded), so the exclusion
/// is applied before the capture opens rather than after its first
/// frames. A no-op that clears the pending start when no share may
/// start any more (the meeting left, the thread gone).
fn begin_capture(
    app: &mut App,
    id: u64,
    target: CaptureTarget,
    activation: Option<Result<&'static str, String>>,
) -> Task<Message> {
    if !share_start_is_current(app, id) {
        return Task::none();
    }
    if let (
        CaptureTarget::BrowserTab {
            browser_name,
            tab_title,
            ..
        },
        Some(outcome),
    ) = (&target, &activation)
    {
        match outcome {
            Ok(method) => tracing::info!(
                browser = %browser_name,
                tab = %tab_title,
                method = %method,
                ok = true,
                "browser tab activation"
            ),
            Err(error) => tracing::info!(
                browser = %browser_name,
                tab = %tab_title,
                method = "none",
                ok = false,
                error = %error,
                "browser tab activation"
            ),
        }
    }
    let Some(audio) = share_audio_command(app) else {
        app.pending_capture_target = None;
        app.share_capture_intent = false;
        invalidate_share_start(app);
        return Task::none();
    };
    // Record the target before building SetScreen from it: building the
    // command from a stale share_target while pending the chosen one
    // would let the affinity reply's target == share_target check
    // swallow the send.
    app.share_target = target.clone();
    let Some(command) = share_start_command(app) else {
        app.pending_capture_target = None;
        app.share_capture_intent = false;
        invalidate_share_start(app);
        return Task::none();
    };
    let media::Command::SetScreen {
        target: start_target,
        ..
    } = command
    else {
        app.pending_capture_target = None;
        app.share_capture_intent = false;
        invalidate_share_start(app);
        return Task::none();
    };
    let Some(handle) = media_handle(app) else {
        app.pending_capture_target = None;
        app.share_capture_intent = false;
        invalidate_share_start(app);
        return Task::none();
    };
    handle.send(audio);
    app.pending_capture_target = Some(start_target);
    app.share_capture_intent = true;
    match sync_capture_exclusion_gate_inner(app, crate::affinity::share_exclude_self_enabled()) {
        Some(task) => task,
        None => {
            // The wanted exclusion is already applied (or the gate-off
            // one-shot already spent): no CaptureExcluded reply will ever
            // arrive, so dispatch SetScreen directly instead of leaving
            // the pending capture hanging.
            if let Some(pending) = app.pending_capture_target.take()
                && pending == app.share_target
                && share_can_start(app)
            {
                handle.send(media::Command::SetScreen {
                    on: true,
                    target: pending,
                });
            }
            Task::none()
        }
    }
}

/// Whether a share start actually restored this window from
/// fullscreen or OS-maximized — the only case the restore is worth
/// an INFO line (see `on_self_maximized`). Pure, beside
/// `affinity::exclude_active_for`, so the gate is pinned by a test.
fn auto_restore_logged_at_info(was_fullscreen: bool, was_maximized: bool) -> bool {
    was_fullscreen || was_maximized
}

/// The SelfMaximized reply: this window's maximized state, asked by
/// start_share before a window/tab capture. Record it, give the window
/// back (exit fullscreen, un-maximize) when either is in force, and only
/// then run the foreground chain — the batch is chained, not mapped, so
/// the chain's stream starts after every restore action has been handed
/// to the runtime. (A then continuation would never fire here: then
/// only runs on a task Output, and the window effect tasks that make up
/// the batch produce none.)
fn on_self_maximized(app: &mut App, id: u64, maximized: bool) -> Task<Message> {
    if !share_start_is_current(app, id) {
        return Task::none();
    }
    app.window_maximized = maximized;
    let Some(target) = app.pending_capture_target.clone() else {
        return Task::none();
    };
    if !matches!(
        target,
        CaptureTarget::Window { .. } | CaptureTarget::BrowserTab { .. }
    ) {
        return Task::none();
    }
    let was_fullscreen = app.window_fullscreen;
    let was_maximized = app.window_maximized;
    if auto_restore_logged_at_info(was_fullscreen, was_maximized) {
        tracing::info!(
            was_fullscreen = was_fullscreen,
            was_maximized = was_maximized,
            "auto-restored self window before share"
        );
    } else {
        tracing::debug!(
            was_fullscreen = was_fullscreen,
            was_maximized = was_maximized,
            "auto-restored self window before share"
        );
    }
    let restore = restore_windowed(app);
    let unmaximize = if maximized {
        app.window_maximized = false;
        iced::window::latest().and_then(|id| iced::window::maximize::<Message>(id, false))
    } else {
        Task::none()
    };
    Task::batch([restore, unmaximize]).chain(foreground_task(target, id))
}

/// Bring the shared window to the front (and, for a tab share, activate
/// its tab in it) on a background thread, then hand over to begin_capture
/// with the activation verdict. The tab's identity (runtime id, index,
/// title) is carried on the target itself from enumeration, so activation
/// uses it directly: no re-derivation from share_tabs by title, which
/// could pick a same-titled tab and goes stale if the scan is refreshed
/// or emptied between the pick and this chain (the carried fields are
/// the fallback then, and always). activate_browser_tab's pick order
/// (runtime id, then index, then title) makes the title only the last
/// resort, when the runtime id is empty and the index no longer matches.
fn foreground_task(target: CaptureTarget, id: u64) -> Task<Message> {
    let hwnd = match &target {
        CaptureTarget::Window { hwnd, .. } | CaptureTarget::BrowserTab { hwnd, .. } => *hwnd,
        _ => return Task::none(),
    };
    let tab_activation: Option<(Vec<i32>, usize, String)> = match &target {
        CaptureTarget::BrowserTab {
            runtime_id,
            tab_index,
            tab_title,
            ..
        } => Some((runtime_id.clone(), *tab_index, tab_title.clone())),
        _ => None,
    };
    Task::perform(
        async move {
            let (tx, rx) = iced::futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                openroom_client_media::window_tabs::bring_window_to_front(hwnd);
                let outcome = tab_activation.map(|(runtime_id, tab_index, tab_title)| {
                    std::thread::sleep(Duration::from_millis(40));
                    openroom_client_media::window_tabs::activate_browser_tab(
                        hwnd,
                        &runtime_id,
                        tab_index,
                        &tab_title,
                    )
                });
                let _ = tx.send(outcome);
            });
            rx.await.unwrap_or(None)
        },
        move |outcome| Message::BeginCapture(id, target.clone(), outcome),
    )
}

/// The tab-lock identity for a share target: only a browser tab carries one,
/// built from the target the picker chose (its runtime id from enumeration,
/// so a non-empty id locks by runtime id and an empty one falls back to the
/// tab title). Pure apart from the pid lookup, so the mapping is unit-tested
/// without a window.
fn tab_lock_identity_for(
    target: &CaptureTarget,
) -> Option<openroom_client_media::window_tabs::TabLockIdentity> {
    match target {
        CaptureTarget::BrowserTab {
            hwnd,
            browser_name,
            tab_title,
            runtime_id,
            ..
        } => Some(openroom_client_media::window_tabs::TabLockIdentity::new(
            *hwnd,
            openroom_client_media::window_tabs::pid_for_hwnd(*hwnd),
            browser_name,
            tab_title,
            runtime_id.clone(),
        )),
        _ => None,
    }
}

/// Return-to-shared-tab: reactivate the paused share's tab in its browser
/// on a background thread, mirroring foreground_task's oneshot shape. The
/// attempt's outcome is logged where it happens; the reply message only
/// proves the attempt finished.
fn return_to_shared_tab_task(app: &App) -> Task<Message> {
    let Some(identity) = tab_lock_identity_for(&app.share_target) else {
        return Task::none();
    };
    Task::perform(
        async move {
            let (tx, rx) = iced::futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                let ok = openroom_client_media::window_tabs::reactivate_locked_tab(&identity);
                tracing::info!(ok = ok, "return to shared tab requested");
                let _ = tx.send(ok);
            });
            rx.await.unwrap_or(false)
        },
        move |_outcome| Message::TabReturnAttempted,
    )
}
/// Ask the window thread whether this window is maximized, for the
/// window/tab share start. Off the Windows capture build there is no
/// maximized state to restore, so the reply is simply false.
#[cfg(all(target_os = "windows", feature = "screen-wgc"))]
fn self_maximized_task(share_id: u64) -> Task<Message> {
    use iced::window::raw_window_handle::RawWindowHandle;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::IsZoomed;

    iced::window::latest().then(move |id| match id {
        Some(id) => iced::window::run(id, |window| {
            let Ok(handle) = window.window_handle() else {
                return false;
            };
            let RawWindowHandle::Win32(win) = handle.as_raw() else {
                return false;
            };
            let hwnd = win.hwnd.get() as HWND;
            // SAFETY: hwnd is this process's own top-level window, taken
            // from the live handle iced just resolved on the window
            // thread; IsZoomed only reads whether it is maximized.
            unsafe { IsZoomed(hwnd) != 0 }
        })
        .map(move |maximized| Message::SelfMaximized(share_id, maximized)),
        None => Task::done(Message::SelfMaximized(share_id, false)),
    })
}

#[cfg(not(all(target_os = "windows", feature = "screen-wgc")))]
fn self_maximized_task(share_id: u64) -> Task<Message> {
    Task::done(Message::SelfMaximized(share_id, false))
}

/// The grid keeps drawing through all three outcomes. A snapshot is stored for
/// the header; a failure becomes a banner carrying the thread's own sentence and
/// drops the live handle so the `Ended` that follows is not a second notice; an
/// ended session falls back to synthetic tiles with a banner saying so. Nothing
/// here tears the meeting down — the user decides when to leave — because a
/// screen whose media could not start is still a screen.
fn on_media(app: &mut App, event: media::Event) -> Task<Message> {
    // A media failure or a session end drops the `Live` that may have taken the
    // window fullscreen; the restore task is built here and returned to the
    // caller, the same one `leave_meeting` builds.
    let mut restore = Task::none();
    // Late events for a meeting that is already gone must not mutate the
    // welcome state: a queued ShareAudio/Room/chip/DeviceNotice/Failed
    // landing after leave would otherwise resurrect share, presence or
    // notice state over the welcome screen. The trailing sync below is
    // not needed for them either — leave already issued it — so an
    // ignored event is a plain Task::none().
    if app.meeting.is_none()
        && matches!(
            event,
            media::Event::ShareAudio(_)
                | media::Event::Room(_)
                | media::Event::NetQuality { .. }
                | media::Event::VideoFrame { .. }
                | media::Event::Reconnecting { .. }
                | media::Event::ReconnectFailed { .. }
                | media::Event::DeviceNotice { .. }
                | media::Event::ReactionReceived { .. }
                | media::Event::Canvas(_)
                | media::Event::Files(_)
                | media::Event::DataChannelsReady { .. }
                | media::Event::BreakoutSnapshot(_)
                | media::Event::BreakoutTree(_)
                | media::Event::BreakoutMove(_)
                | media::Event::BreakoutAnnouncement { .. }
                | media::Event::BreakoutHelp { .. }
                | media::Event::BreakoutError(_)
                | media::Event::Failed(_)
        )
    {
        return Task::none();
    }
    match event {
        media::Event::Snapshot(stats) => {
            // The probe reads every snapshot, so a measurement run's window
            // opens on the first one and its report carries the last. This is
            // a no-op outside a probe run.
            if let Some(probe) = &app.probe {
                probe.media_live(&stats);
            }
            // The worst audio jitter p95 in the snapshot, for the header
            // chip's weak-connection detail line (W2-L16).
            app.net_jitter_p95_ms = stats
                .slots
                .iter()
                .filter_map(|slot| slot.audio.as_ref())
                .map(|audio| audio.jitter.jitter_p95_ms)
                .fold(0.0_f64, f64::max) as f32;
            if let Some(meeting) = &mut app.meeting {
                meeting.stats = Some(stats);
            }
        }
        // A new picture (or a cleared buffer / local preview) was published
        // into the shared frame buffer. This message batch is the redraw that
        // presents it, so record the current pictures as the baseline; the
        // wake is coalesced latest-wins, so a stalled UI wakes once and reads
        // the newest buffer state via the key.
        media::Event::VideoFrame { generation } => {
            tracing::trace!(generation, "video frame nudge");
            record_video_presented(app);
        }
        // W2-L16: network quality and reconnect state are chip state only.
        // Unlike Failed/Ended, none of these tears the meeting down: a
        // failed reconnect keeps the meeting screen (with Retry) while the
        // media thread holds its pipes down.
        media::Event::NetQuality {
            quality,
            rtt_ms,
            loss_pct,
        } => {
            app.net_quality = quality;
            app.net_rtt_ms = rtt_ms;
            app.net_loss_pct = loss_pct;
        }
        media::Event::Reconnecting { attempt } => {
            app.reconnect_attempt = Some(attempt);
            app.reconnect_failed = false;
        }
        media::Event::Reconnected => {
            app.reconnect_attempt = None;
            app.reconnect_failed = false;
            app.net_quality = NetQuality::Good;
            // Metrics are stale across a reconnect until the next tick.
            app.net_rtt_ms = None;
            app.net_loss_pct = None;
            // A rebuilt session may not re-report a channel-open edge (the
            // readiness snapshot survives the rebuild), so the file offers are
            // re-asked here too; the 2 s resync window means a resync that just
            // ran is not repeated.
            request_files_resync(app);
        }
        media::Event::ReconnectFailed { attempts } => {
            app.reconnect_attempt = Some(attempts);
            app.reconnect_failed = true;
        }
        media::Event::Reseated {
            participant_id,
            token,
        } => {
            app.hand_raised = false;
            app.server_hand = false;
            // Tier-2 minted a fresh credential: follow it, or every later
            // self-row, presenter check and moderation call keeps the stale
            // seat. A re-join is a guest seat, the join path's own word.
            if let JoinPhase::Seated(seat) = &mut app.phase {
                seat.participant_id = participant_id.clone();
                seat.token = Secret::new(token);
                seat.role = Role::Guest;
            }
            // The self-view tile's id follows the fresh seat with it.
            if let Some(meeting) = &mut app.meeting
                && let Some(live) = &mut meeting.live
            {
                live.me = participant_id.clone();
            }
            app.wb
                .set_local_author(sender_id_for_participant(&participant_id));
            app.ann
                .set_local_author(sender_id_for_participant(&participant_id));
        }
        media::Event::ReactionReceived {
            sender_id,
            kind,
            seq,
        } => {
            // Map the broadcast's sender id back over the roster (the
            // proto FNV derivation both ends share); an id that names
            // nobody here — a participant who already left — drops rather
            // than anchoring a badge by guess.
            if let Some(participant_id) = reaction_sender(app, sender_id).map(str::to_string) {
                app.reaction_overlay
                    .add(&participant_id, kind, seq, reaction_now_ms());
                start_reaction_ticker(app);
                // Where this reaction is drawn, with the same split the
                // reaction lane renders with: anchored on a picture tile, or
                // in the overflow lane. The visible set is read from the
                // meeting's tiles only when a reaction arrives (the SFU's
                // per-sender limiter and the overlay's caps keep that rare),
                // so the cost stays off the frame path.
                let visible = visible_participant_ids(app);
                let visible: Vec<&str> = visible.iter().map(String::as_str).collect();
                let (tiled, _) = app.reaction_overlay.partition(&visible);
                let placement = if tiled.iter().any(|r| r.participant_id == participant_id) {
                    "tile"
                } else {
                    "overflow"
                };
                tracing::debug!(
                    sender_id,
                    kind = ?kind,
                    seq,
                    active_count = app.reaction_overlay.active_count(),
                    placement = ?placement,
                    "reaction received"
                );
            } else {
                tracing::debug!(sender_id, "reaction from an unknown sender dropped");
            }
        }
        media::Event::DataChannelsReady { rt, rel, files } => {
            // The reliable channel becoming ready is the whiteboard's cue to
            // resync: ask the SFU for the board state (and a snapshot when
            // one is open) before trusting the local mirror.
            let rel_became_ready = rel && !app.data_channels_ready.1;
            // The files channel becoming ready is the file catalog's cue: a
            // rejoin or a late join has an empty catalog, and the SFU replays
            // the room's offers for the asking (domain 3, rate-limited).
            let files_became_ready = files && !app.data_channels_ready.2;
            app.data_channels_ready = (rt, rel, files);
            if rel_became_ready {
                send_canvas_msg(
                    app,
                    &CanvasMsg::ResyncRequest {
                        domain: crate::whiteboard::RESYNC_DOMAIN_WHITEBOARD,
                    },
                );
            }
            if files_became_ready {
                // The stale reason for a refused download ("the channel is
                // not ready") is no longer true.
                app.files.notice = None;
                request_files_resync(app);
            }
        }
        media::Event::Canvas(msg) => handle_canvas_msg(app, msg),
        media::Event::Files(msg) => handle_file_msg(app, msg),
        // The breakout state lands here; the breakout UI module owns what
        // each frame means (the snapshot, the tree clock, the move barrier,
        // announcements and help alerts).
        media::Event::BreakoutSnapshot(snapshot) => {
            crate::breakout_ui::on_breakout_snapshot(app, snapshot)
        }
        media::Event::BreakoutTree(tree) => crate::breakout_ui::on_breakout_tree(app, tree),
        media::Event::BreakoutMove(directive) => {
            crate::breakout_ui::on_breakout_move(app, directive)
        }
        media::Event::BreakoutAnnouncement {
            session_id,
            seq,
            sender_id,
            text,
        } => crate::breakout_ui::on_breakout_announcement(app, session_id, seq, sender_id, text),
        media::Event::BreakoutHelp {
            session_id,
            room_index,
            requester_id,
            requester_name,
        } => crate::breakout_ui::on_breakout_help(
            app,
            session_id,
            room_index,
            requester_id,
            requester_name,
        ),
        media::Event::BreakoutError(sentence) => {
            crate::breakout_ui::on_breakout_error(app, sentence);
        }
        media::Event::Mic(mic) => {
            if let Some(meeting) = &mut app.meeting {
                meeting.mic = Some(mic);
            }
            // A strict host mute takes the microphone away, possibly mid-hold:
            // the press that unmuted it must not outlive the permission, or the
            // cue would read "Talking" over a gated meter. End push-to-talk the
            // way a release would, restoring the state from before the press.
            if !mic.control_enabled {
                let _ = on_ptt_release(app);
            }
        }
        media::Event::Camera(reply) => {
            if let Some(meeting) = &mut app.meeting {
                meeting.camera = Some(reply);
            }
        }
        media::Event::Screen(reply) => {
            // Any reply that starts, claims, fails or ends a share means no
            // choice is pending: the picker's row was taken (or the share died
            // on its own), so close it rather than leave a stale panel over the
            // live share.
            if reply.sharing
                || reply.claiming
                || reply.error.is_some()
                || reply.target_closed
                || reply.tab_closed
            {
                close_share_picker(app);
            }
            // A terminal reply (error, target closed, tab closed) ends the
            // capture intent with it, so the trailing exclusion sync below
            // clears the window's exclusion instead of re-asserting it. A
            // claiming reply keeps the intent, which is what stops the
            // exclusion flickering off mid-start.
            //
            // One exception: while a start is still in flight before
            // SetScreen has been dispatched (a pending target is recorded
            // and the affinity reply has not spent it), a plain idle
            // reply — neither sharing nor claiming, no error, nothing
            // closed — is an unrelated report (the pre-start idle state
            // queued ahead of the chain), not this start's end. It must
            // not wipe the pending target and cancel the start; a
            // terminal reply still does.
            let terminal = reply.error.is_some() || reply.target_closed || reply.tab_closed;
            let ended = !reply.sharing && !reply.claiming;
            let in_flight_before_dispatch =
                app.pending_capture_target.is_some() && app.active_share_start_id.is_some();
            if terminal || (ended && !in_flight_before_dispatch) {
                app.share_capture_intent = false;
                app.pending_capture_target = None;
                invalidate_share_start(app);
            }
            // A local share ending removes the fullscreen Stage (and its HUD
            // MouseArea) even if the window stays fullscreen over the grid:
            // drop any stale hover so the next Stage's HUD can still auto-hide.
            if !reply.sharing
                && !app
                    .meeting
                    .as_ref()
                    .is_some_and(|meeting| meeting.is_presenting())
            {
                app.stage_hud.reset();
            }
            // The share belongs to this meeting: a report that arrives after the
            // user left has no meeting to land in, and must not leave a control
            // behind for the next one.
            if app.meeting.is_some() {
                app.screen_share = Some(reply);
            }
        }

        media::Event::ShareAudio(reply) => {
            // The system-audio side of this client's own share, reported the
            // way the share itself is: the dock's cue follows this rather than
            // its own optimistic press.
            app.share_audio = Some(reply);
        }
        media::Event::Devices(inv) => {
            app.devices = inv;
        }
        media::Event::DeviceNotice {
            kind,
            reason,
            selection,
        } => {
            // A switch that fell back, or an active device that went away: one
            // line over the modal. When the notice carries the selection now in
            // force, the pick the modal ticks follows it — a fallback is the
            // truth, not a report on a pick that is no longer open.
            app.device_notice = Some((kind, reason));
            if let Some(sel) = selection {
                match kind {
                    DeviceKind::Mic => app.mic_device = sel,
                    DeviceKind::Speaker => app.speaker_device = sel,
                    DeviceKind::Camera => {}
                }
            }
        }
        media::Event::Layout(layout) => {
            if let Some(meeting) = &mut app.meeting
                && let Some(live) = &mut meeting.live
            {
                live.layout = layout;
            }
            if app.ann.active {
                refresh_ann_aspect(app);
            }
            // The Stage depends on the publisher list, not just on the presenter
            // id. Keeping the window mode consistent with it costs nothing here
            // and rules out a fullscreen grid with no toggle.
            let still_presenting = app
                .meeting
                .as_ref()
                .is_some_and(|meeting| meeting.is_presenting());
            if !still_presenting {
                restore = restore_windowed(app);
            }
            // The publisher list just changed, so which cameras the current
            // gallery page shows may have changed with it. The sync is
            // write-only-on-change: only a real flip reaches the thread.
            if let Some(meeting) = app.meeting.as_mut() {
                meeting.sync_gallery_priorities();
            }
        }
        media::Event::Share(share) => {
            // A share that ends takes the fullscreen with it: the Stage is what
            // the window mode is for, and leaving it fullscreen over the camera
            // grid would hide every control in the room. The test is the one the
            // view gates on — `is_presenting`, not merely `presenter == None` —
            // so a presenter switch to a client this one does not subscribe to
            // (a late joiner) also gives the window back.
            if let Some(meeting) = &mut app.meeting
                && let Some(live) = &mut meeting.live
            {
                live.share = share;
            }
            if app.ann.active {
                refresh_ann_aspect(app);
            }
            let still_presenting = app
                .meeting
                .as_ref()
                .is_some_and(|meeting| meeting.is_presenting());
            if !still_presenting {
                restore = restore_windowed(app);
            }
            // Presenting just changed (or not): the strip-vs-page rule flips
            // with it, so re-derive the cameras' priorities. Unchanged
            // rooms send nothing.
            if let Some(meeting) = app.meeting.as_mut() {
                meeting.sync_gallery_priorities();
            }
        }
        media::Event::Room(room) => {
            // Lines that arrived from others while Chat was closed are unread.
            // The anchor is the last line already folded in, not the vector
            // length: the ring buffer can drop the head, which would make a
            // length delta lie. The first snapshot (the join's history) is not
            // unread. If that first snapshot was empty, the lines in the next
            // one are the first real news, so every remote line counts.
            let fresh: &[openroom_proto::ws::ChatLine] = match &app.chat_seen {
                ChatSeen::Uninitialized => &[],
                ChatSeen::Empty => &room.chat[..],
                ChatSeen::LastId(id) => {
                    match room.chat.iter().position(|line| &line.msg_id == id) {
                        Some(pos) => &room.chat[pos + 1..],
                        // The anchor aged out of the ring: count nothing rather
                        // than billing the whole tail as new.
                        None => &[],
                    }
                }
            };
            if app.panel != Some(PanelTab::Chat) {
                let unread = fresh
                    .iter()
                    .filter(|line| line.sender_id != room.me)
                    .count();
                app.chat_unread = app.chat_unread.saturating_add(unread);
            }
            app.chat_seen = match room.chat.last() {
                Some(line) => ChatSeen::LastId(line.msg_id.clone()),
                None => ChatSeen::Empty,
            };
            app.roster = room.roster;
            app.chat = room.chat;
            app.room_locked = room.locked;
            // Apply the server's hand only when it *changed*: a snapshot that
            // carried no fresh statement (a chat line, a peer's speech) must not
            // flip an optimistic press back down before its echo arrives.
            if room.my_hand != app.server_hand {
                app.server_hand = room.my_hand;
                app.hand_raised = room.my_hand;
            }
        }

        media::Event::Failed(message) => {
            // A failure while a breakout transition drains the old room is
            // that room's media fact (a dead thread is what the drain waits
            // for), not a reason to tear the meeting down mid-switch.
            if !crate::breakout_ui::absorb_failed(app, &message)
                && app
                    .meeting
                    .as_ref()
                    .is_some_and(|meeting| meeting.live.is_some())
            {
                tracing::warn!(error = %message, "the media session reported a failure");
                if let Some(meeting) = &mut app.meeting {
                    meeting.live = None;
                    // The publisher died with the media thread, so there is no
                    // microphone to control: leaving the reply in place would show a
                    // button that sends a command nothing reads.
                    meeting.mic = None;
                    // The camera's supervisor died with the same thread; its control
                    // goes with it, for the same reason.
                    meeting.camera = None;
                }
                teardown_meeting_state(app, false);
                app.show_notice(Notice {
                    heading: i18n::t(app.lang, K::ErrMedia).to_string(),
                    detail: Some(message),
                    retryable: false,
                });
            }
            // The dropped session may have held the window fullscreen.
            restore = restore_windowed(app);
        }

        media::Event::Removed => {
            tracing::warn!("this participant was removed from the room");
            // A host removed this member: the session is over as a removal and
            // re-entry is refused, so the screen names the cause and returns to
            // the start, the same shape a join-time removal takes.
            let was_live = app
                .meeting
                .as_mut()
                .is_some_and(|meeting| meeting.live.take().is_some());
            if was_live {
                teardown_meeting_state(app, true);
                app.meeting = None;
                app.screen = Screen::Welcome;
                app.phase = JoinPhase::Idle;
                app.show_notice(Notice {
                    heading: i18n::t(app.lang, K::ErrJoinRemoved).to_string(),
                    detail: None,
                    retryable: false,
                });
            }
            restore = restore_windowed(app);
        }

        media::Event::Ended => {
            // While a breakout transition drains the old room, this Ended is
            // the barrier's media fact, not the meeting's end: the room switch
            // continues instead of tearing the meeting down.
            if !crate::breakout_ui::absorb_ended(app)
                && app
                    .meeting
                    .as_ref()
                    .is_some_and(|meeting| meeting.live.is_some())
            {
                if let Some(meeting) = &mut app.meeting {
                    meeting.live = None;
                    meeting.mic = None;
                    meeting.camera = None;
                }
                teardown_meeting_state(app, false);
                app.show_notice(Notice {
                    heading: i18n::t(app.lang, K::ErrMedia).to_string(),
                    detail: Some(i18n::t(app.lang, K::ErrMediaEnded).to_string()),
                    retryable: false,
                });
            }
            // The dropped session may have held the window fullscreen.
            restore = restore_windowed(app);
        }
    }

    // The local share's capture exclusion follows the intent the reply just
    // landed under: applied before the capture opens (BeginCapture),
    // cleared when the share stops or the thread dies. A no-op on every
    // other event, and the one retry after a refusal re-issues from here.
    Task::batch([restore, sync_capture_exclusion(app)])
}

/// The keys the app handles itself.
///
/// Both are whole-window keys, not widget keys: Escape goes back one screen, and
/// Tab moves the focus ring between the text fields. Tab has to be handled here
/// because iced 0.14 does not move focus on Tab by itself — `focus_next` is a
/// public operation, and nothing calls it unless the app does. Buttons are not
/// focusable in this toolkit at all, so the ring stops at the fields; that is
/// the gap `docs/desktop-a11y.md` records rather than hides. Esc goes back one
/// step (or leaves fullscreen), and a held Space is push-to-talk.
fn on_key(app: &mut App, event: keyboard::Event) -> Task<Message> {
    match event {
        keyboard::Event::KeyPressed {
            key,
            modifiers,
            repeat,
            ..
        } => {
            // A held F repeats KeyPressed; only the first press toggles, so
            // holding it does not flap fullscreen on and off. A held reaction
            // digit repeats the same way and must not burst-send.
            if repeat && (is_fullscreen_toggle_key(&key) || reaction_kind_for_key(&key).is_some()) {
                Task::none()
            } else {
                on_key_pressed(app, key, modifiers)
            }
        }
        // Push-to-talk is momentary: the release ends it. Every other key-up is
        // ignored, so the app stays out of the way of keys it does not own.
        keyboard::Event::KeyReleased { key, .. } => {
            if is_space(&key) {
                on_ptt_release(app)
            } else {
                Task::none()
            }
        }
        _ => Task::none(),
    }
}

/// The key-down half of [`on_key`]: Tab moves focus, Esc goes back,
/// PageUp/PageDown turn the gallery page, F toggles fullscreen, Space talks.
/// Split out so the modifier-sensitive branches sit in one place.
fn on_key_pressed(app: &mut App, key: Key, modifiers: keyboard::Modifiers) -> Task<Message> {
    if key == Key::Named(Named::Tab) {
        return if modifiers.shift() {
            operation::focus_previous()
        } else {
            operation::focus_next()
        };
    }
    // While a whiteboard or annotation inline text field is up it owns the
    // keyboard: Esc cancels the edit and every other key is text (IME
    // included), never a canvas/reaction shortcut — undo, redo, digits, F and
    // Space all stand down until the field submits or cancels. (A focused
    // field also consumes most keys before this subscription sees them; the
    // guard states the intent regardless of the route.)
    if crate::whiteboard::shortcuts_suppressed(
        app.wb.text_edit.is_some() || app.ann.text_edit.is_some() || app.pen.text_edit.is_some(),
    ) {
        if key == Key::Named(Named::Escape) {
            app.wb.text_edit = None;
            app.ann.text_edit = None;
            app.pen.text_cancel();
        }
        return Task::none();
    }
    // The pen's ink layer is disarmed by Esc only while it is the closest
    // mode: a modal, picker, drawer, fullscreen, the whiteboard or a live
    // presenter annotation all keep their usual Esc meaning first. On a bare
    // Stage this means one Esc puts the pen away and a second does what Esc
    // did before.
    if key == Key::Named(Named::Escape)
        && meeting::pen_mounted(app)
        && app.panel.is_none()
        && !app.window_fullscreen
        && !(app.ann.overlay.is_some() && app.ann.mode == OverlayMode::Annotate)
    {
        app.pen.toggle_armed();
        return Task::none();
    }
    // The presenter's annotation overlay owns Esc first while it is
    // annotating: it leaves annotation mode (and tells the overlay), the same
    // act as the pill's mode toggle. The overlay's own global Esc hotkey
    // covers the unfocused case; this covers the focused window.
    if key == Key::Named(Named::Escape)
        && app.ann.overlay.is_some()
        && app.ann.mode == OverlayMode::Annotate
    {
        set_ann_mode(app, OverlayMode::Mouse);
        return Task::none();
    }
    if key == Key::Named(Named::Escape) {
        return on_escape(app);
    }
    // Whiteboard undo/redo: Ctrl+Z undoes, Ctrl+Shift+Z and Ctrl+Y redo,
    // on the active page only while the board is open. Plain unmodified
    // z/y are ordinary keys and never reach here.
    if modifiers.control()
        && !modifiers.alt()
        && !modifiers.logo()
        && app.wb.open
        && let Some(ch) = key_character(&key)
    {
        match ch {
            "z" => {
                whiteboard_undo(app);
                return Task::none();
            }
            "Z" => {
                whiteboard_redo(app);
                return Task::none();
            }
            "y" | "Y" => {
                whiteboard_redo(app);
                return Task::none();
            }
            _ => {}
        }
    }
    // Pen undo/redo off the whiteboard: while the board is open the branch
    // above owns Ctrl+Z, and the pen's layers are separate from the board's.
    if modifiers.control()
        && !modifiers.alt()
        && !modifiers.logo()
        && !app.wb.open
        && app.meeting.is_some()
        && let Some(ch) = key_character(&key)
    {
        // Name the surface first: after a share ends or a page turns, the
        // stored surface is stale until the next pen message.
        app.pen.set_surface(pen_surface(app));
        match ch {
            "z" => {
                app.pen.undo();
                return Task::none();
            }
            "Z" | "y" | "Y" => {
                app.pen.redo();
                return Task::none();
            }
            _ => {}
        }
    }
    // The pen's tool letters, unmodified only: P pen, H highlighter, E eraser,
    // T text. Selecting a tool arms the ink layer, which is otherwise
    // click-through.
    if !modifiers.control()
        && !modifiers.alt()
        && !modifiers.logo()
        && app.meeting.is_some()
        && let Some(tool) = pen_tool_for_key(&key)
    {
        // The same toggle as the dock's Pen control: the tool key arms the
        // pen, and pressing it again when it is already the active tool puts
        // the ink layer away.
        app.pen.set_surface(pen_surface(app));
        if app.pen.armed && app.pen.tool == tool {
            app.pen.toggle_armed();
        } else {
            app.pen.select_tool(tool);
        }
        return Task::none();
    }
    // The gallery pager, before Space: in the grid these keys turn the page
    // of cameras. Guarded to the plain gallery (see on_gallery_page_key); a
    // focused text field never reaches here at all, because the subscription
    // only sees keys no widget consumed (see subscription).
    if key == Key::Named(Named::PageDown) {
        return on_gallery_page_key(app, 1);
    }
    if key == Key::Named(Named::PageUp) {
        return on_gallery_page_key(app, -1);
    }
    // Reaction digits, before F: 1-4 while the picker is open, Alt+1-4
    // anywhere in a live meeting (see reaction_digit_action). Other
    // overlays close the picker by construction, so a plain digit with the
    // picker shut is ignored here and reaches nothing.
    if let Some(kind) = reaction_kind_for_key(&key) {
        let live_meeting = app
            .meeting
            .as_ref()
            .and_then(|meeting| meeting.live.as_ref())
            .is_some();
        if reaction_digit_action(
            app.reactions_picker_open,
            modifiers.alt(),
            modifiers.control(),
            modifiers.logo(),
            live_meeting,
        ) {
            send_reaction(app, kind);
            return Task::none();
        }
    }
    // F toggles fullscreen in a live meeting with no overlay up. Character
    // keys are modifier-sensitive: Ctrl+F, Alt+F and Meta+F are commands for
    // something else (or nothing), never this toggle; Shift alone is fine,
    // since Shift+F arrives as "F".
    if is_fullscreen_toggle_key(&key)
        && !modifiers.control()
        && !modifiers.alt()
        && !modifiers.logo()
    {
        return on_fullscreen_toggle_key(app);
    }
    // Space talks only unmodified: Ctrl/Alt/Logo+Space are other
    // commands (or none), never a talk press.
    if is_space(&key) && !modifiers.control() && !modifiers.alt() && !modifiers.logo() {
        return on_ptt_press(app);
    }
    Task::none()
}

/// PageUp/PageDown in the plain gallery: turn the page by `delta`.
///
/// The guards mirror on_ptt_press: the device modal and the side drawer own
/// the keyboard while they are up, and while a screen presents the Stage
/// strip owns the cameras, so the pager keys do nothing in any of those
/// states. (A focused text field also consumes the key before the
/// subscription sees it; these guards state the intent regardless.)
fn on_gallery_page_key(app: &mut App, delta: i32) -> Task<Message> {
    if app.settings_open || app.devices_open || app.panel.is_some() || app.share_picker_open {
        return Task::none();
    }
    let Some(meeting) = &app.meeting else {
        return Task::none();
    };
    if meeting.is_presenting() {
        return Task::none();
    }
    meeting::on_gallery_page(app, delta)
}

/// The character a key press carries, on the platforms that report one:
/// undo/redo read `z`/`Z`/`y`/`Y` off it (Shift alone decides Z's case,
/// which is the shift that turns Ctrl+Z into Ctrl+Shift+Z).
fn key_character(key: &Key) -> Option<&str> {
    match key {
        Key::Character(text) => Some(text.as_str()),
        _ => None,
    }
}

/// The reaction a digit key names: 1 thumbs-up, 2 clap, 3 heart, 4 laugh —
/// the picker's left-to-right order. Pure, so the mapping is pinned without
/// a window.
fn reaction_kind_for_key(key: &Key) -> Option<ReactionKind> {
    match key {
        Key::Character(text) => match text.as_str() {
            "1" => Some(ReactionKind::ThumbsUp),
            "2" => Some(ReactionKind::Clap),
            "3" => Some(ReactionKind::Heart),
            "4" => Some(ReactionKind::Laugh),
            _ => None,
        },
        _ => None,
    }
}

/// A reaction digit press: plain digits send only while the picker is open
/// (digits are ordinary text everywhere else); Alt+digit sends from anywhere
/// in a live meeting. Text fields are safe by construction either way — the
/// `keyboard::listen` subscription only sees keys no widget consumed, so a
/// focused field's digits never reach here. Pure guard, no app needed.
fn reaction_digit_action(
    picker_open: bool,
    alt: bool,
    control: bool,
    logo: bool,
    live_meeting: bool,
) -> bool {
    if control || logo {
        return false;
    }
    (picker_open && !alt && live_meeting) || (alt && live_meeting)
}

/// The pen tool a letter key selects: P pen, H highlighter, E eraser, T text,
/// in either case. Pure, so the mapping is pinned without a window.
fn pen_tool_for_key(key: &Key) -> Option<PenTool> {
    match key_character(key)?.to_ascii_lowercase().as_str() {
        "p" => Some(PenTool::Pen),
        "h" => Some(PenTool::Highlighter),
        "e" => Some(PenTool::Eraser),
        "t" => Some(PenTool::Text),
        _ => None,
    }
}

/// Whether a key is the F that toggles fullscreen, in either case: an
/// unshifted press arrives as "f" and Shift+F arrives as "F".
fn is_fullscreen_toggle_key(key: &Key) -> bool {
    matches!(key, Key::Character(text) if text.as_str() == "f" || text.as_str() == "F")
}

/// Whether a key is the space bar, which is the push-to-talk key. Windows and
/// Linux report it as `Named::Space`; a character space is accepted too so the
/// shortcut is the same key on every platform and in every test.
fn is_space(key: &Key) -> bool {
    match key {
        Key::Named(Named::Space) => true,
        Key::Character(text) => text.as_str() == " ",
        _ => false,
    }
}

/// Push-to-talk: while `Space` is held, the microphone transmits.
///
/// It is an overlay on the dock's latch, not a second latch. The press records
/// the effective `sending` state the media thread last reported and unmutes only
/// a muted capture; the release puts that state back, so a participant who was
/// already open stays open and one who was muted is muted again. The room's rule
/// is respected: a strict host mute disables the control, so a press is refused
/// against [`media::MicReply::control_enabled`](crate::media::MicReply).
fn on_ptt_press(app: &mut App) -> Task<Message> {
    if app.ptt_active {
        // Auto-repeat while the key is held: the first press already acted.
        return Task::none();
    }
    // While the device modal is up, Space picks in the panel rather than talks.
    if app.devices_open {
        return Task::none();
    }
    // While the settings overlay is up, Space works its controls rather than
    // talks, for the same reason.
    if app.settings_open {
        return Task::none();
    }
    // While the share picker is up, Space belongs to the picker, not the mic.
    if app.share_picker_open {
        return Task::none();
    }
    // The chat composer is a text field on the chat face: Space there is a
    // space, and must not unmute the microphone. (A focused field also consumes
    // the key before the subscription sees it; this guard states the intent and
    // holds however the key arrives.)
    if app.panel == Some(PanelTab::Chat) {
        return Task::none();
    }
    let Some(meeting) = &app.meeting else {
        return Task::none();
    };
    let Some(live) = &meeting.live else {
        return Task::none();
    };
    let Some(mic) = meeting.mic else {
        return Task::none();
    };
    if !mic.control_enabled {
        return Task::none();
    }
    app.ptt_active = true;
    app.ptt_restore = Some(mic.sending);
    // Only a muted capture needs an unmute; an open one is already sending.
    if !mic.sending {
        live.handle.send(media::Command::SetMicMuted(false));
    }
    Task::none()
}

/// End push-to-talk and put the microphone back where it was.
fn on_ptt_release(app: &mut App) -> Task<Message> {
    if !app.ptt_active {
        return Task::none();
    }
    app.ptt_active = false;
    let restore = app.ptt_restore.take();
    // Only a press that unmuted the capture needs a restoring command; a press
    // on an already-open mic changed nothing.
    if restore != Some(false) {
        return Task::none();
    }
    if let Some(live) = app
        .meeting
        .as_ref()
        .and_then(|meeting| meeting.live.as_ref())
    {
        live.handle.send(media::Command::SetMicMuted(true));
    }
    Task::none()
}

/// What Escape should do, decided without touching the app.
///
/// Pure mapping from the screen plus which overlays are up, so the whole
/// precedence ladder is table-testable: settings first, then the device
/// modal, the share picker, a pending remove confirmation, and the side
/// drawer; only then the screen itself. Esc never leaves a meeting —
/// leaving is the dock's Leave button alone. A windowed meeting with no
/// overlay up is a no-op; a fullscreen one gives the window back instead.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EscapeAction {
    CloseSettings,
    CloseDevices,
    CloseSharePicker,
    CloseReactions,
    DisarmRemove,
    ClosePanel,
    ExitFullscreen,
    GoBack,
    NoOp,
}

// The parameters are the overlay precedence table itself, in priority
// order; bundling them would hide the ordering this function exists to state.
#[allow(clippy::too_many_arguments)]
fn escape_action(
    screen: Screen,
    settings_open: bool,
    devices_open: bool,
    share_picker_open: bool,
    reactions_picker_open: bool,
    panel_open: bool,
    remove_pending: bool,
    fullscreen: bool,
) -> EscapeAction {
    if settings_open {
        return EscapeAction::CloseSettings;
    }
    if devices_open {
        return EscapeAction::CloseDevices;
    }
    if share_picker_open {
        return EscapeAction::CloseSharePicker;
    }
    if reactions_picker_open {
        return EscapeAction::CloseReactions;
    }
    if remove_pending {
        return EscapeAction::DisarmRemove;
    }
    if panel_open {
        return EscapeAction::ClosePanel;
    }
    match screen {
        Screen::Meeting => {
            if fullscreen {
                EscapeAction::ExitFullscreen
            } else {
                EscapeAction::NoOp
            }
        }
        Screen::Prejoin | Screen::Share => EscapeAction::GoBack,
        Screen::Welcome => EscapeAction::NoOp,
    }
}

/// What the F key should do, decided without touching the app.
///
/// Unlike Escape — which closes one overlay per press — F behind any overlay
/// is a no-op: toggling the window under a modal, a drawer, or a pending
/// remove confirmation would be a surprise. The panel term is any face, not
/// only Chat: the People drawer owns the keyboard too (its remove confirm).
/// Fullscreen is deliberately not an input: F toggles it either way.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FullscreenToggleAction {
    Toggle,
    NoOp,
}

#[allow(clippy::too_many_arguments)]
fn fullscreen_toggle_action(
    screen: Screen,
    settings_open: bool,
    devices_open: bool,
    share_picker_open: bool,
    reactions_picker_open: bool,
    panel_open: bool,
    remove_pending: bool,
    live_session: bool,
) -> FullscreenToggleAction {
    if matches!(screen, Screen::Meeting)
        && live_session
        && !settings_open
        && !devices_open
        && !share_picker_open
        && !reactions_picker_open
        && !panel_open
        && !remove_pending
    {
        FullscreenToggleAction::Toggle
    } else {
        FullscreenToggleAction::NoOp
    }
}

/// Handle F: toggle fullscreen through the Stage's own setter, or do nothing.
///
/// The live-session term mirrors the guard in meeting::on_stage (the
/// meeting-then-live presence check there), so the helper's answer and the
/// setter's guard can never disagree. Toggling goes through on_stage itself
/// — flag, refit, and window task in one place — and only an actual toggle
/// is logged.
fn on_fullscreen_toggle_key(app: &mut App) -> Task<Message> {
    let live_session = app
        .meeting
        .as_ref()
        .and_then(|meeting| meeting.live.as_ref())
        .is_some();
    match fullscreen_toggle_action(
        app.screen,
        app.settings_open,
        app.devices_open,
        app.share_picker_open,
        app.reactions_picker_open,
        app.panel.is_some(),
        app.remove_pending.is_some(),
        live_session,
    ) {
        FullscreenToggleAction::Toggle => {
            let on = !app.window_fullscreen;
            let task = meeting::on_stage(app, meeting::StageMsg::SetFullscreen(on));
            tracing::info!("fullscreen toggled via key on={}", on);
            task
        }
        FullscreenToggleAction::NoOp => Task::none(),
    }
}

/// Handle Escape: close one thing, or go back one screen — in that order.
///
/// Split from [`on_key`] so the behaviour is testable without building a key
/// event. Esc never leaves a meeting: closing overlays and giving back a
/// fullscreen window are its strongest acts there, and stepping out of the
/// call is the dock's Leave button alone. The decision itself is
/// [`escape_action`]'s; this only carries it out.
fn on_escape(app: &mut App) -> Task<Message> {
    // The breakout manager is a modal like the others: Esc closes it before
    // anything behind it. The transition overlay is not dismissible.
    if app.breakout.manager_open {
        app.breakout.manager_open = false;
        return Task::none();
    }
    match escape_action(
        app.screen,
        app.settings_open,
        app.devices_open,
        app.share_picker_open,
        app.reactions_picker_open,
        app.panel.is_some(),
        app.remove_pending.is_some(),
        app.window_fullscreen,
    ) {
        EscapeAction::CloseSettings => {
            app.settings_open = false;
            Task::none()
        }
        EscapeAction::CloseDevices => {
            app.devices_open = false;
            Task::none()
        }
        EscapeAction::CloseSharePicker => {
            close_share_picker(app);
            Task::none()
        }
        EscapeAction::CloseReactions => {
            app.reactions_picker_open = false;
            Task::none()
        }
        EscapeAction::DisarmRemove => {
            app.remove_pending = None;
            Task::none()
        }
        EscapeAction::ClosePanel => update(app, Message::ClosePanel),
        EscapeAction::ExitFullscreen => restore_windowed(app),
        EscapeAction::GoBack => {
            // The Share and Prejoin arms exactly as before: both step back
            // to the welcome screen, Prejoin also releasing its lobby.
            match app.screen {
                Screen::Share => {
                    app.share = None;
                    app.screen = Screen::Welcome;
                    app.phase = JoinPhase::Idle;
                    app.copy = None;
                    app.notice = None;
                    bump_join_seq(app);
                }
                Screen::Prejoin => {
                    bump_join_seq(app);
                    stop_lobby(app);
                    app.screen = Screen::Welcome;
                    app.notice = None;
                    app.phase = JoinPhase::Idle;
                }
                Screen::Meeting | Screen::Welcome => {}
            }
            Task::none()
        }
        EscapeAction::NoOp => Task::none(),
    }
}

/// The welcome screen's create button: validate, then ask the worker.
fn create(app: &mut App) {
    if app.phase.is_busy() {
        return;
    }
    let (name, room, passcode) = match validate(app, false) {
        Ok(parts) => parts,
        Err(notice) => {
            app.show_notice(notice);
            return;
        }
    };
    bump_join_seq(app);
    let seq = app.join_seq;
    let Some(handle) = &app.net else {
        app.show_notice(offline_notice(app.lang));
        return;
    };
    app.notice = None;
    app.phase = JoinPhase::Joining {
        room_id: room.clone(),
    };
    handle.send(net::Command::Create(
        seq,
        CreateRoom {
            room_id: room,
            display_name: name,
            passcode,
            mute_mode: None,
        },
    ));
}

/// The welcome screen's join button: validate, then go to pre-join. The
/// credential is minted there, so a wrong passcode is answered with the form
/// still on screen.
fn to_prejoin(app: &mut App) {
    if app.phase.is_busy() {
        return;
    }
    let (name, room, passcode) = match validate(app, true) {
        Ok(parts) => parts,
        Err(notice) => {
            app.show_notice(notice);
            return;
        }
    };
    app.form.name = name;
    app.prejoin = Prejoin {
        room,
        passcode,
        mic: true,
        // Start the camera toggle off when this build has no camera backend:
        // the control is disabled and the preview says why, rather than
        // claiming a camera that cannot open.
        cam: crate::camera::backend_available(),
    };
    app.screen = Screen::Prejoin;
    app.notice = None;
    app.phase = JoinPhase::Idle;
    // Open the local preview: the camera and the microphone on this machine,
    // stopped again the moment the meeting starts.
    start_lobby(app);
}

/// The pre-join screen's join button: mint the credential.
fn join_now(app: &mut App) {
    if app.phase.is_busy() {
        return;
    }
    bump_join_seq(app);
    let seq = app.join_seq;
    let Some(handle) = &app.net else {
        app.show_notice(offline_notice(app.lang));
        return;
    };
    app.notice = None;
    app.phase = JoinPhase::Joining {
        room_id: app.prejoin.room.clone(),
    };
    handle.send(net::Command::Join {
        seq,
        room_id: app.prejoin.room.clone(),
        body: JoinRoom {
            display_name: app.form.name.trim().to_string(),
            passcode: app.prejoin.passcode.clone(),
            token: None,
            transition_token: None,
        },
    });
}

/// Copy one of the three shareable strings. Writing to the clipboard is a task,
/// so this is the one branch that returns something other than `Task::none()`.
fn copy(app: &mut App, kind: CopyKind) -> Task<Message> {
    let Some(share) = &app.share else {
        return Task::none();
    };
    let text = match kind {
        CopyKind::Link => share.link.clone(),
        CopyKind::Room => share.room.clone(),
        CopyKind::Passcode => share.passcode.clone(),
    };
    app.copy = Some((kind, Delay::start(COPY_FEEDBACK)));
    iced::clipboard::write(text)
}

// -- validation ---------------------------------------------------------------

/// Validate the welcome form. `joining` picks the join card's two fields;
/// otherwise the create card's are used. Returns the trimmed name, the
/// NFC-normalised room ID and the passcode.
fn validate(app: &App, joining: bool) -> Result<(String, String, String), Notice> {
    let name = app.form.name.trim();
    if name.is_empty() {
        return Err(Notice {
            heading: i18n::t(app.lang, K::ErrNameRequired).to_string(),
            detail: None,
            retryable: false,
        });
    }
    let (typed_room, passcode) = if joining {
        (app.form.join_room.trim(), app.form.join_passcode.clone())
    } else {
        (app.form.room.trim(), app.form.passcode.clone())
    };
    if typed_room.is_empty() {
        return Err(Notice {
            heading: i18n::t(app.lang, K::ErrRoomRequired).to_string(),
            detail: None,
            retryable: false,
        });
    }
    let rules = app.rules();
    let room = roomid::parse_room_id(typed_room, rules)
        .map_err(|error| room_notice(app.lang, error, rules))?;
    Ok((name.to_string(), room, passcode))
}

/// The banner for a room ID the form refuses, in the app's language.
fn room_notice(lang: Lang, error: RoomIdError, rules: &RoomIdRules) -> Notice {
    // The length heading carries its numbers, filled in here: the raw
    // template's {min}/{max} placeholders must never reach the screen,
    // and the sentence is named once, in the heading, with no detail
    // repeating it.
    if matches!(
        error,
        RoomIdError::TooShort { .. } | RoomIdError::TooLong { .. }
    ) {
        return Notice {
            heading: i18n::fill(
                i18n::t(lang, K::ErrRoomIdLen),
                &[
                    ("min", rules.min_len.to_string()),
                    ("max", rules.max_len.to_string()),
                ],
            ),
            detail: None,
            retryable: false,
        };
    }
    let heading = match error {
        RoomIdError::Empty => K::ErrRoomRequired,
        RoomIdError::TooShort { .. } | RoomIdError::TooLong { .. } => K::ErrRoomIdLen,
        RoomIdError::BadCharacter(_) => K::ErrRoomIdChar,
        RoomIdError::BidiControl => K::ErrRoomIdBidi,
        RoomIdError::NeedsAllClasses => K::ErrRoomIdClasses,
    };
    Notice {
        heading: i18n::t(lang, heading).to_string(),
        detail: None,
        retryable: false,
    }
}

/// The one line a moderator sees when the server refuses a moderation call.
/// The server's own sentence is preferred; a transport failure or a decode
/// error has none, so its own text is the reason.
fn moderation_refusal(lang: Lang, error: &ApiError) -> String {
    let failure = net::describe(error);
    let reason = match &failure {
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
    };
    i18n::fill(i18n::t(lang, K::RoomActionRefused), &[("status", reason)])
}

/// The banner for a failed call: the recognised class as the heading, the
/// server's own sentence (when it has one) as the detail.
fn notice_for_api(lang: Lang, error: &ApiError) -> Notice {
    notice_for_failure(lang, &net::describe(error))
}

fn notice_for_failure(lang: Lang, failure: &JoinFailure) -> Notice {
    let (heading, detail) = match failure {
        JoinFailure::Network(detail) => (K::ErrNetwork, Some(detail.clone())),
        JoinFailure::Ended => (K::ErrJoinEnded, None),
        JoinFailure::Removed => (K::ErrJoinRemoved, None),
        JoinFailure::Disconnected => (K::ErrJoinDisconnected, None),
        JoinFailure::WrongRoomOrPassword { server_says }
        | JoinFailure::Locked { server_says }
        | JoinFailure::Full { server_says }
        | JoinFailure::RateLimited { server_says }
        | JoinFailure::AtCapacity { server_says }
        | JoinFailure::InvalidInput { server_says }
        | JoinFailure::Refused { server_says }
        | JoinFailure::Server { server_says, .. } => (K::ErrJoinFailed, Some(server_says.clone())),
    };
    Notice {
        heading: i18n::t(lang, heading).to_string(),
        detail,
        retryable: failure.is_retryable(),
    }
}

fn offline_notice(lang: Lang) -> Notice {
    Notice {
        heading: i18n::t(lang, K::ErrNetwork).to_string(),
        detail: None,
        retryable: true,
    }
}

/// The seat a successful create or join produced. `name` is what the user
/// typed; the token is the server's, kept inside a [`Secret`].
pub(crate) fn seat(issued: &Issued, role: Role, name: &str) -> Seated {
    Seated {
        room_id: issued.room_id.clone(),
        participant_id: issued.participant_id.clone(),
        display_name: name.to_string(),
        role,
        token: Secret::new(issued.token.clone()),
    }
}

/// An invitation link handed to the app by the OS on the command line, e.g.
/// `openroom-desktop 'http://host/#join=Rust-Sync%232026&passcode=s3cret'`. Both a
/// full URL and a bare fragment are accepted; anything without a `join` key is
/// not a link this client can use.
fn invitation_arg() -> Option<(String, String)> {
    let arg = std::env::args().nth(1)?;
    let fragment = arg.split_once('#').map(|(_, f)| f).unwrap_or(arg.as_str());
    link::parse_fragment(fragment)
}

/// A model with no socket, no probe and no window: what a test drives.
///
/// Fields are set directly instead of through [`App::new`], which spawns the
/// signalling thread and reads the environment. A render test wants neither;
/// the end-to-end test builds its own handles so it controls when a socket
/// opens.
#[cfg(test)]
pub(crate) fn test_model(screen: Screen) -> App {
    App {
        wb: crate::whiteboard::WbState::default(),
        ann: crate::whiteboard::AnnState::default(),
        pen: PenState::default(),
        ann_drag: None,
        ann_bar_place: Default::default(),
        lang: Lang::Vi,
        dark: false,
        server: DEFAULT_SERVER.to_string(),
        net: None,
        mode: ModeState::Loading,
        screen,
        form: crate::screens::welcome::Form::default(),
        share: None,
        prejoin: crate::screens::Prejoin::default(),
        meeting: None,
        screen_share: None,
        share_audio: None,
        share_audio_enabled: false,
        share_targets: Vec::new(),
        share_target: CaptureTarget::Primary,
        share_picker_open: false,
        share_tabs: Vec::new(),
        share_tabs_loading: false,
        share_tabs_gen: 0,
        join_seq: 0,
        phase: JoinPhase::Idle,
        notice: None,
        notice_delay: None,
        notice_hovered: false,
        copy: None,
        probe: None,
        headphones_ack: false,
        show_stats: false,
        window_fullscreen: false,
        stage_hud: StageHud::default(),
        window_maximized: false,
        net_quality: NetQuality::Good,
        net_rtt_ms: None,
        net_loss_pct: None,
        reconnect_attempt: None,
        reconnect_failed: false,
        net_jitter_p95_ms: 0.0,
        video_presented: None,
        capture_excluded: false,
        capture_exclusion_attempted: Some(false),
        capture_exclusion_retried: false,
        capture_exclusion_none_sent: false,
        share_capture_intent: false,
        pending_capture_target: None,
        share_start_id: 0,
        active_share_start_id: None,
        devices: DeviceInventory::default(),
        devices_open: false,
        settings: UserSettings::default(),
        aec_session_override: None,
        ns_session_override: None,
        hw_session_override: None,
        settings_path: PathBuf::new(),
        settings_open: false,
        mic_device: DeviceSelection::Default,
        speaker_device: DeviceSelection::Default,
        camera_device: DeviceSelection::Default,
        device_notice: None,
        lobby: None,
        lobby_camera: None,
        lobby_speaker: None,
        mic_level: 0.0,
        ptt_active: false,
        ptt_restore: None,
        roster: Vec::new(),
        chat: Vec::new(),
        hand_raised: false,
        server_hand: false,
        panel: None,
        chat_unread: 0,
        chat_input: String::new(),
        chat_seen: ChatSeen::Uninitialized,
        room_locked: false,
        remove_pending: None,
        moderation_notice: None,
        reaction_overlay: ReactionOverlayState::default(),
        reactions_picker_open: false,
        reaction_ticker: None,
        data_channels_ready: (false, false, false),
        files: FilesState::for_tests(),
        breakout: crate::breakout_ui::BreakoutUi::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::welcome;

    fn app_for_tests() -> App {
        // Built by hand rather than through `App::new`: no socket, no probe.
        App {
            lang: Lang::Vi,
            dark: false,
            server: DEFAULT_SERVER.to_string(),
            net: None,
            mode: ModeState::Loading,
            screen: Screen::Welcome,
            form: welcome::Form::default(),
            share: None,
            prejoin: Prejoin::default(),
            meeting: None,
            screen_share: None,
            share_audio: None,
            share_audio_enabled: false,
            share_targets: Vec::new(),
            share_target: CaptureTarget::Primary,
            share_picker_open: false,
            share_tabs: Vec::new(),
            share_tabs_loading: false,
            share_tabs_gen: 0,
            join_seq: 0,
            phase: JoinPhase::Idle,
            notice: None,
            notice_delay: None,
            notice_hovered: false,
            copy: None,
            probe: None,
            headphones_ack: false,
            show_stats: false,
            window_fullscreen: false,
            stage_hud: StageHud::default(),
            window_maximized: false,
            net_quality: NetQuality::Good,
            net_rtt_ms: None,
            net_loss_pct: None,
            reconnect_attempt: None,
            reconnect_failed: false,
            net_jitter_p95_ms: 0.0,
            video_presented: None,
            capture_excluded: false,
            capture_exclusion_attempted: Some(false),
            capture_exclusion_retried: false,
            capture_exclusion_none_sent: false,
            share_capture_intent: false,
            pending_capture_target: None,
            share_start_id: 0,
            active_share_start_id: None,
            devices: DeviceInventory::default(),
            devices_open: false,
            settings: UserSettings::default(),
            aec_session_override: None,
            ns_session_override: None,
            hw_session_override: None,
            settings_path: PathBuf::new(),
            settings_open: false,
            mic_device: DeviceSelection::Default,
            speaker_device: DeviceSelection::Default,
            camera_device: DeviceSelection::Default,
            device_notice: None,
            lobby: None,
            lobby_camera: None,
            lobby_speaker: None,
            mic_level: 0.0,
            ptt_active: false,
            ptt_restore: None,
            roster: Vec::new(),
            chat: Vec::new(),
            hand_raised: false,
            server_hand: false,
            panel: None,
            chat_unread: 0,
            chat_input: String::new(),
            chat_seen: ChatSeen::Uninitialized,
            room_locked: false,
            remove_pending: None,
            moderation_notice: None,
            reaction_overlay: ReactionOverlayState::default(),
            reactions_picker_open: false,
            reaction_ticker: None,
            data_channels_ready: (false, false, false),
            wb: WbState::default(),
            ann: AnnState::default(),
            pen: PenState::default(),
            ann_drag: None,
            ann_bar_place: Default::default(),
            files: FilesState::for_tests(),
            breakout: crate::breakout_ui::BreakoutUi::default(),
        }
    }

    /// Land on the pre-join screen the way the welcome button does, so the
    /// lobby starts with the same answers a user's would.
    fn to_prejoin_for_test() -> App {
        let mut app = app_for_tests();
        app.form.name = "An".to_string();
        app.form.join_room = "hop-1234".to_string();
        to_prejoin(&mut app);
        app
    }

    #[test]
    fn a_notice_arms_its_dismissal_and_a_hover_pauses_it() {
        let mut app = app_for_tests();
        app.show_notice(Notice {
            heading: "n".into(),
            detail: None,
            retryable: false,
        });
        assert!(app.notice_delay.is_some(), "a shown notice has no deadline");
        let _ = update(&mut app, Message::NoticeHover(true));
        assert!(
            app.notice_delay.is_none(),
            "a hovered notice kept its deadline"
        );
        let _ = update(&mut app, Message::NoticeHover(false));
        assert!(
            app.notice_delay.is_some(),
            "leaving the notice did not restart it"
        );
        let _ = update(&mut app, Message::NoticeExpired);
        assert!(
            app.notice.is_none() && app.notice_delay.is_none(),
            "an expired notice stayed"
        );
    }

    #[test]
    fn the_stage_hud_hides_only_after_its_idle_window() {
        use std::time::{Duration, Instant};
        let mut hud = StageHud::default();
        let t0 = Instant::now();
        hud.poke_at(t0);
        hud.tick_at(t0 + Duration::from_secs(2), false);
        assert!(!hud.idle, "the HUD hid before its idle window");
        hud.tick_at(t0 + Duration::from_millis(2600), false);
        assert!(hud.idle, "the HUD never hid");
        hud.poke_at(t0 + Duration::from_millis(2700));
        assert!(!hud.idle, "a pointer move did not bring the HUD back");
    }

    #[test]
    fn a_hovered_or_held_stage_hud_stays_awake() {
        use std::time::{Duration, Instant};
        let mut hud = StageHud::default();
        let t0 = Instant::now();
        hud.poke_at(t0 - Duration::from_secs(5));
        hud.set_hover(true);
        hud.tick_at(t0 + Duration::from_secs(10), false);
        assert!(!hud.idle, "hovering the HUD let it hide");
        hud.set_hover(false);
        // Leaving restarts the full idle window from the moment of exit.
        let left = Instant::now();
        hud.tick_at(left + Duration::from_secs(2), false);
        assert!(!hud.idle, "the HUD hid before the restarted idle window");
        hud.tick_at(left + Duration::from_millis(2600), false);
        assert!(hud.idle, "the HUD never hid after the pointer left");

        // Held (actively drawing/editing/dragging) also prevents hiding, and
        // refreshes the clock so the full window starts after release.
        let mut held = StageHud::default();
        let at = Instant::now();
        held.poke_at(at - Duration::from_secs(5));
        held.tick_at(at, true);
        assert!(!held.idle, "a held HUD hid");
        held.tick_at(at + Duration::from_secs(2), false);
        assert!(!held.idle, "a held tick did not refresh the idle clock");
        held.tick_at(at + Duration::from_millis(2600), false);
        assert!(held.idle, "the HUD never hid after the hold ended");
    }

    #[test]
    fn a_fullscreen_tick_holds_the_hud_while_actively_drawing() {
        use std::time::Duration;
        let mut app = app_for_tests();
        app.window_fullscreen = true;
        app.pen.stroke = Some(crate::pen::PenItem::Freehand {
            tool: crate::pen::PenTool::Pen,
            color: crate::pen::PenColor::Ink,
            width_px: 3.5,
            points: vec![iced::Point::new(0.1, 0.1)],
        });
        app.stage_hud
            .poke_at(std::time::Instant::now() - Duration::from_secs(3));
        let _ = update(&mut app, Message::Tick);
        assert!(
            !app.stage_hud.idle,
            "actively drawing let the fullscreen HUD hide"
        );
    }

    #[test]
    fn hud_hover_holds_the_fullscreen_hud_and_leaving_restarts_the_clock() {
        use std::time::Duration;
        let mut app = app_for_tests();
        app.window_fullscreen = true;
        app.stage_hud
            .poke_at(std::time::Instant::now() - Duration::from_secs(3));
        let _ = update(
            &mut app,
            Message::Stage(crate::screens::meeting::StageMsg::HudHover(true)),
        );
        let _ = update(&mut app, Message::Tick);
        assert!(!app.stage_hud.idle, "a hovered fullscreen HUD hid on tick");
        let _ = update(
            &mut app,
            Message::Stage(crate::screens::meeting::StageMsg::HudHover(false)),
        );
        // The exit restarted the window, so an immediate tick keeps it awake.
        let _ = update(&mut app, Message::Tick);
        assert!(
            !app.stage_hud.idle,
            "leaving the HUD did not restart its idle window"
        );
    }

    #[test]
    fn clear_presence_resets_the_annotation_bar_place() {
        let mut app = app_for_tests();
        app.ann_bar_place = crate::screens::meeting::AnnBarPlace {
            pos: Some(iced::Point::new(40.0, 80.0)),
            avail: Some(iced::Size::new(800.0, 600.0)),
        };
        app.ann_drag = Some(crate::pen::DragState {
            anchor: iced::Point::new(0.0, 0.0),
            origin: iced::Point::new(40.0, 80.0),
        });
        clear_presence(&mut app);
        assert!(
            app.ann_bar_place.pos.is_none() && app.ann_bar_place.avail.is_none(),
            "leaving a room kept the dragged annotation-bar placement"
        );
        assert!(app.ann_drag.is_none(), "leaving a room kept an ann drag");
    }

    #[test]
    fn leaving_fullscreen_with_the_pointer_over_the_hud_clears_the_hover() {
        use std::time::{Duration, Instant};
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.window_fullscreen = true;

        let _ = update(&mut app, Message::Stage(meeting::StageMsg::HudHover(true)));
        app.stage_hud
            .poke_at(Instant::now() - Duration::from_secs(3));
        let _ = update(&mut app, Message::Tick);
        assert!(!app.stage_hud.idle, "a hovered fullscreen HUD hid on tick");

        // Leave via the HUD's own Windowed button: the HUD layer is removed
        // while the pointer rests on it, so its MouseArea exit never arrives.
        let _ = update(
            &mut app,
            Message::Stage(meeting::StageMsg::SetFullscreen(false)),
        );
        assert!(!app.window_fullscreen);

        // Re-entering fullscreen pokes the HUD; after the idle window with no
        // hover it must still auto-hide rather than stay pinned awake.
        let _ = update(
            &mut app,
            Message::Stage(meeting::StageMsg::SetFullscreen(true)),
        );
        app.stage_hud
            .poke_at(Instant::now() - Duration::from_secs(3));
        let _ = update(&mut app, Message::Tick);
        assert!(
            app.stage_hud.idle,
            "a stale HUD hover kept the next fullscreen HUD awake"
        );
    }

    #[test]
    fn restore_windowed_and_teardown_clear_a_hovered_stage_hud() {
        use std::time::{Duration, Instant};
        let mut app = app_for_tests();
        app.window_fullscreen = true;
        let _ = update(&mut app, Message::Stage(meeting::StageMsg::HudHover(true)));
        let _ = restore_windowed(&mut app);
        assert!(!app.window_fullscreen);
        app.window_fullscreen = true;
        app.stage_hud
            .poke_at(Instant::now() - Duration::from_secs(3));
        let _ = update(&mut app, Message::Tick);
        assert!(app.stage_hud.idle, "restore_windowed left the HUD hovered");

        let mut app = app_for_tests();
        app.window_fullscreen = true;
        let _ = update(&mut app, Message::Stage(meeting::StageMsg::HudHover(true)));
        clear_presence(&mut app);
        app.stage_hud
            .poke_at(Instant::now() - Duration::from_secs(3));
        let _ = update(&mut app, Message::Tick);
        assert!(app.stage_hud.idle, "clear_presence left the HUD hovered");
    }

    #[test]
    fn a_fullscreen_tick_idles_the_stage_hud() {
        // The tick arm is the clock that hides the HUD: this goes red if the
        // wiring is deleted, which the pure StageHud test above cannot see.
        use std::time::Duration;
        let mut app = app_for_tests();
        app.window_fullscreen = true;
        app.stage_hud
            .poke_at(std::time::Instant::now() - Duration::from_secs(3));
        let _ = update(&mut app, Message::Tick);
        assert!(
            app.stage_hud.idle,
            "a fullscreen tick after the idle window did not hide the HUD"
        );
    }

    #[test]
    fn a_windowed_tick_never_idles_the_stage_hud() {
        // Outside fullscreen the bar is not a HUD and must stay up.
        use std::time::Duration;
        let mut app = app_for_tests();
        app.stage_hud
            .poke_at(std::time::Instant::now() - Duration::from_secs(3));
        let _ = update(&mut app, Message::Tick);
        assert!(!app.stage_hud.idle, "a windowed tick hid the Stage bar");
    }

    #[test]
    fn the_auto_restore_info_gate_only_fires_for_a_real_restore() {
        assert!(auto_restore_logged_at_info(true, false));
        assert!(auto_restore_logged_at_info(false, true));
        assert!(auto_restore_logged_at_info(true, true));
        assert!(!auto_restore_logged_at_info(false, false));
    }

    #[test]
    fn tab_lock_identity_comes_only_from_a_browser_tab_target() {
        use openroom_client_media::window_tabs::TabLockMode;
        let tab = CaptureTarget::BrowserTab {
            hwnd: 0x1234,
            browser_name: "Chrome".to_string(),
            window_title: "Inbox - Gmail".to_string(),
            tab_title: "Inbox (2)".to_string(),
            tab_index: 1,
            runtime_id: vec![4, 5, 6],
        };
        let identity = tab_lock_identity_for(&tab).expect("a tab target carries an identity");
        assert_eq!(identity.runtime_id, Some(vec![4, 5, 6]));
        assert_eq!(identity.lock_mode, TabLockMode::RuntimeId);
        let mut untracked = tab.clone();
        if let CaptureTarget::BrowserTab { runtime_id, .. } = &mut untracked {
            runtime_id.clear();
        }
        let fallback = tab_lock_identity_for(&untracked).expect("a tab target carries an identity");
        assert_eq!(fallback.runtime_id, None);
        assert_eq!(fallback.lock_mode, TabLockMode::TitleFallback);
        assert!(tab_lock_identity_for(&CaptureTarget::Primary).is_none());
        assert!(tab_lock_identity_for(&CaptureTarget::Monitor(1)).is_none());
        assert!(
            tab_lock_identity_for(&CaptureTarget::Window {
                hwnd: 7,
                process_name: "chrome.exe".to_string(),
                class_name: "Chrome_WidgetWin_1".to_string(),
                minimized: false,
                width: 0,
                height: 0,
            })
            .is_none()
        );
    }
    #[test]
    fn the_pre_join_screen_opens_the_lobby_and_back_releases_it() {
        let mut app = to_prejoin_for_test();
        assert_eq!(app.screen, Screen::Prejoin);
        assert!(app.lobby.is_some(), "the preview did not start");
        let _ = update(&mut app, Message::PrejoinBack);
        assert_eq!(app.screen, Screen::Welcome);
        assert!(app.lobby.is_none(), "the preview was not released");
    }

    #[test]
    fn the_pre_join_toggles_command_the_lobby_preview() {
        let mut app = to_prejoin_for_test();
        let handle = app.lobby.clone().expect("a preview");
        let _ = update(&mut app, Message::PrejoinCam(false));
        let _ = update(&mut app, Message::PrejoinMic(false));
        let sent = handle.sent_commands();
        assert!(
            sent.contains(&lobby::Command::SetCam(false)),
            "the camera toggle sent no command: {sent:?}"
        );
        assert!(
            sent.contains(&lobby::Command::SetMicMuted(true)),
            "the microphone toggle sent no command: {sent:?}"
        );
        assert!(!app.prejoin.cam && !app.prejoin.mic);
    }

    #[test]
    fn the_pre_join_camera_toggle_cannot_turn_on_without_a_backend() {
        if crate::camera::backend_available() {
            return;
        }
        let mut app = to_prejoin_for_test();
        assert!(
            !app.prejoin.cam,
            "to_prejoin started with the camera on in a build with no camera backend"
        );
        // Force the model on as if a stale setting asked for it, then press
        // the toggle: the handler coerces it off and tells the lobby.
        app.prejoin.cam = true;
        let handle = app.lobby.clone().expect("a preview");
        let _ = update(&mut app, Message::PrejoinCam(true));
        assert!(
            !app.prejoin.cam,
            "the pre-join camera toggle claimed On with no backend"
        );
        assert!(
            handle
                .sent_commands()
                .contains(&lobby::Command::SetCam(false)),
            "the coerced toggle did not tell the lobby camera off"
        );
    }

    #[test]
    fn a_meeting_speaker_test_does_not_reach_the_lobby_and_keeps_the_meeting() {
        // The in-meeting branch plays from a detached thread, which has no
        // hardware-free seam to observe; a bogus specific pick makes that
        // attempt fail fast without a tone. The routing observable here is
        // state: no lobby is involved, the meeting stands, the old answer
        // is cleared.
        use openroom_client_media::device_select::DeviceId;
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting_for_tests());
        app.speaker_device = DeviceSelection::Specific(DeviceId::new("no-such-speaker-for-test"));
        app.lobby_speaker = Some(lobby::SpeakerTest::Played);
        let _ = update(&mut app, Message::TestSpeaker);
        assert!(app.lobby.is_none(), "the meeting test reached for a lobby");
        assert!(
            app.lobby_speaker.is_none(),
            "the old answer was not cleared"
        );
        assert_eq!(app.screen, Screen::Meeting);
        assert!(app.meeting.is_some(), "the speaker test left the meeting");
    }

    #[test]
    fn a_pre_join_speaker_test_reaches_the_lobby_and_clears_its_answer() {
        let mut app = to_prejoin_for_test();
        app.lobby_speaker = Some(lobby::SpeakerTest::Played);
        let handle = app.lobby.clone().expect("a preview");
        let _ = update(&mut app, Message::TestSpeaker);
        assert!(
            app.lobby_speaker.is_none(),
            "the old answer was not cleared"
        );
        assert!(
            handle
                .sent_commands()
                .contains(&lobby::Command::TestSpeaker)
        );
    }

    #[test]
    fn a_pre_join_device_pick_reaches_the_lobby() {
        let mut app = to_prejoin_for_test();
        let handle = app.lobby.clone().expect("a preview");
        pick_device(&mut app, DeviceKind::Mic, DeviceSelection::Default);
        assert!(
            handle
                .sent_commands()
                .contains(&lobby::Command::SwitchMic(DeviceSelection::Default)),
            "the pick did not reach the preview"
        );
    }

    #[test]
    fn entering_a_meeting_releases_the_lobby_preview() {
        let mut app = to_prejoin_for_test();
        assert!(app.lobby.is_some());
        // No seat, so no media thread starts, but the preview is still released
        // by the same stop-before-start handoff the seated path uses.
        app.enter_meeting("An", true, true);
        assert!(app.lobby.is_none(), "the preview outlived the handoff");
        assert_eq!(app.screen, Screen::Meeting);
    }

    #[test]
    fn lobby_events_land_on_the_preview_state() {
        let mut app = app_for_tests();
        on_lobby(&mut app, lobby::Event::Camera(CameraState::Lost));
        assert_eq!(app.lobby_camera, Some(CameraState::Lost));
        on_lobby(
            &mut app,
            lobby::Event::SpeakerTest(lobby::SpeakerTest::Unavailable),
        );
        assert_eq!(app.lobby_speaker, Some(lobby::SpeakerTest::Unavailable));
        on_lobby(
            &mut app,
            lobby::Event::DeviceNotice {
                kind: DeviceKind::Speaker,
                reason: FallbackReason::OpenFailed,
                selection: None,
            },
        );
        assert_eq!(
            app.device_notice,
            Some((DeviceKind::Speaker, FallbackReason::OpenFailed))
        );
        on_lobby(&mut app, lobby::Event::Devices(DeviceInventory::default()));
        on_lobby(&mut app, lobby::Event::Stopped);
    }

    #[test]
    fn a_lobby_notice_commits_the_selection_in_force() {
        // The lobby reports the same notice shape the media thread does, and its
        // mic-switch fallback (`lobby::switch_mic`) carries `Some(Default)`; the
        // pre-join screen must commit it, or its picker keeps ticking a device
        // that did not open. Reverting either commit arm must fail here.
        use openroom_client_media::device_select::DeviceId;
        let mut app = app_for_tests();
        app.mic_device = DeviceSelection::Specific(DeviceId::new("mic-gone"));
        app.speaker_device = DeviceSelection::Specific(DeviceId::new("spk-gone"));

        on_lobby(
            &mut app,
            lobby::Event::DeviceNotice {
                kind: DeviceKind::Mic,
                reason: FallbackReason::Lost,
                selection: Some(DeviceSelection::Default),
            },
        );
        assert_eq!(
            app.mic_device,
            DeviceSelection::Default,
            "the lobby notice left the pre-join tick on a microphone that did not open"
        );

        on_lobby(
            &mut app,
            lobby::Event::DeviceNotice {
                kind: DeviceKind::Speaker,
                reason: FallbackReason::OpenFailed,
                selection: Some(DeviceSelection::Default),
            },
        );
        assert_eq!(
            app.speaker_device,
            DeviceSelection::Default,
            "the lobby notice left the pre-join tick on a speaker that did not open"
        );
    }

    #[test]
    fn the_pre_join_tick_samples_the_lobby_meter() {
        // The Tick arm samples the lobby's lock-free level slot; the clock that
        // schedules those ticks on the pre-join screen is
        // `wants_lobby_frame_clock`, tested on its own below.
        let mut app = to_prejoin_for_test();
        let slot = app.lobby.as_ref().expect("a preview").mic_level();
        media::store_mic_level(&slot, 0.6);
        let _ = update(&mut app, Message::Tick);
        assert!(
            app.mic_level > 0.5,
            "the lobby meter was not sampled: {}",
            app.mic_level
        );
    }

    #[test]
    fn the_pre_join_screen_asks_for_a_lobby_frame_clock() {
        // The preview is a picture and a meter with no event stream of its own,
        // so its screen needs the per-vsync clock; a screen with no preview
        // does not. This is the predicate the subscription gates the clock on.
        let mut app = app_for_tests();
        assert!(!wants_lobby_frame_clock(&app));
        app.lobby = Some(lobby::Handle::start(
            lobby::Config::default(),
            crate::camera::Source::None,
        ));
        assert!(wants_lobby_frame_clock(&app));
    }

    #[test]
    fn escaping_the_pre_join_screen_releases_the_lobby() {
        // Esc is the other way off the pre-join screen; it must release the
        // preview's devices exactly as the Back button does.
        let mut app = to_prejoin_for_test();
        assert!(app.lobby.is_some());
        let _ = on_escape(&mut app);
        assert_eq!(app.screen, Screen::Welcome);
        assert!(
            app.lobby.is_none(),
            "Esc left the preview holding the camera and microphone"
        );
    }

    #[test]
    fn a_missing_name_is_refused_before_anything_else() {
        let app = app_for_tests();
        let notice = validate(&app, false).unwrap_err();
        assert_eq!(notice.heading, i18n::t(Lang::Vi, K::ErrNameRequired));
    }

    #[test]
    fn a_live_meeting_presents_at_60_hz_and_a_synthetic_grid_at_30() {
        assert_eq!(meeting_fps(true), 60, "a live share must present at 60 Hz");
        assert_eq!(
            meeting_fps(false),
            30,
            "the synthetic budget grid stays at 30 fps"
        );
        assert_ne!(LIVE_FPS, MEETING_FPS, "the two clocks must be distinct");
    }

    #[test]
    fn a_live_meeting_runs_the_coarse_housekeeping_clock_unless_a_probe_asks_for_60hz() {
        // An ordinary live meeting no longer ticks its grid at 60 Hz: video
        // motion arrives as media nudges and the grid ticker only does
        // housekeeping. A budget probe keeps the old 60 Hz cadence so its
        // measurement baseline is unchanged.
        assert_eq!(
            grid_fps(true, false),
            HOUSEKEEPING_FPS,
            "a normal live meeting must run the coarse housekeeping clock"
        );
        const {
            assert!(
                HOUSEKEEPING_FPS < LIVE_FPS,
                "the housekeeping clock must be much coarser than the old live pump"
            )
        }
        assert_eq!(
            grid_fps(true, true),
            LIVE_FPS,
            "a live budget probe keeps the 60 Hz measurement clock"
        );
        assert_eq!(
            grid_fps(false, false),
            MEETING_FPS,
            "the synthetic grid keeps the 30 fps budget clock"
        );
    }

    #[test]
    fn a_missing_room_is_refused_once_the_name_is_there() {
        let mut app = app_for_tests();
        app.form.name = "An".into();
        let notice = validate(&app, false).unwrap_err();
        assert_eq!(notice.heading, i18n::t(Lang::Vi, K::ErrRoomRequired));
    }

    #[test]
    fn the_room_id_is_normalised_before_it_travels() {
        let mut app = app_for_tests();
        app.form.name = "An".into();
        // "e" + combining acute is two code points, one character.
        app.form.room = "e\u{301}abc".into();
        let (_, room, _) = validate(&app, false).unwrap();
        assert_eq!(room, "\u{e9}abc");
    }

    #[test]
    fn the_join_card_validates_its_own_field() {
        let mut app = app_for_tests();
        app.form.name = "An".into();
        app.form.join_room = "ab".into(); // under the 4-char default
        let notice = validate(&app, true).unwrap_err();
        // The length numbers live in the filled heading (no raw {min}/{max}
        // placeholders) and there is no duplicated detail sentence.
        assert!(
            notice.heading.contains('4') && !notice.heading.contains('{'),
            "the heading carries the filled length: {}",
            notice.heading
        );
        assert!(notice.detail.is_none(), "no duplicated detail sentence");
    }

    #[test]
    fn a_share_press_opens_the_picker_and_a_chosen_row_starts_it() {
        // The 1-monitor laptop defect: Share used to auto-start the only display.
        // It must always open the picker, and only a chosen row may start a
        // share on that exact target. The live handle is the idle meeting the
        // dock draws; nothing is sent on the auto-start path, so this proves the
        // picker opened by the model's own state.
        use crate::media::ScreenReply;

        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.share_targets = vec![(
            CaptureTarget::Monitor(1),
            TargetLabel::Monitor {
                number: 1,
                size: Some((1920, 1080)),
                primary: true,
            },
        )];
        app.share_target = CaptureTarget::Primary;
        app.screen_share = Some(ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        });

        let _ = update(&mut app, Message::ToggleShare);
        assert!(
            app.share_picker_open,
            "Share must open the picker, whatever the display count"
        );
        assert_eq!(
            app.share_target,
            CaptureTarget::Primary,
            "a Share press auto-started a target instead of opening the picker"
        );

        let _ = update(&mut app, Message::StartShare(CaptureTarget::Monitor(1)));
        assert_eq!(
            app.share_target,
            CaptureTarget::Monitor(1),
            "the chosen row did not become the share target"
        );
        assert!(
            !app.share_picker_open,
            "choosing a row must close the picker"
        );
    }

    #[test]
    fn a_chosen_window_row_dispatches_a_share_on_that_exact_window() {
        // The headline behaviour the picker exists for: the command the model
        // hands the media thread names the row the user clicked, not the
        // primary display. The handle records what it was sent, so deleting
        // the dispatch - or reverting the target to `Primary` - fails here.
        use crate::media::{Command, ScreenReply};

        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.share_picker_open = true;
        app.screen_share = Some(ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        });

        let chosen = CaptureTarget::Window {
            hwnd: 4242,
            process_name: "chrome.exe".to_string(),
            class_name: "Chrome_WidgetWin_1".to_string(),
            minimized: false,
            width: 1280,
            height: 720,
        };
        // The window start is a chain, not a dispatch: StartShare records
        // the target and asks after the maximized state, SelfMaximized
        // runs the restore and foreground steps, and only BeginCapture
        // (then its affinity reply) actually sends. Drive each reply the
        // runtime would deliver and pin what is (not yet) sent at each.
        let sent = |app: &App| {
            app.meeting
                .as_ref()
                .and_then(|meeting| meeting.live.as_ref())
                .expect("the live meeting")
                .handle
                .sent_commands()
        };
        let _ = update(&mut app, Message::StartShare(chosen.clone()));
        assert!(!app.share_picker_open, "starting a share closes the picker");
        assert_eq!(app.share_target, chosen);
        assert_eq!(app.pending_capture_target, Some(chosen.clone()));
        assert!(
            sent(&app)
                .iter()
                .all(|command| !matches!(command, Command::SetScreen { on: true, .. })),
            "SetScreen went out before the restore/foreground chain: {:?}",
            sent(&app)
        );

        let share_id = app
            .active_share_start_id
            .expect("the window start is in flight");
        let _ = update(&mut app, Message::SelfMaximized(share_id, false));
        let _ = update(
            &mut app,
            Message::BeginCapture(share_id, chosen.clone(), None),
        );
        assert!(
            app.share_capture_intent,
            "BeginCapture did not set the intent"
        );
        assert!(
            sent(&app)
                .iter()
                .all(|command| !matches!(command, Command::SetScreen { on: true, .. })),
            "SetScreen went out before the affinity reply: {:?}",
            sent(&app)
        );

        let _ = update(&mut app, Message::CaptureExcluded(share_id, true));
        assert_eq!(
            app.pending_capture_target, None,
            "the reply did not spend the pending start"
        );
        assert!(
            matches!(
                sent(&app).as_slice(),
                [
                    Command::SetShareAudio(false),
                    Command::SetScreen { on: true, target }
                ] if *target == chosen
            ),
            "the affinity reply did not dispatch SetScreen on the chosen window: {:?}",
            sent(&app)
        );
    }

    #[test]
    fn a_chosen_browser_tab_row_dispatches_a_share_on_that_exact_tab() {
        // The tab twin of the window chain above: StartShare records the
        // BrowserTab target (its identity - runtime id and index - carried
        // on the target itself), SelfMaximized runs the restore/foreground
        // steps, and only BeginCapture (then its affinity reply) sends.
        // Deleting a step, or reverting the target to Primary/a window,
        // fails here; the exact SetScreen target also pins the carried
        // tab_index/runtime_id through the whole chain.
        use crate::media::{Command, ScreenReply};

        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.share_picker_open = true;
        app.screen_share = Some(ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        });

        let chosen = CaptureTarget::BrowserTab {
            hwnd: 0x1234,
            browser_name: "Chrome".to_string(),
            window_title: "Inbox - Gmail".to_string(),
            tab_title: "Inbox (2)".to_string(),
            tab_index: 1,
            runtime_id: vec![4, 5, 6],
        };
        let sent = |app: &App| {
            app.meeting
                .as_ref()
                .and_then(|meeting| meeting.live.as_ref())
                .expect("the live meeting")
                .handle
                .sent_commands()
        };
        let _ = update(&mut app, Message::StartShare(chosen.clone()));
        assert!(!app.share_picker_open, "starting a share closes the picker");
        assert_eq!(app.share_target, chosen);
        assert_eq!(app.pending_capture_target, Some(chosen.clone()));
        assert!(
            sent(&app)
                .iter()
                .all(|command| !matches!(command, Command::SetScreen { on: true, .. })),
            "SetScreen went out before the restore/foreground chain: {:?}",
            sent(&app)
        );

        let share_id = app
            .active_share_start_id
            .expect("the tab start is in flight");
        let _ = update(&mut app, Message::SelfMaximized(share_id, false));
        assert!(
            sent(&app)
                .iter()
                .all(|command| !matches!(command, Command::SetScreen { on: true, .. })),
            "SetScreen went out after SelfMaximized, before BeginCapture: {:?}",
            sent(&app)
        );

        let _ = update(
            &mut app,
            Message::BeginCapture(share_id, chosen.clone(), Some(Ok("selection"))),
        );
        assert!(
            app.share_capture_intent,
            "BeginCapture did not set the intent"
        );
        assert!(
            sent(&app)
                .iter()
                .all(|command| !matches!(command, Command::SetScreen { on: true, .. })),
            "SetScreen went out before the affinity reply: {:?}",
            sent(&app)
        );

        let _ = update(&mut app, Message::CaptureExcluded(share_id, true));
        assert_eq!(
            app.pending_capture_target, None,
            "the reply did not spend the pending start"
        );
        assert!(
            matches!(
                sent(&app).as_slice(),
                [
                    Command::SetShareAudio(false),
                    Command::SetScreen { on: true, target }
                ] if *target == chosen
            ),
            "the affinity reply did not dispatch SetScreen on the chosen tab: {:?}",
            sent(&app)
        );
    }

    #[test]
    fn the_headphones_acknowledgement_is_per_meeting() {
        // ADR-0030's echo-off arm: the warning is visible until the
        // participant says they are on headphones, and the statement is about
        // the meeting in progress, not a stored preference.
        let mut app = app_for_tests();
        assert!(!app.headphones_ack);
        let _ = update(&mut app, Message::AckHeadphones);
        assert!(app.headphones_ack, "the ack must hold for the meeting");
        let _ = update(&mut app, Message::LeaveMeeting);
        assert!(
            !app.headphones_ack,
            "leaving cleared it, so the next meeting warns again"
        );
    }

    /// Every command the test meeting's handle was sent, in order.
    fn live_commands(app: &App) -> Vec<crate::media::Command> {
        app.meeting
            .as_ref()
            .and_then(|meeting| meeting.live.as_ref())
            .expect("a live meeting")
            .handle
            .sent_commands()
    }

    /// Whether the handle was sent any `SetMicMuted` with the given argument.
    fn sent_mic(app: &App, muted: bool) -> bool {
        live_commands(app)
            .iter()
            .any(|command| matches!(command, crate::media::Command::SetMicMuted(m) if *m == muted))
    }

    #[test]
    fn push_to_talk_unmutes_a_muted_mic_and_restores_it_on_release() {
        // The product rule: while `Space` is held the microphone transmits, and
        // the release puts back the state from before the press. A muted mic is
        // unmuted on the way down and muted again on the way up.
        use crate::media::MicReply;
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        meeting.mic = Some(MicReply {
            sending: false,
            control_enabled: true,
        });
        app.meeting = Some(meeting);

        let _ = on_ptt_press(&mut app);
        assert!(app.ptt_active, "a press with a usable mic must talk");
        assert!(
            sent_mic(&app, false),
            "a muted mic must be unmuted while talking"
        );

        // Auto-repeat while the key is held must not send a second unmute.
        let _ = on_ptt_press(&mut app);
        let unmutes = live_commands(&app)
            .iter()
            .filter(|command| matches!(command, crate::media::Command::SetMicMuted(false)))
            .count();
        assert_eq!(unmutes, 1, "a held key sent more than one unmute");

        let _ = on_ptt_release(&mut app);
        assert!(!app.ptt_active, "the release must end push-to-talk");
        assert!(
            sent_mic(&app, true),
            "the mic must go back to muted on release"
        );
    }

    #[test]
    fn push_to_talk_on_an_open_mic_changes_nothing() {
        // A participant already talking keeps talking: the press sends no
        // command and the release puts nothing back.
        use crate::media::MicReply;
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        meeting.mic = Some(MicReply {
            sending: true,
            control_enabled: true,
        });
        app.meeting = Some(meeting);

        let _ = on_ptt_press(&mut app);
        assert!(app.ptt_active);
        let _ = on_ptt_release(&mut app);
        assert!(!app.ptt_active);
        assert!(
            live_commands(&app).is_empty(),
            "push-to-talk touched an already-open mic"
        );
    }

    #[test]
    fn push_to_talk_is_refused_under_a_strict_host_mute() {
        // The mic belongs to the host until they release it, so there is no
        // talk to push: the press is refused and nothing is sent.
        use crate::media::MicReply;
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        meeting.mic = Some(MicReply {
            sending: false,
            control_enabled: false,
        });
        app.meeting = Some(meeting);

        let _ = on_ptt_press(&mut app);
        assert!(!app.ptt_active, "a host-held mic must not open on Space");
        assert!(
            live_commands(&app).is_empty(),
            "a refused push-to-talk sent a command"
        );
    }

    #[test]
    fn losing_window_focus_ends_push_to_talk() {
        // The key-up that would end push-to-talk is delivered to whatever took
        // focus, so a blur is the only event that can end it — and it must put
        // the microphone back.
        use crate::media::MicReply;
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        meeting.mic = Some(MicReply {
            sending: false,
            control_enabled: true,
        });
        app.meeting = Some(meeting);

        let _ = on_ptt_press(&mut app);
        assert!(app.ptt_active);
        let _ = update(&mut app, Message::WindowFocused(false));
        assert!(!app.ptt_active, "a blur must end push-to-talk");
        assert!(
            sent_mic(&app, true),
            "the mic was left open across the blur"
        );
    }

    #[test]
    fn losing_focus_cancels_a_floating_bar_drag() {
        // A drag followed globally must never survive a blur: with no pointer
        // grab left, the next move would keep dragging the bar.
        let mut app = app_for_tests();
        app.ann_drag = Some(crate::pen::DragState {
            anchor: iced::Point::new(10.0, 10.0),
            origin: iced::Point::new(0.0, 0.0),
        });
        let _ = update(&mut app, Message::WindowFocused(false));
        assert!(app.ann_drag.is_none(), "a blur left the bar dragging");
        app.ann_drag = Some(crate::pen::DragState {
            anchor: iced::Point::new(10.0, 10.0),
            origin: iced::Point::new(0.0, 0.0),
        });
        let _ = update(&mut app, Message::GlobalDragCancel);
        assert!(app.ann_drag.is_none(), "a cancel left the bar dragging");
    }

    #[test]
    fn losing_focus_mid_pen_stroke_cancels_it_and_the_hud_is_not_held() {
        use std::time::{Duration, Instant};
        let mut app = app_for_tests();
        app.window_fullscreen = true;
        app.pen.armed = true;
        app.pen.press(iced::Point::new(0.2, 0.2), 0);
        app.pen.drag_point(iced::Point::new(0.3, 0.3), 0);
        assert!(app.pen.stroke.is_some() && app.pen.pointer_down);
        assert!(
            stage_hud_held(&app),
            "an active stroke did not hold the HUD"
        );

        let _ = update(&mut app, Message::WindowFocused(false));
        assert!(
            app.pen.stroke.is_none(),
            "focus loss left the stroke in flight"
        );
        assert!(!app.pen.pointer_down, "focus loss left the pointer down");
        assert!(!stage_hud_held(&app), "focus loss left the HUD held");
        // With the stroke abandoned the fullscreen HUD can idle again.
        app.stage_hud
            .poke_at(Instant::now() - Duration::from_secs(3));
        let _ = update(&mut app, Message::Tick);
        assert!(
            app.stage_hud.idle,
            "a focus-lost stroke kept the fullscreen HUD awake"
        );
    }

    #[test]
    fn push_to_talk_is_refused_while_the_chat_composer_is_up() {
        // The chat face owns the keyboard: Space must reach the composer as a
        // space, not unmute the microphone. Closing the face gives Space back.
        // Negative proof: remove the `PanelTab::Chat` guard in `on_ptt_press` and
        // the first assertion below fails (the press talks).
        use crate::media::MicReply;
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        meeting.mic = Some(MicReply {
            sending: false,
            control_enabled: true,
        });
        app.meeting = Some(meeting);

        // Chat open: Space is typing, not talking.
        app.panel = Some(PanelTab::Chat);
        let _ = on_ptt_press(&mut app);
        assert!(
            !app.ptt_active,
            "Space talked while the chat composer was up"
        );
        assert!(
            live_commands(&app).is_empty(),
            "a refused push-to-talk sent a command"
        );

        // The face closed: Space talks again, exactly as it did before.
        app.panel = None;
        let _ = on_ptt_press(&mut app);
        assert!(app.ptt_active, "Space stopped talking after chat closed");
        assert!(
            sent_mic(&app, false),
            "the mic did not open after chat closed"
        );
    }

    #[test]
    fn the_push_to_talk_key_is_the_space_bar() {
        assert!(is_space(&Key::Named(Named::Space)));
        assert!(is_space(&Key::Character(" ".into())));
        assert!(!is_space(&Key::Named(Named::Tab)));
        assert!(!is_space(&Key::Character("a".into())));
    }

    #[test]
    fn page_keys_turn_the_gallery_page_and_sync_priorities() {
        use openroom_client_media::policy::Priority;
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        let mut live = live_for_tests();
        live.layout.publishers = (0..25).map(|i| format!("p{i}")).collect();
        live.gallery_page_size = 9;
        meeting.live = Some(live);
        app.meeting = Some(meeting);

        let gallery_page = |app: &App| {
            app.meeting
                .as_ref()
                .expect("meeting")
                .live
                .as_ref()
                .expect("live")
                .gallery_page
        };
        let sent_priorities = |app: &App| -> Vec<(usize, Priority)> {
            live_commands(app)
                .into_iter()
                .filter_map(|command| match command {
                    crate::media::Command::Priority { slot, priority } => Some((slot, priority)),
                    _ => None,
                })
                .collect()
        };
        let no_modifiers = keyboard::Modifiers::default();

        // The first turn lands on page 1 and the first sync sends that
        // page's whole set: its nine Visible, everyone else Hidden.
        let _ = on_key_pressed(&mut app, Key::Named(Named::PageDown), no_modifiers);
        assert_eq!(gallery_page(&app), 1, "PageDown did not turn the page");
        let sent = sent_priorities(&app);
        assert_eq!(sent.len(), 25, "the first sync did not send every slot");
        assert!(sent.iter().all(|(slot, priority)| {
            (*slot >= 9 && *slot < 18 && *priority == Priority::Visible)
                || ((*slot < 9 || *slot >= 18) && *priority == Priority::Hidden)
        }));

        // The next turn sends only the slots that flipped: page 1's nine go
        // Hidden and the last page's seven become Visible.
        let _ = on_key_pressed(&mut app, Key::Named(Named::PageDown), no_modifiers);
        assert_eq!(gallery_page(&app), 2);
        assert_eq!(sent_priorities(&app).len(), 25 + 16);

        // PageUp turns back, and turning past the first page clamps at 0.
        let _ = on_key_pressed(&mut app, Key::Named(Named::PageUp), no_modifiers);
        assert_eq!(gallery_page(&app), 1);
        let _ = on_key_pressed(&mut app, Key::Named(Named::PageUp), no_modifiers);
        let _ = on_key_pressed(&mut app, Key::Named(Named::PageUp), no_modifiers);
        assert_eq!(gallery_page(&app), 0, "PageUp turned past the first page");

        // The pager's own message takes the same route, clamped at the end.
        let _ = update(&mut app, Message::GalleryPageDelta(99));
        assert_eq!(
            gallery_page(&app),
            2,
            "the delta did not clamp to the last page"
        );
    }

    #[test]
    fn page_keys_are_refused_over_a_panel_a_modal_or_the_stage() {
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        let mut live = live_for_tests();
        live.layout.publishers = (0..25).map(|i| format!("p{i}")).collect();
        live.gallery_page_size = 9;
        meeting.live = Some(live);
        app.meeting = Some(meeting);
        let gallery_page = |app: &App| {
            app.meeting
                .as_ref()
                .expect("meeting")
                .live
                .as_ref()
                .expect("live")
                .gallery_page
        };
        let no_modifiers = keyboard::Modifiers::default();

        // The device modal owns the keyboard while it is up.
        app.devices_open = true;
        let _ = on_key_pressed(&mut app, Key::Named(Named::PageDown), no_modifiers);
        assert_eq!(
            gallery_page(&app),
            0,
            "PageDown turned under the device modal"
        );
        app.devices_open = false;

        // So does the side drawer, on either of its faces.
        app.panel = Some(PanelTab::Chat);
        let _ = on_key_pressed(&mut app, Key::Named(Named::PageDown), no_modifiers);
        assert_eq!(
            gallery_page(&app),
            0,
            "PageDown turned under the side drawer"
        );
        app.panel = None;

        // And while a screen presents, the strip owns the cameras.
        app.meeting
            .as_mut()
            .expect("meeting")
            .live
            .as_mut()
            .expect("live")
            .share
            .presenter = Some("p0".to_string());
        let _ = on_key_pressed(&mut app, Key::Named(Named::PageDown), no_modifiers);
        assert_eq!(gallery_page(&app), 0, "PageDown turned while presenting");

        assert!(
            live_commands(&app).is_empty(),
            "a refused page key sent a command"
        );
    }

    #[test]
    fn the_meter_refuses_a_level_the_microphone_is_not_sending() {
        // The capture tap runs before the send loop's mute gate, so on a muted
        // pass the slot can still hold the last live block. A tick must not draw
        // it: the meter shows a level only while the media thread reports the
        // microphone as sending — the same rule that decides whether the dock
        // draws a microphone control at all.
        use crate::media::MicReply;
        let mut meeting = meeting_for_tests();
        let live = live_for_tests();
        // A loud block already in the slot: only the gate can hide it.
        crate::media::store_mic_level(&live.mic, 1.0);
        meeting.live = Some(live);

        meeting.mic = Some(MicReply {
            sending: false,
            control_enabled: true,
        });
        assert_eq!(
            dock_mic_level(Some(&meeting)),
            0.0,
            "a muted microphone showed a live level"
        );

        meeting.mic = Some(MicReply {
            sending: true,
            control_enabled: true,
        });
        assert_eq!(
            dock_mic_level(Some(&meeting)),
            1.0,
            "a sending microphone hid its level"
        );

        meeting.mic = None;
        assert_eq!(
            dock_mic_level(Some(&meeting)),
            0.0,
            "an unreported microphone showed a level"
        );
        assert_eq!(dock_mic_level(None), 0.0, "no meeting showed a level");
    }

    #[test]
    fn a_tick_publishes_the_meter_only_while_the_microphone_sends() {
        // The gate lives in the `Message::Tick` arm, which is where the UI reads
        // the slot; `dock_mic_level`'s own test would still pass if that call
        // were dropped. Seeding the slot loud and driving a tick pins the wiring,
        // not just the helper.
        use crate::media::MicReply;
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        let live = live_for_tests();
        crate::media::store_mic_level(&live.mic, 1.0);
        meeting.live = Some(live);
        meeting.mic = Some(MicReply {
            sending: false,
            control_enabled: true,
        });
        app.meeting = Some(meeting);

        let _ = update(&mut app, Message::Tick);
        assert_eq!(
            app.mic_level, 0.0,
            "a tick drew a level the microphone is not sending"
        );

        app.meeting.as_mut().expect("meeting").mic = Some(MicReply {
            sending: true,
            control_enabled: true,
        });
        let _ = update(&mut app, Message::Tick);
        assert_eq!(
            app.mic_level, 1.0,
            "a tick hid the level of a sending microphone"
        );
    }

    #[test]
    fn a_strict_host_mute_ends_push_to_talk_mid_hold() {
        // The permission can be revoked while the key is held; the press must not
        // outlive it, or the cue would read "Talking" over a gated meter.
        use crate::media::MicReply;
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        meeting.mic = Some(MicReply {
            sending: true,
            control_enabled: true,
        });
        app.meeting = Some(meeting);

        let _ = on_ptt_press(&mut app);
        assert!(app.ptt_active, "an open mic must talk on press");

        let _ = on_media(
            &mut app,
            media::Event::Mic(MicReply {
                sending: false,
                control_enabled: false,
            }),
        );
        assert!(!app.ptt_active, "a strict host mute left push-to-talk held");
    }

    #[test]
    fn the_device_control_opens_the_modal_and_asks_for_an_inventory() {
        // The header control is the modal's only door, and it must ask the
        // media thread for a fresh inventory each time it opens rather than
        // show a stale one from a device the user has since unplugged.
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.share_picker_open = true;

        let _ = update(&mut app, Message::ToggleDevices);
        assert!(
            app.devices_open,
            "the device control did not open the modal"
        );
        assert!(
            !app.share_picker_open,
            "the share picker and the device modal were both up"
        );
        assert!(
            live_commands(&app)
                .iter()
                .any(|command| matches!(command, crate::media::Command::RefreshDevices)),
            "opening the modal did not ask for an inventory"
        );

        let _ = update(&mut app, Message::ToggleDevices);
        assert!(!app.devices_open, "a second press did not close the modal");
    }

    #[test]
    fn opening_the_device_modal_ends_push_to_talk() {
        // Space picks in the panel, so a hold from before the modal opened must
        // not keep the microphone open behind it.
        use crate::media::MicReply;
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        meeting.mic = Some(MicReply {
            sending: false,
            control_enabled: true,
        });
        app.meeting = Some(meeting);

        let _ = on_ptt_press(&mut app);
        assert!(app.ptt_active);

        let _ = update(&mut app, Message::ToggleDevices);
        assert!(app.devices_open);
        assert!(!app.ptt_active, "the modal opened over a held Space");
        assert!(sent_mic(&app, true), "the microphone was left open");
    }

    #[test]
    fn push_to_talk_is_refused_while_the_device_modal_is_open() {
        use crate::media::MicReply;
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        meeting.mic = Some(MicReply {
            sending: false,
            control_enabled: true,
        });
        app.meeting = Some(meeting);
        app.devices_open = true;

        let _ = on_ptt_press(&mut app);
        assert!(
            !app.ptt_active,
            "Space talked while the device panel was up"
        );
        assert!(
            live_commands(&app).is_empty(),
            "a refused press sent a command"
        );
    }

    #[test]
    fn a_device_pick_dispatches_the_switch_and_marks_the_row() {
        // Each section's row must reach the media thread as its own kind's
        // switch, and the model must record the pick so the modal marks it.
        use crate::media::Command;
        use openroom_client_media::device_select::DeviceId;

        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);

        let mic = DeviceSelection::Specific(DeviceId::new("mic-1"));
        let speaker = DeviceSelection::Specific(DeviceId::new("spk-1"));
        let camera = DeviceSelection::Specific(DeviceId::new("cam-1"));

        let _ = update(&mut app, Message::PickMic(mic.clone()));
        let _ = update(&mut app, Message::PickSpeaker(speaker.clone()));
        let _ = update(&mut app, Message::PickCamera(camera.clone()));

        assert_eq!(app.mic_device, mic);
        assert_eq!(app.speaker_device, speaker);
        assert_eq!(app.camera_device, camera);

        let sent = live_commands(&app);
        assert!(
            sent.iter()
                .any(|c| matches!(c, Command::SwitchMic(s) if *s == mic)),
            "no microphone switch was dispatched: {sent:?}"
        );
        assert!(
            sent.iter()
                .any(|c| matches!(c, Command::SwitchSpeaker(s) if *s == speaker)),
            "no speaker switch was dispatched: {sent:?}"
        );
        assert!(
            sent.iter()
                .any(|c| matches!(c, Command::SwitchCamera(s) if *s == camera)),
            "no camera switch was dispatched: {sent:?}"
        );
    }

    #[test]
    fn a_device_pick_clears_the_fallback_notice() {
        // A new pick begins a new attempt, so the line reporting the previous
        // fallback must go rather than sit over the fresh choice.
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.device_notice = Some((DeviceKind::Camera, FallbackReason::Lost));

        let _ = update(&mut app, Message::PickSpeaker(DeviceSelection::Default));
        assert!(
            app.device_notice.is_none(),
            "a new pick left the previous fallback notice up"
        );
    }

    #[test]
    fn a_fallback_notice_from_the_media_thread_is_held() {
        // A live switch that fell back, or a device that went away: the media
        // thread reports it. The pick is kept — were the device to return, the
        // same row works again — so this is a report, not a reset.
        use openroom_client_media::device_select::DeviceId;
        let mut app = app_for_tests();
        app.meeting = Some(meeting_for_tests());
        let sel = DeviceSelection::Specific(DeviceId::new("cam-gone"));
        app.camera_device = sel.clone();

        let _ = on_media(
            &mut app,
            media::Event::DeviceNotice {
                kind: DeviceKind::Camera,
                reason: FallbackReason::Lost,
                selection: None,
            },
        );
        assert_eq!(
            app.device_notice,
            Some((DeviceKind::Camera, FallbackReason::Lost))
        );
        assert_eq!(
            app.camera_device, sel,
            "the notice reset the pick it reported on"
        );
    }

    #[test]
    fn a_mic_fallback_notice_commits_the_selection_in_force() {
        // The bug this fixes: the media thread logged and committed the pick it
        // asked for even when the switch fell back, so the modal's tick kept
        // showing a device that was not open. The notice now carries the
        // selection in force, and the screen commits it.
        use openroom_client_media::device_select::DeviceId;
        let mut app = app_for_tests();
        app.meeting = Some(meeting_for_tests());
        app.mic_device = DeviceSelection::Specific(DeviceId::new("mic-gone"));

        let _ = on_media(
            &mut app,
            media::Event::DeviceNotice {
                kind: DeviceKind::Mic,
                reason: FallbackReason::OpenFailed,
                selection: Some(DeviceSelection::Default),
            },
        );
        assert_eq!(
            app.device_notice,
            Some((DeviceKind::Mic, FallbackReason::OpenFailed))
        );
        assert_eq!(
            app.mic_device,
            DeviceSelection::Default,
            "the notice left the modal ticking a device that is not open"
        );
    }

    #[test]
    fn a_speaker_fallback_notice_commits_the_selection_in_force() {
        // The speaker half of the same fix: the speaker arm of the notice handler
        // must commit the selection in force too, or a speaker switch that fell
        // back (or was refused) leaves the modal ticking a device that is not
        // open. Reverting the `DeviceKind::Speaker` arm must fail here.
        use openroom_client_media::device_select::DeviceId;
        let mut app = app_for_tests();
        app.meeting = Some(meeting_for_tests());
        app.speaker_device = DeviceSelection::Specific(DeviceId::new("spk-gone"));

        let _ = on_media(
            &mut app,
            media::Event::DeviceNotice {
                kind: DeviceKind::Speaker,
                reason: FallbackReason::OpenFailed,
                selection: Some(DeviceSelection::Default),
            },
        );
        assert_eq!(
            app.device_notice,
            Some((DeviceKind::Speaker, FallbackReason::OpenFailed))
        );
        assert_eq!(
            app.speaker_device,
            DeviceSelection::Default,
            "the notice left the modal ticking a speaker that is not open"
        );
    }

    #[test]
    fn an_inventory_from_the_media_thread_fills_the_modal() {
        use openroom_client_media::device_select::{DeviceId, DeviceInfo};
        let mut app = app_for_tests();
        app.devices = DeviceInventory::default();

        let inv = DeviceInventory {
            mics: vec![DeviceInfo {
                id: DeviceId::new("m"),
                label: "Mic".into(),
                is_default: true,
            }],
            speakers: Vec::new(),
            cameras: Vec::new(),
        };
        let _ = on_media(&mut app, media::Event::Devices(inv.clone()));
        assert_eq!(app.devices, inv, "the modal never received the inventory");
    }

    #[test]
    fn closing_the_device_modal_leaves_the_devices_alone() {
        // Close is not "revert": the modal is a view, and a pick has already
        // been applied when the row was clicked.
        use openroom_client_media::device_select::DeviceId;
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.devices_open = true;
        let mic = DeviceSelection::Specific(DeviceId::new("mic-1"));
        app.mic_device = mic.clone();

        let _ = update(&mut app, Message::CloseDevices);
        assert!(!app.devices_open);
        assert_eq!(app.mic_device, mic, "closing the modal changed a device");
        assert!(
            !live_commands(&app)
                .iter()
                .any(|c| matches!(c, crate::media::Command::SwitchMic(_))),
            "closing the modal dispatched a switch"
        );
    }

    #[test]
    fn escape_closes_the_device_modal_before_the_meeting() {
        // Esc belongs to the topmost overlay: an open device modal closes rather
        // than leaving the call or dropping a fullscreen Stage.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.devices_open = true;
        app.window_fullscreen = true;

        let _ = on_escape(&mut app);
        assert!(!app.devices_open, "Esc did not close the device modal");
        assert_eq!(app.screen, Screen::Meeting, "Esc left the meeting instead");
        assert!(app.window_fullscreen, "Esc gave up the fullscreen Stage");
    }

    #[test]
    fn pen_keys_name_their_tools_and_the_surface_follows_the_meeting() {
        let key = |s: &str| Key::Character(s.into());
        assert_eq!(pen_tool_for_key(&key("p")), Some(PenTool::Pen));
        assert_eq!(pen_tool_for_key(&key("H")), Some(PenTool::Highlighter));
        assert_eq!(pen_tool_for_key(&key("e")), Some(PenTool::Eraser));
        assert_eq!(pen_tool_for_key(&key("t")), Some(PenTool::Text));
        assert_eq!(pen_tool_for_key(&key("x")), None);
        assert_eq!(pen_tool_for_key(&Key::Named(Named::Space)), None);

        // The layer precedence: an open whiteboard, then a share session,
        // then the plain Stage.
        let mut app = app_for_tests();
        assert_eq!(pen_surface(&app), PenSurface::Stage);
        app.ann.active = true;
        app.ann.session = 9;
        assert_eq!(pen_surface(&app), PenSurface::Share { session: 9 });
        app.wb.open = true;
        app.wb.active_page = 2;
        assert_eq!(pen_surface(&app), PenSurface::Whiteboard { page: 2 });
    }

    #[test]
    fn escape_closes_the_drawer_before_it_leaves_the_meeting() {
        // The drawer is the nearest thing Esc can dismiss, above the screen's
        // own back step: the meeting stays up and the panel closes. The device
        // modal still outranks it.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.panel = Some(PanelTab::Chat);

        let _ = on_escape(&mut app);
        assert!(app.panel.is_none(), "Esc left the drawer open");
        assert_eq!(app.screen, Screen::Meeting, "Esc left the meeting too");
    }

    #[test]
    fn leaving_a_meeting_closes_the_device_modal() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.devices_open = true;
        app.device_notice = Some((DeviceKind::Camera, FallbackReason::Lost));

        let _ = update(&mut app, Message::LeaveMeeting);
        assert!(!app.devices_open);
        assert!(app.device_notice.is_none());
    }

    #[test]
    fn the_share_picker_and_device_modal_are_never_both_up() {
        // Both are overlays over the grid; two at once would stack panels and
        // each would steal Esc and Space.
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);

        let _ = update(&mut app, Message::ToggleDevices);
        assert!(app.devices_open);
        app.screen_share = Some(crate::media::ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        });
        let _ = update(&mut app, Message::ToggleShare);
        assert!(app.share_picker_open);
        assert!(!app.devices_open, "the picker opened over the device modal");

        let _ = update(&mut app, Message::ToggleDevices);
        assert!(app.devices_open);
        assert!(
            !app.share_picker_open,
            "the device modal opened over the picker"
        );
    }

    /// A meeting with no live thread: enough to drive the paths that drop a
    /// `Live` for the window-mode assertions below.
    fn meeting_for_tests() -> Meeting {
        Meeting {
            grid: crate::grid::Grid::new(30),
            fps: 30,
            name: "An".into(),
            live: None,
            mic: None,
            camera: None,
            stats: None,
            aec: Default::default(),
            render: Default::default(),
        }
    }

    /// A live session backed by the media thread's start path, pointed at an
    /// unreachable base: the thread reports `Failed` and exits, but `Live` is
    /// `Some`, which is the Stage button's precondition. Same pattern as
    /// `media`'s own handle test.
    fn live_for_tests() -> Live {
        let handle = media::Handle::start(
            media::Start {
                base: "https://meet.example".to_string(),
                room: "hop-1".to_string(),
                me: "me".to_string(),
                token: Secret::new("tok_test"),
                cam: false,
                initial_mic_muted: false,
                mic_device: openroom_client_media::device_select::DeviceSelection::Default,
                speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
                camera_device: openroom_client_media::device_select::DeviceSelection::Default,
                display_name: String::new(),
                passcode: String::new(),
                camera_source_override: None,
                publish_override: None,
            },
            0,
        );
        let frames = handle.frames();
        Live::new(handle, frames)
    }

    #[test]
    fn the_tick_feeds_the_probe_the_stage_slot_and_its_generation() {
        // This is the decision the `Message::Tick` arm hands to
        // `Probe::frame_seen`. A `None` there is the leave/share-stop signal
        // that rebases the probe's gap baseline; reverting it to "only when a
        // meeting exists" is what billed a whole absence as one giant gap.
        assert_eq!(
            stage_picture(None),
            None,
            "no meeting must reach the probe as None, not as no sample"
        );

        let mut meeting = meeting_for_tests();
        let mut live = live_for_tests();
        live.layout.publishers = vec!["bob".to_string()];
        live.share.presenter = Some("bob".to_string());
        // One publisher means one camera and one screen: the screen is slot 1.
        let slot = live
            .layout
            .screen_slot_for("bob")
            .expect("bob is subscribed");
        assert_eq!(slot, 1);
        // The live thread never publishes here, so the buffer is built by hand.
        live.frames = std::sync::Arc::new(std::sync::Mutex::new(vec![None; 2]));
        meeting.live = Some(live);

        assert_eq!(
            stage_picture(Some(&meeting)),
            None,
            "a Stage with no picture yields no generation"
        );
        let frame = || std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(2, 2));
        meeting
            .live
            .as_ref()
            .expect("live")
            .frames
            .lock()
            .expect("frames")[slot] = Some((7, frame()));
        assert_eq!(
            stage_picture(Some(&meeting)),
            Some((slot, 7)),
            "the slot is returned with the generation so a presenter change rebases"
        );
        meeting
            .live
            .as_ref()
            .expect("live")
            .frames
            .lock()
            .expect("frames")[slot] = Some((8, frame()));
        assert_eq!(
            stage_picture(Some(&meeting)),
            Some((slot, 8)),
            "a new picture on the same slot is a new generation"
        );

        // The share stops: still a meeting, but nothing on the Stage.
        meeting.live.as_mut().expect("live").share.presenter = None;
        assert_eq!(
            stage_picture(Some(&meeting)),
            None,
            "a stopped share must pass None so the probe rebases"
        );
    }

    #[test]
    fn a_live_layout_stops_ticking_grid_frames_nothing_draws() {
        // The synthetic grid is the picture only with no session, or — before
        // the subscriber layout arrives — with no self-view. Once a layout
        // exists the meeting draws decoded frames, and a self-view draws the
        // person, so no synthetic frame reaches the screen and the tick must not
        // regenerate 25 of them. Reverting the `shows_grid_frames`
        // guard on `Message::Tick` makes the last assertion fail while the first
        // two keep passing.
        let mut app = app_for_tests();
        app.meeting = Some(meeting_for_tests());

        // No session: the grid is the picture, so a tick generates.
        let before = app.meeting.as_ref().expect("meeting").grid.generated();
        let _ = update(&mut app, Message::Tick);
        assert_eq!(
            app.meeting.as_ref().expect("meeting").grid.generated(),
            before + 1,
            "with no session the synthetic grid must advance"
        );

        // A session whose layout has not arrived: still the grid's picture.
        let mut live = live_for_tests();
        live.frames = std::sync::Arc::new(std::sync::Mutex::new(vec![None; 2]));
        app.meeting.as_mut().expect("meeting").live = Some(live);
        let before = app.meeting.as_ref().expect("meeting").grid.generated();
        let _ = update(&mut app, Message::Tick);
        assert_eq!(
            app.meeting.as_ref().expect("meeting").grid.generated(),
            before + 1,
            "a session without a layout still draws the grid"
        );

        // A layout with a publisher: the decoded frames are the picture.
        app.meeting
            .as_mut()
            .expect("meeting")
            .live
            .as_mut()
            .expect("live")
            .layout
            .publishers
            .push("bob".to_string());
        let before = app.meeting.as_ref().expect("meeting").grid.generated();
        let _ = update(&mut app, Message::Tick);
        assert_eq!(
            app.meeting.as_ref().expect("meeting").grid.generated(),
            before,
            "a live layout must not regenerate frames nothing draws"
        );
    }

    #[test]
    fn leaving_a_fullscreen_stage_gives_the_window_back() {
        // The dropped session held the window fullscreen; the restore must clear
        // the app's record of it, or the next Stage reads `false` over a
        // still-fullscreen window. Reverting the `restore_windowed` call in
        // `leave_meeting` makes this fail.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting_for_tests());
        app.window_fullscreen = true;
        let _ = update(&mut app, Message::LeaveMeeting);
        assert!(!app.window_fullscreen, "the window was left fullscreen");
    }

    #[test]
    fn a_media_failure_gives_a_fullscreen_window_back() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting_for_tests());
        app.window_fullscreen = true;
        let _ = update(
            &mut app,
            Message::Media(media::Event::Failed("boom".into())),
        );
        assert!(
            !app.window_fullscreen,
            "a media failure left the window fullscreen"
        );
    }

    #[test]
    fn a_media_end_gives_a_fullscreen_window_back() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting_for_tests());
        app.window_fullscreen = true;
        let _ = update(&mut app, Message::Media(media::Event::Ended));
        assert!(
            !app.window_fullscreen,
            "a session end left the window fullscreen"
        );
    }

    #[test]
    fn a_share_that_ends_gives_a_fullscreen_window_back() {
        // The Stage is what the window mode is for. When the presenter stops, a
        // window still fullscreen would be left showing the camera grid with no
        // dock, no microphone and no leave: the mode has to follow the Stage.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.window_fullscreen = true;

        let _ = update(
            &mut app,
            Message::Media(media::Event::Share(media::ShareState {
                presenter: None,
                policy: "all".into(),
            })),
        );
        assert!(
            !app.window_fullscreen,
            "the share ended and the window stayed fullscreen"
        );

        // A share that starts on a publisher this client subscribes to leaves
        // the mode alone: the Stage is on screen and the person keeps the window
        // they chose.
        {
            let live = app.meeting.as_mut().unwrap().live.as_mut().unwrap();
            live.layout.publishers = vec!["p1".into()];
        }
        app.window_fullscreen = true;
        let _ = update(
            &mut app,
            Message::Media(media::Event::Share(media::ShareState {
                presenter: Some("p1".into()),
                policy: "all".into(),
            })),
        );
        assert!(
            app.window_fullscreen,
            "a share starting dropped the window out of fullscreen"
        );

        // A presenter switch to a late joiner this client does not subscribe to
        // also takes the Stage away: the gate is `is_presenting`, not
        // `presenter == None`, and a window left fullscreen here would show the
        // grid with no toggle.
        app.window_fullscreen = true;
        let _ = update(
            &mut app,
            Message::Media(media::Event::Share(media::ShareState {
                presenter: Some("late-joiner".into()),
                policy: "all".into(),
            })),
        );
        assert!(
            !app.window_fullscreen,
            "a presenter switch to an unsubscribed client left the window fullscreen"
        );
    }

    #[test]
    fn a_layout_that_drops_the_presenter_gives_a_fullscreen_window_back() {
        // The Stage depends on the publisher list, not just the presenter id: a
        // layout with the presenter absent leaves nothing to draw, and the
        // window must not stay fullscreen on the grid.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.window_fullscreen = true;
        {
            let live = app.meeting.as_mut().unwrap().live.as_mut().unwrap();
            live.layout.publishers = vec!["p1".into()];
            live.share.presenter = Some("p1".into());
        }

        // Still subscribed: a layout refresh leaves the window mode alone.
        let _ = update(
            &mut app,
            Message::Media(media::Event::Layout(media::Layout {
                publishers: vec!["p1".into()],
                ..media::Layout::default()
            })),
        );
        assert!(
            app.window_fullscreen,
            "a layout that keeps the presenter dropped fullscreen"
        );

        // The presenter is gone from the offer: restore.
        let _ = update(
            &mut app,
            Message::Media(media::Event::Layout(media::Layout::default())),
        );
        assert!(
            !app.window_fullscreen,
            "the presenter left the offer and the window stayed fullscreen"
        );
    }

    #[test]
    fn the_capture_exclusion_follows_the_local_share() {
        // Fix 3, in intent form: the window is excluded from desktop
        // capture from BeginCapture (before the capture opens) until the
        // share ends, so the captured display cannot contain the Stage
        // mirroring itself. The media thread's replies only drive the
        // trailing sync: a claiming reply (not yet sharing) must NOT
        // flicker the exclusion off, which is the transient reset the
        // intent exists to prevent. A stop clears it; a platform refusal
        // drops the optimistic flag so the Stage draws the static card
        // rather than a recursive preview.
        use crate::media::{Command, ScreenReply};

        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.screen_share = Some(ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        });
        let reply = |sharing: bool, claiming: bool| {
            media::Event::Screen(media::ScreenReply {
                sharing,
                claiming,
                control: true,
                error: None,
                target_closed: false,
                tab_paused: false,
                tab_closed: false,
            })
        };
        let sent = |app: &App| {
            app.meeting
                .as_ref()
                .and_then(|meeting| meeting.live.as_ref())
                .expect("the live meeting")
                .handle
                .sent_commands()
        };

        // The monitor start reaches BeginCapture at once: the intent is
        // set and the exclusion pre-issued optimistically, but SetScreen
        // waits for the affinity reply.
        app.share_picker_open = true;
        let _ = update(&mut app, Message::StartShare(CaptureTarget::Monitor(1)));
        assert!(app.share_capture_intent, "the start did not set the intent");
        assert!(
            app.capture_excluded,
            "the start did not pre-issue the exclusion"
        );
        assert!(
            sent(&app)
                .iter()
                .all(|command| !matches!(command, Command::SetScreen { on: true, .. })),
            "SetScreen went out before the affinity reply: {:?}",
            sent(&app)
        );
        let share_id = app
            .active_share_start_id
            .expect("the share start is in flight");
        let _ = update(&mut app, Message::CaptureExcluded(share_id, true));
        assert!(
            sent(&app).iter().any(|command| matches!(
                command,
                Command::SetScreen {
                    on: true,
                    target: CaptureTarget::Monitor(1)
                }
            )),
            "the affinity reply did not dispatch SetScreen: {:?}",
            sent(&app)
        );

        // The claiming reply: still not sharing, but the intent holds, so
        // the trailing sync must not clear the exclusion mid-start.
        let _ = update(&mut app, Message::Media(reply(false, true)));
        assert!(
            app.share_capture_intent && app.capture_excluded,
            "the claiming reply flickered the exclusion off"
        );
        let _ = update(&mut app, Message::Media(reply(true, false)));
        assert!(app.capture_excluded, "a running share lost its exclusion");

        // A refusal the window thread reports drops the flag the optimistic
        // state had set, so the Stage stops drawing a preview it cannot make
        // safe.
        let _ = update(&mut app, Message::CaptureExcluded(share_id, false));
        assert!(
            !app.capture_excluded,
            "a refused exclusion stayed marked applied"
        );

        // One retry per share session (the intentional change from the old
        // latch-forever): the refusal cleared the attempted marker, so the
        // next media event re-issues the call and the optimistic flag comes
        // back. A second refusal spends the retry and latches for the rest
        // of this session, so the Stage keeps its static card instead of
        // flickering the unsafe preview back on every later event.
        let _ = update(&mut app, Message::Media(reply(true, false)));
        assert!(
            app.capture_excluded,
            "the one retry after a refusal did not re-issue the exclusion"
        );
        let _ = update(&mut app, Message::CaptureExcluded(share_id, false));
        assert!(!app.capture_excluded, "the retried refusal stayed applied");
        let _ = update(&mut app, Message::Media(reply(true, false)));
        assert!(
            !app.capture_excluded,
            "a second refusal was retried again within the same share session"
        );

        // The stop reply ends the intent with the share, and the trailing
        // sync clears the exclusion.
        let _ = update(&mut app, Message::Media(reply(false, false)));
        assert!(
            !app.share_capture_intent && !app.capture_excluded,
            "a stopped share left the intent or the exclusion behind"
        );

        // The next share session gets a fresh retry (and a fresh pre-issue).
        app.share_picker_open = true;
        let _ = update(&mut app, Message::StartShare(CaptureTarget::Monitor(1)));
        assert!(
            app.share_capture_intent && app.capture_excluded,
            "a new share session did not start excluded again"
        );
    }

    #[test]
    fn the_capture_exclusion_want_follows_sharing_and_the_gate() {
        assert!(capture_exclusion_want(true, true));
        assert!(
            !capture_exclusion_want(true, false),
            "gate off never excludes"
        );
        assert!(!capture_exclusion_want(false, true));
        assert!(!capture_exclusion_want(false, false));
    }

    #[test]
    fn a_gate_off_share_never_excludes_and_sends_one_none_task() {
        use crate::media::ScreenReply;
        let mut app = app_for_tests();
        app.screen_share = Some(ScreenReply {
            sharing: true,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        });
        app.share_capture_intent = true;
        let _ = sync_capture_exclusion_gate(&mut app, false);
        assert!(!app.capture_excluded, "gate off excluded the window");
        assert!(
            app.capture_exclusion_none_sent,
            "the gate-off share did not send its one WDA_NONE task"
        );
        // The stop resets the one-shot (and the retry) for the next session.
        app.screen_share = Some(ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        });
        app.share_capture_intent = false;
        let _ = sync_capture_exclusion_gate(&mut app, false);
        assert!(
            !app.capture_exclusion_none_sent,
            "the stop kept the one-shot spent forever"
        );
    }

    #[test]
    fn starting_a_window_share_exits_fullscreen_but_a_monitor_share_does_not() {
        use crate::media::ScreenReply;
        // Window target: the fullscreen Stage would cover the shared window
        // from its first frame, so the start gives the window back.
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.share_picker_open = true;
        app.window_fullscreen = true;
        app.screen_share = Some(ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        });
        let window_target = CaptureTarget::Window {
            hwnd: 4242,
            process_name: "chrome.exe".to_string(),
            class_name: "Chrome_WidgetWin_1".to_string(),
            minimized: false,
            width: 1280,
            height: 720,
        };
        let _ = update(&mut app, Message::StartShare(window_target));
        assert!(
            app.window_fullscreen,
            "the fullscreen Stage was given back before the maximized reply"
        );
        // The reply drives the restore: fullscreen is exited and the
        // maximized state is spent on un-maximizing, in the same step.
        let share_id = app
            .active_share_start_id
            .expect("the window start is in flight");
        let _ = update(&mut app, Message::SelfMaximized(share_id, true));
        assert!(
            !app.window_fullscreen,
            "a window share started over a fullscreen Stage"
        );
        assert!(
            !app.window_maximized,
            "a maximized window stayed maximized into a window share"
        );
        // Monitor target: unaffected, fullscreen stays.
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.share_picker_open = true;
        app.window_fullscreen = true;
        app.screen_share = Some(ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        });
        let _ = update(&mut app, Message::StartShare(CaptureTarget::Monitor(1)));
        assert!(
            app.window_fullscreen,
            "a monitor share disturbed a fullscreen Stage"
        );
        assert!(
            app.share_capture_intent,
            "a monitor share did not set the capture intent at its start"
        );
    }

    #[test]
    fn a_windowed_session_drops_without_a_window_task() {
        // The mirror of the three above: with no fullscreen to give back, the
        // restore is a no-op and the flag simply stays false.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting_for_tests());
        assert!(!app.window_fullscreen);
        let _ = update(&mut app, Message::LeaveMeeting);
        assert!(!app.window_fullscreen);
    }

    #[test]
    fn the_fullscreen_action_records_the_window_mode() {
        // The Stage button's `SetFullscreen` must land on the app's flag, or
        // `restore_windowed` is always a no-op and a fullscreen Stage is
        // stranded on leave/failure/end — the bug this hotfix exists to fix.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);

        let _ = update(
            &mut app,
            Message::Stage(meeting::StageMsg::SetFullscreen(true)),
        );
        assert!(
            app.window_fullscreen,
            "fullscreen was not recorded on the app"
        );

        let _ = update(
            &mut app,
            Message::Stage(meeting::StageMsg::SetFullscreen(false)),
        );
        assert!(
            !app.window_fullscreen,
            "leaving fullscreen was not recorded"
        );
    }

    #[test]
    fn escape_from_fullscreen_then_windowed_meeting_is_noop() {
        // Esc used to drop the call from a fullscreen Stage: the one key a person
        // presses to get out of fullscreen left the meeting instead. It must give
        // the window back and stay in the room; a second Esc, now windowed, does
        // nothing — Esc never leaves a meeting, only the Leave button does.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.window_fullscreen = true;

        let _ = on_escape(&mut app);
        assert!(!app.window_fullscreen, "Esc left the window fullscreen");
        assert_eq!(
            app.screen,
            Screen::Meeting,
            "Esc dropped the call instead of leaving fullscreen"
        );

        let _ = on_escape(&mut app);
        assert_eq!(
            app.screen,
            Screen::Meeting,
            "a windowed Esc left the meeting"
        );
        assert!(
            !app.window_fullscreen,
            "a windowed Esc brought fullscreen back"
        );
        assert!(app.meeting.is_some(), "a windowed Esc ended the meeting");
    }
    #[test]
    fn escape_closes_settings_before_fullscreen_or_leaving() {
        // The settings overlay is the newest panel, so Esc closes it and
        // nothing else: not the fullscreen it sits over, and not the call.
        // A second Esc then gives the window back, as it always has.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.window_fullscreen = true;
        app.settings_open = true;

        let _ = on_escape(&mut app);
        assert!(!app.settings_open, "Esc did not close the settings overlay");
        assert!(
            app.window_fullscreen,
            "Esc gave back fullscreen under settings"
        );
        assert_eq!(
            app.screen,
            Screen::Meeting,
            "Esc left the call under settings"
        );

        let _ = on_escape(&mut app);
        assert!(
            !app.window_fullscreen,
            "the second Esc no longer leaves fullscreen"
        );
        assert_eq!(app.screen, Screen::Meeting);
    }

    #[test]
    fn one_escape_closes_a_modal_even_with_the_pen_armed() {
        // The pen opens armed; Esc must still mean the topmost overlay first.
        // This goes through the key handler (not `on_escape` directly), which
        // is where the pen's disarm guard used to run too early.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.settings_open = true;
        // The pen is off on entry now; arm it to test the Esc precedence.
        app.pen.toggle_armed();
        assert!(app.pen.armed);

        let _ = on_key_pressed(
            &mut app,
            Key::Named(Named::Escape),
            keyboard::Modifiers::default(),
        );
        assert!(
            !app.settings_open,
            "the armed pen swallowed Esc meant for the settings overlay"
        );
        assert!(app.pen.armed, "closing the modal also disarmed the pen");
    }

    #[test]
    fn escape_still_closes_the_drawer_and_exits_fullscreen_with_the_pen_armed() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.panel = Some(crate::screens::PanelTab::People);
        app.pen.toggle_armed();
        assert!(app.pen.armed);

        let _ = on_key_pressed(
            &mut app,
            Key::Named(Named::Escape),
            keyboard::Modifiers::default(),
        );
        assert!(
            app.panel.is_none(),
            "the armed pen swallowed Esc meant for the drawer"
        );
        assert!(app.pen.armed, "closing the drawer also disarmed the pen");

        app.window_fullscreen = true;
        let _ = on_key_pressed(
            &mut app,
            Key::Named(Named::Escape),
            keyboard::Modifiers::default(),
        );
        assert!(
            !app.window_fullscreen,
            "the armed pen swallowed Esc meant for fullscreen"
        );
        assert!(app.pen.armed, "leaving fullscreen also disarmed the pen");

        // With nothing else to close, Esc is the pen's.
        let _ = on_key_pressed(
            &mut app,
            Key::Named(Named::Escape),
            keyboard::Modifiers::default(),
        );
        assert!(
            !app.pen.armed,
            "Esc did not disarm the pen on the bare Stage"
        );
    }

    #[test]
    fn escape_closes_settings_before_exiting_fullscreen() {
        // Settings over a fullscreen Stage: Esc closes the overlay only and
        // leaves both the fullscreen window and the meeting untouched.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.window_fullscreen = true;
        app.settings_open = true;

        let _ = on_escape(&mut app);
        assert!(!app.settings_open, "Esc did not close the settings overlay");
        assert!(
            app.window_fullscreen,
            "Esc gave back fullscreen under settings"
        );
        assert_eq!(app.screen, Screen::Meeting, "Esc left the meeting");
        assert!(app.meeting.is_some(), "Esc ended the meeting");
    }

    #[test]
    fn escape_closes_the_share_picker_before_the_meeting() {
        // The share picker used to be invisible to Esc: in a windowed meeting
        // Esc went straight past it and left the call. It now closes first.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.share_picker_open = true;

        let _ = on_escape(&mut app);
        assert!(!app.share_picker_open, "Esc did not close the share picker");
        assert_eq!(app.screen, Screen::Meeting, "Esc left the meeting");
        assert!(app.meeting.is_some(), "Esc ended the meeting");
    }

    #[test]
    fn escape_disarms_remove_confirmation_before_closing_the_drawer() {
        // A pending remove confirmation inside the drawer is disarmed by Esc
        // alone: the drawer itself stays open for the next Esc.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.panel = Some(PanelTab::People);
        app.remove_pending = Some("peer-to-remove".to_string());

        let _ = on_escape(&mut app);
        assert!(
            app.remove_pending.is_none(),
            "Esc did not disarm the remove confirmation"
        );
        assert_eq!(
            app.panel,
            Some(PanelTab::People),
            "Esc closed the drawer instead of disarming"
        );
        assert_eq!(app.screen, Screen::Meeting, "Esc left the meeting");
        assert!(app.meeting.is_some(), "Esc ended the meeting");
    }

    #[test]
    fn escape_cascade_overlay_then_fullscreen_then_noop() {
        // The full ladder in one meeting: settings, then fullscreen, then
        // nothing — Esc has no third act that ends the call.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.window_fullscreen = true;
        app.settings_open = true;

        let _ = on_escape(&mut app);
        assert!(
            !app.settings_open && app.window_fullscreen,
            "Esc#1 did not close only the settings overlay"
        );
        assert_eq!(app.screen, Screen::Meeting);

        let _ = on_escape(&mut app);
        assert!(!app.window_fullscreen, "Esc#2 did not leave fullscreen");
        assert_eq!(app.screen, Screen::Meeting);

        let _ = on_escape(&mut app);
        assert_eq!(app.screen, Screen::Meeting, "Esc#3 left the meeting");
        assert!(
            !app.window_fullscreen && app.meeting.is_some(),
            "Esc#3 changed the meeting at all"
        );
    }

    #[test]
    fn escape_closes_settings_in_the_lobby_before_going_back() {
        // On the pre-join screen the settings overlay still outranks the
        // screen's own back step: Esc#1 closes it and stays in the lobby.
        let mut app = to_prejoin_for_test();
        app.settings_open = true;

        let _ = on_escape(&mut app);
        assert!(!app.settings_open, "Esc did not close the settings overlay");
        assert_eq!(app.screen, Screen::Prejoin, "Esc left the lobby early");
        assert!(app.lobby.is_some(), "Esc released the preview early");
    }

    #[test]
    fn reaction_digits_map_and_gate() {
        // The picker's order, 1..4, and nothing else.
        let key = |s: &str| Key::Character(s.into());
        assert_eq!(
            reaction_kind_for_key(&key("1")),
            Some(ReactionKind::ThumbsUp)
        );
        assert_eq!(reaction_kind_for_key(&key("2")), Some(ReactionKind::Clap));
        assert_eq!(reaction_kind_for_key(&key("3")), Some(ReactionKind::Heart));
        assert_eq!(reaction_kind_for_key(&key("4")), Some(ReactionKind::Laugh));
        assert_eq!(reaction_kind_for_key(&key("5")), None);
        assert_eq!(reaction_kind_for_key(&key("a")), None);
        // Plain digits only with the picker open, in a live meeting.
        assert!(reaction_digit_action(true, false, false, false, true));
        assert!(!reaction_digit_action(false, false, false, false, true));
        assert!(!reaction_digit_action(true, false, false, false, false));
        // Alt+digit from anywhere in a live meeting, never with Ctrl/Logo.
        assert!(reaction_digit_action(false, true, false, false, true));
        assert!(!reaction_digit_action(false, true, true, false, true));
        assert!(!reaction_digit_action(true, false, false, true, true));
    }

    #[test]
    fn whiteboard_text_edit_suppresses_shortcuts_and_esc_cancels() {
        // While the inline text field is up it owns the keyboard: Ctrl+Z is
        // suppressed whole (no undo fires under typing, the edit stands),
        // and Esc cancels the edit — after which shortcuts work again.
        let mut app = app_for_tests();
        app.wb.open = true;
        app.wb.text_edit = Some(WbTextEdit {
            pos: NormPoint { x: 1, y: 2 },
            value: "hi".into(),
        });
        assert!(crate::whiteboard::shortcuts_suppressed(
            app.wb.text_edit.is_some()
        ));
        let seq_before = app.wb.next_local_seq;
        let _ = on_key_pressed(
            &mut app,
            Key::Character("z".into()),
            keyboard::Modifiers::CTRL,
        );
        assert_eq!(app.wb.next_local_seq, seq_before, "no undo fired");
        assert!(
            app.wb.text_edit.is_some(),
            "Ctrl+Z neither committed nor cancelled the edit"
        );
        let _ = on_key_pressed(
            &mut app,
            Key::Named(Named::Escape),
            keyboard::Modifiers::default(),
        );
        assert!(app.wb.text_edit.is_none(), "Esc cancelled the edit");
        assert!(!crate::whiteboard::shortcuts_suppressed(
            app.wb.text_edit.is_some()
        ));
    }

    #[test]
    fn a_reaction_broadcast_lands_on_the_senders_overlay_and_starts_the_ticker() {
        let mut app = app_for_tests();
        app.meeting = Some(seated_meeting_for_tests());
        app.roster = vec![
            roster_entry("me", "An", "host"),
            roster_entry("bob", "Bob", "guest"),
        ];
        let bob_id = sender_id_for_participant("bob");
        let _ = update(
            &mut app,
            Message::Media(media::Event::ReactionReceived {
                sender_id: bob_id,
                kind: ReactionKind::Heart,
                seq: 9,
            }),
        );
        assert_eq!(app.reaction_overlay.active_count(), 1);
        let active = &app.reaction_overlay.active()[0];
        assert_eq!(active.participant_id, "bob");
        assert_eq!(active.kind, ReactionKind::Heart);
        assert_eq!(active.seq, 9);
        assert!(
            app.reaction_ticker.is_some(),
            "the ticker starts on first reaction"
        );

        // An unknown sender drops rather than anchoring by guess.
        let _ = update(
            &mut app,
            Message::Media(media::Event::ReactionReceived {
                sender_id: sender_id_for_participant("ghost"),
                kind: ReactionKind::Clap,
                seq: 10,
            }),
        );
        assert_eq!(app.reaction_overlay.active_count(), 1);

        // Presence clearing (the leave path) takes the overlay, ticker and
        // picker down with the room.
        app.reactions_picker_open = true;
        clear_presence(&mut app);
        assert!(app.reaction_overlay.is_empty());
        assert!(app.reaction_ticker.is_none());
        assert!(!app.reactions_picker_open);
    }
    #[test]
    fn escape_action_precedence_table() {
        // The whole ladder, no app needed: each overlay tier wins over
        // everything below it, fullscreen included, and a windowed meeting
        // with nothing open maps to NoOp — never to leaving.
        use EscapeAction::*;
        let act = |screen, settings, devices, picker, reactions, panel, remove, fs| {
            escape_action(
                screen, settings, devices, picker, reactions, panel, remove, fs,
            )
        };
        // Overlay tiers, top to bottom, each over a fullscreen meeting.
        assert_eq!(
            act(Screen::Meeting, true, true, true, false, true, true, true),
            CloseSettings
        );
        assert_eq!(
            act(Screen::Meeting, false, true, true, false, true, true, true),
            CloseDevices
        );
        assert_eq!(
            act(Screen::Meeting, false, false, true, false, true, true, true),
            CloseSharePicker
        );
        assert_eq!(
            act(Screen::Meeting, false, false, false, true, true, true, true),
            CloseReactions
        );
        assert_eq!(
            act(
                Screen::Meeting,
                false,
                false,
                false,
                false,
                true,
                true,
                true
            ),
            DisarmRemove
        );
        assert_eq!(
            act(
                Screen::Meeting,
                false,
                false,
                false,
                false,
                true,
                false,
                true
            ),
            ClosePanel
        );
        // The screen's own step, with no overlay up.
        assert_eq!(
            act(
                Screen::Meeting,
                false,
                false,
                false,
                false,
                false,
                false,
                true
            ),
            ExitFullscreen
        );
        assert_eq!(
            act(
                Screen::Meeting,
                false,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            NoOp
        );
        assert_eq!(
            act(
                Screen::Welcome,
                false,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            NoOp
        );
        assert_eq!(
            act(
                Screen::Prejoin,
                false,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            GoBack
        );
        assert_eq!(
            act(
                Screen::Share,
                false,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            GoBack
        );
        // Overlays also outrank the back step on the lobby screens.
        assert_eq!(
            act(
                Screen::Prejoin,
                true,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            CloseSettings
        );
        assert_eq!(
            act(
                Screen::Share,
                false,
                true,
                false,
                false,
                false,
                false,
                false
            ),
            CloseDevices
        );
    }

    #[test]
    fn fullscreen_toggle_action_precedence_table() {
        // The whole gate, no app needed: a live meeting with nothing up
        // toggles, and every overlay tier, every other screen, and a
        // meeting with no live session refuse. The helper takes no
        // fullscreen input, so the Toggle row holds in either window
        // state by construction; the cycle test below drives both.
        use FullscreenToggleAction::*;
        let act = |screen, settings, devices, picker, reactions, panel, remove, live| {
            fullscreen_toggle_action(
                screen, settings, devices, picker, reactions, panel, remove, live,
            )
        };
        assert_eq!(
            act(
                Screen::Meeting,
                false,
                false,
                false,
                false,
                false,
                false,
                true
            ),
            Toggle
        );
        // Each overlay alone refuses, live meeting notwithstanding.
        assert_eq!(
            act(
                Screen::Meeting,
                true,
                false,
                false,
                false,
                false,
                false,
                true
            ),
            NoOp
        );
        assert_eq!(
            act(
                Screen::Meeting,
                false,
                true,
                false,
                false,
                false,
                false,
                true
            ),
            NoOp
        );
        assert_eq!(
            act(
                Screen::Meeting,
                false,
                false,
                true,
                false,
                false,
                false,
                true
            ),
            NoOp
        );
        assert_eq!(
            act(
                Screen::Meeting,
                false,
                false,
                false,
                true,
                false,
                false,
                true
            ),
            NoOp
        );
        assert_eq!(
            act(
                Screen::Meeting,
                false,
                false,
                false,
                false,
                true,
                false,
                true
            ),
            NoOp
        );
        assert_eq!(
            act(
                Screen::Meeting,
                false,
                false,
                false,
                false,
                false,
                true,
                true
            ),
            NoOp
        );
        // No other screen toggles, and a meeting without a live session
        // has no Stage to put fullscreen.
        assert_eq!(
            act(
                Screen::Welcome,
                false,
                false,
                false,
                false,
                false,
                false,
                true
            ),
            NoOp
        );
        assert_eq!(
            act(
                Screen::Prejoin,
                false,
                false,
                false,
                false,
                false,
                false,
                true
            ),
            NoOp
        );
        assert_eq!(
            act(
                Screen::Share,
                false,
                false,
                false,
                false,
                false,
                false,
                true
            ),
            NoOp
        );
        assert_eq!(
            act(
                Screen::Meeting,
                false,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            NoOp
        );
    }

    #[test]
    fn f_key_toggles_fullscreen_in_a_live_meeting_and_cycles_in_sync() {
        // F is the keyboard twin of the Stage button: it must land on the
        // same app flag meeting::on_stage sets, so the button, Esc, and
        // every leave/failure path stay in sync with the window mode. The
        // window task itself is unobservable in a unit test; the flag is
        // the synced state.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        let no_modifiers = keyboard::Modifiers::default();

        let _ = on_key_pressed(&mut app, Key::Character("f".into()), no_modifiers);
        assert!(
            app.window_fullscreen,
            "the first F did not enter fullscreen"
        );
        let _ = on_key_pressed(&mut app, Key::Character("f".into()), no_modifiers);
        assert!(
            !app.window_fullscreen,
            "the second F did not leave fullscreen"
        );
        let _ = on_key_pressed(&mut app, Key::Character("f".into()), no_modifiers);
        assert!(
            app.window_fullscreen,
            "the third F did not re-enter fullscreen"
        );
        // Uppercase F (how Shift+F arrives) toggles too.
        let _ = on_key_pressed(&mut app, Key::Character("F".into()), no_modifiers);
        assert!(
            !app.window_fullscreen,
            "uppercase F did not leave fullscreen"
        );
    }

    #[test]
    fn f_key_is_refused_under_overlays_and_without_a_live_session() {
        // Behind any overlay F does nothing — the window must not toggle
        // under a modal, a drawer, or a pending remove confirmation. The
        // Chat panel refuses too, as the typing-safety pin: a typed f in
        // the composer face never becomes a window toggle.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        let no_modifiers = keyboard::Modifiers::default();
        let press_f = |app: &mut App| {
            let _ = on_key_pressed(app, Key::Character("f".into()), no_modifiers);
        };

        app.settings_open = true;
        press_f(&mut app);
        assert!(
            !app.window_fullscreen,
            "F toggled under the settings overlay"
        );
        app.settings_open = false;

        app.devices_open = true;
        press_f(&mut app);
        assert!(!app.window_fullscreen, "F toggled under the device modal");
        app.devices_open = false;

        app.share_picker_open = true;
        press_f(&mut app);
        assert!(!app.window_fullscreen, "F toggled under the share picker");
        app.share_picker_open = false;

        app.panel = Some(PanelTab::Chat);
        press_f(&mut app);
        assert!(!app.window_fullscreen, "F toggled under the chat panel");
        app.panel = Some(PanelTab::People);
        press_f(&mut app);
        assert!(!app.window_fullscreen, "F toggled under the people panel");
        app.panel = None;

        app.remove_pending = Some("peer-to-remove".to_string());
        press_f(&mut app);
        assert!(
            !app.window_fullscreen,
            "F toggled under a remove confirmation"
        );
        app.remove_pending = None;

        // With nothing up, the same press toggles: the refusals above were
        // the overlays, not a dead key.
        press_f(&mut app);
        assert!(
            app.window_fullscreen,
            "F did not toggle once the overlays cleared"
        );

        // A meeting with no live session (the synthetic grid) refuses too:
        // there is no Stage for fullscreen to act on.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting_for_tests());
        let _ = on_key_pressed(&mut app, Key::Character("f".into()), no_modifiers);
        assert!(!app.window_fullscreen, "F toggled without a live session");
    }

    #[test]
    fn f_and_esc_preserve_the_active_share() {
        // Toggling the window is not stopping the share: F goes through
        // meeting::on_stage (flag, refit, window task) and Esc's
        // ExitFullscreen through restore_windowed, and neither touches who
        // is presenting or this client's own share reply. Checked for this
        // client presenting (presenter "me", sharing) and for a remote
        // presenter being viewed (presenter "other", not sharing).
        use crate::media::ScreenReply;
        let build = |presenter: &str, sharing: bool| -> App {
            let mut app = app_for_tests();
            app.screen = Screen::Meeting;
            let mut meeting = meeting_for_tests();
            let mut live = live_for_tests();
            live.share.presenter = Some(presenter.to_string());
            meeting.live = Some(live);
            app.meeting = Some(meeting);
            app.screen_share = Some(ScreenReply {
                sharing,
                claiming: false,
                control: true,
                error: None,
                target_closed: false,
                tab_paused: false,
                tab_closed: false,
            });
            app
        };

        for (presenter, sharing) in [("me", true), ("other", false)] {
            let expected_share = ScreenReply {
                sharing,
                claiming: false,
                control: true,
                error: None,
                target_closed: false,
                tab_paused: false,
                tab_closed: false,
            };
            let mut app = build(presenter, sharing);

            let _ = on_key_pressed(
                &mut app,
                Key::Character("f".into()),
                keyboard::Modifiers::default(),
            );
            assert!(
                app.window_fullscreen,
                "F did not enter fullscreen while {} presents",
                presenter
            );
            assert_eq!(
                app.meeting
                    .as_ref()
                    .expect("meeting")
                    .live
                    .as_ref()
                    .expect("live")
                    .share
                    .presenter,
                Some(presenter.to_string()),
                "F changed who is presenting"
            );
            assert_eq!(
                app.screen_share,
                Some(expected_share.clone()),
                "F changed this client's share state"
            );

            let _ = on_escape(&mut app);
            assert!(
                !app.window_fullscreen,
                "Esc did not leave fullscreen while {} presents",
                presenter
            );
            assert_eq!(
                app.meeting
                    .as_ref()
                    .expect("meeting")
                    .live
                    .as_ref()
                    .expect("live")
                    .share
                    .presenter,
                Some(presenter.to_string()),
                "Esc changed who is presenting"
            );
            assert_eq!(
                app.screen_share,
                Some(expected_share),
                "Esc changed this client's share state"
            );
            assert_eq!(app.screen, Screen::Meeting, "Esc left the meeting");
        }
    }

    #[test]
    fn f_key_with_ctrl_alt_or_logo_held_is_no_op_and_x_never_toggles() {
        // Character keys are modifier-sensitive: Ctrl+F, Alt+F and Meta+F
        // must not toggle (they belong to other commands or none), an
        // unrelated character never toggles, and Shift alone still does —
        // Shift+F arrives as uppercase "F" with SHIFT held.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);

        for modifiers in [
            keyboard::Modifiers::CTRL,
            keyboard::Modifiers::ALT,
            keyboard::Modifiers::LOGO,
        ] {
            let _ = on_key_pressed(&mut app, Key::Character("f".into()), modifiers);
            assert!(!app.window_fullscreen, "a modified F toggled fullscreen");
        }
        let _ = on_key_pressed(
            &mut app,
            Key::Character("F".into()),
            keyboard::Modifiers::CTRL,
        );
        assert!(
            !app.window_fullscreen,
            "Ctrl+uppercase F toggled fullscreen"
        );

        let _ = on_key_pressed(
            &mut app,
            Key::Character("x".into()),
            keyboard::Modifiers::default(),
        );
        assert!(!app.window_fullscreen, "x toggled fullscreen");

        let _ = on_key_pressed(
            &mut app,
            Key::Character("F".into()),
            keyboard::Modifiers::SHIFT,
        );
        assert!(app.window_fullscreen, "Shift+F did not toggle fullscreen");
    }

    #[test]
    fn f_key_auto_repeat_does_not_toggle() {
        // Holding F repeats KeyPressed; only the first press toggles, or a
        // held key would flap the window on and off. The repeat flag is
        // read in on_key, before on_key_pressed is consulted.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        let f_press = |repeat: bool| keyboard::Event::KeyPressed {
            key: Key::Character("f".into()),
            modified_key: Key::Character("f".into()),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyF),
            location: keyboard::Location::Standard,
            modifiers: keyboard::Modifiers::default(),
            text: Some("f".into()),
            repeat,
        };

        let _ = on_key(&mut app, f_press(true));
        assert!(!app.window_fullscreen, "a repeated F toggled fullscreen");
        let _ = on_key(&mut app, f_press(false));
        assert!(app.window_fullscreen, "the first F press did not toggle");
        let _ = on_key(&mut app, f_press(true));
        assert!(app.window_fullscreen, "a repeated F toggled back");
    }

    #[test]
    fn the_gallery_keys_are_refused_while_settings_is_open() {
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        let mut live = live_for_tests();
        live.layout.publishers = (0..25).map(|i| format!("p{i}")).collect();
        live.gallery_page_size = 9;
        meeting.live = Some(live);
        app.meeting = Some(meeting);
        app.settings_open = true;

        let _ = on_gallery_page_key(&mut app, 1);
        let _ = on_gallery_page_key(&mut app, -1);
        let page = app
            .meeting
            .as_ref()
            .expect("meeting")
            .live
            .as_ref()
            .expect("live")
            .gallery_page;
        assert_eq!(page, 0, "a page key turned the gallery under settings");
    }

    #[test]
    fn push_to_talk_is_refused_while_settings_is_open() {
        use crate::media::MicReply;
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        meeting.mic = Some(MicReply {
            sending: false,
            control_enabled: true,
        });
        app.meeting = Some(meeting);
        app.settings_open = true;

        let _ = on_ptt_press(&mut app);
        assert!(!app.ptt_active, "Space talked while settings was up");
        assert!(
            live_commands(&app).is_empty(),
            "a refused press sent a command"
        );
    }

    #[test]
    fn set_ns_and_set_aec_each_flip_only_their_own_atomic_and_file() {
        // The NS counterpart of the AEC test below, plus independence: each
        // flip must move only its own live flag and its own persisted field.
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        let path = std::env::temp_dir().join(format!(
            "zr-settings-test-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_file(&path);
        app.settings_path = path.clone();
        let handle = app
            .meeting
            .as_ref()
            .expect("meeting")
            .live
            .as_ref()
            .expect("live")
            .handle
            .clone();
        let aec_before = handle
            .aec_enabled()
            .load(std::sync::atomic::Ordering::Relaxed);
        let aec_file_before = crate::settings::load(&path).aec3_enabled;
        let _ = update(&mut app, Message::SetNs(false));
        assert!(
            !handle
                .ns_enabled()
                .load(std::sync::atomic::Ordering::Relaxed),
            "SetNs(false) did not clear the live NS flag"
        );
        assert_eq!(
            handle
                .aec_enabled()
                .load(std::sync::atomic::Ordering::Relaxed),
            aec_before,
            "SetNs changed the AEC flag"
        );
        assert!(
            !crate::settings::load(&path).rnnoise_enabled,
            "SetNs(false) was not persisted"
        );
        assert_eq!(
            crate::settings::load(&path).aec3_enabled,
            aec_file_before,
            "SetNs changed the persisted AEC choice"
        );
        let _ = update(&mut app, Message::SetNs(true));
        assert!(
            handle
                .ns_enabled()
                .load(std::sync::atomic::Ordering::Relaxed),
            "SetNs(true) did not set the live NS flag"
        );
        assert_eq!(
            handle
                .aec_enabled()
                .load(std::sync::atomic::Ordering::Relaxed),
            aec_before,
            "SetNs(true) changed the AEC flag"
        );
        let _ = update(&mut app, Message::SetAec(false));
        assert!(
            !handle
                .aec_enabled()
                .load(std::sync::atomic::Ordering::Relaxed),
            "SetAec(false) did not clear the live AEC flag"
        );
        assert!(
            handle
                .ns_enabled()
                .load(std::sync::atomic::Ordering::Relaxed),
            "SetAec changed the NS flag"
        );
        assert!(
            !crate::settings::load(&path).aec3_enabled,
            "SetAec(false) was not persisted"
        );
        assert!(
            crate::settings::load(&path).rnnoise_enabled,
            "SetAec changed the persisted NS choice"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn set_aec_updates_the_atomic_the_meeting_seed_and_the_file() {
        // The settings flip has three effects that must land together: the
        // live flag the send thread polls, the meeting's echo-warning seed,
        // and the persisted file the next launch loads. The hardware radio
        // rides the same path (atomic code + file).
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        let path = std::env::temp_dir().join(format!(
            "zr-settings-test-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_file(&path);
        app.settings_path = path.clone();

        let _ = update(&mut app, Message::SetAec(false));
        // Cloned: the assertions below read the handle across further
        // update calls, which a borrow of app would not survive.
        let handle = app
            .meeting
            .as_ref()
            .expect("meeting")
            .live
            .as_ref()
            .expect("live")
            .handle
            .clone();
        assert!(
            !handle
                .aec_enabled()
                .load(std::sync::atomic::Ordering::Relaxed),
            "SetAec(false) did not clear the live flag"
        );
        assert_eq!(
            app.meeting.as_ref().expect("meeting").aec,
            crate::media::AecChoice::HeadsetOnly,
            "SetAec(false) did not re-seed the echo warning"
        );
        assert!(
            !crate::settings::load(&path).aec3_enabled,
            "SetAec(false) was not persisted"
        );

        let _ = update(&mut app, Message::SetAec(true));
        assert!(
            handle
                .aec_enabled()
                .load(std::sync::atomic::Ordering::Relaxed),
            "SetAec(true) did not set the live flag"
        );
        assert!(
            app.meeting.as_ref().expect("meeting").aec.cancels_echo(),
            "SetAec(true) did not restore a cancelling seed"
        );

        let _ = update(
            &mut app,
            Message::SetHwEncode(crate::settings::HwEncodeChoice::Software),
        );
        assert_eq!(
            crate::settings::choice_from_atomic(&handle.hw_policy()),
            crate::settings::HwEncodeChoice::Software,
            "SetHwEncode did not store the choice code"
        );
        assert_eq!(
            crate::settings::load(&path).hw_video_policy,
            crate::settings::HwEncodeChoice::Software,
            "SetHwEncode was not persisted"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// A meeting whose self-view camera is `Running`: `meeting_for_tests` plus a
    /// live session and a camera reply, the shape a one-person room has the
    /// instant they join.
    fn live_self_view_for_tests() -> Meeting {
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        meeting.camera = Some(crate::media::CameraReply {
            state: CameraState::Running,
            counters: openroom_client_media::camera_supervisor::Counters::default(),
            last_error: None,
        });
        meeting
    }

    /// A `PreviewFrame` carrying a blank picture, for the preview slots.
    fn preview_frame(generation: u64) -> crate::screen::PreviewFrame {
        crate::screen::PreviewFrame {
            generation,
            frame: std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(2, 2)),
        }
    }

    #[test]
    fn a_recorded_video_set_asks_for_no_redraw() {
        // The comparison is against what was last presented: record the current
        // picture and nothing is different, so nothing is redrawn.
        let mut app = app_for_tests();
        app.meeting = Some(meeting_for_tests());
        app.video_presented = Some(video_frame_set(&app));
        assert!(
            !should_redraw_video(&app),
            "an unchanged picture asked for a redraw"
        );
    }

    #[test]
    fn an_advanced_tile_generation_asks_for_a_redraw() {
        // The synthetic grid's picture counter advances with its clock; the
        // moment one drawn picture changes, the set differs.
        let mut app = app_for_tests();
        app.meeting = Some(meeting_for_tests());
        app.video_presented = Some(video_frame_set(&app));
        assert!(!should_redraw_video(&app), "nothing moved yet");
        app.meeting.as_mut().expect("meeting").grid.tick();
        assert!(
            should_redraw_video(&app),
            "an advanced generation did not read as a change"
        );
    }

    #[test]
    fn a_self_view_turning_off_asks_for_a_redraw() {
        // FIX-L1: turning the camera off empties the preview slot, so the
        // self-view becomes a name card. That is the picture vanishing, and it
        // must read as a change on the next comparison rather than waiting for a
        // media message.
        let mut app = app_for_tests();
        app.meeting = Some(live_self_view_for_tests());
        {
            let live = app
                .meeting
                .as_ref()
                .expect("meeting")
                .live
                .as_ref()
                .expect("live");
            *live.camera_preview.lock().expect("camera preview") = Some(preview_frame(1));
        }
        app.video_presented = Some(video_frame_set(&app));
        assert!(!should_redraw_video(&app), "the picture has not moved yet");

        // What the media loop does on Off: empty the slot.
        {
            let live = app
                .meeting
                .as_ref()
                .expect("meeting")
                .live
                .as_ref()
                .expect("live");
            *live.camera_preview.lock().expect("camera preview") = None;
        }
        assert!(
            should_redraw_video(&app),
            "the camera turning off did not read as a change"
        );
    }

    #[test]
    fn a_started_share_asks_for_a_redraw() {
        // The local share's preview is the Stage; its first encoded frame must
        // repaint even though no gallery cell changed.
        let mut app = app_for_tests();
        app.meeting = Some(live_self_view_for_tests());
        app.video_presented = Some(video_frame_set(&app));
        assert!(!should_redraw_video(&app), "nothing shared yet");
        let live = app
            .meeting
            .as_ref()
            .expect("meeting")
            .live
            .as_ref()
            .expect("live");
        *live.preview.lock().expect("preview") = Some(preview_frame(1));
        assert!(
            should_redraw_video(&app),
            "a started share did not read as a change"
        );
    }

    #[test]
    fn an_advanced_camera_preview_asks_for_a_redraw_with_the_cells_unchanged() {
        // The preview slot is carried separately from the gallery cells, so a
        // camera advancing before its tile draws the new picture still reads as
        // motion. The cells are the synthetic grid and, with no tick, do not
        // move: only the preview slot changed.
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        {
            let live = app
                .meeting
                .as_ref()
                .expect("meeting")
                .live
                .as_ref()
                .expect("live");
            *live.camera_preview.lock().expect("camera preview") = Some(preview_frame(1));
        }
        let before = video_frame_set(&app);
        app.video_presented = Some(before.clone());
        {
            let live = app
                .meeting
                .as_ref()
                .expect("meeting")
                .live
                .as_ref()
                .expect("live");
            *live.camera_preview.lock().expect("camera preview") = Some(preview_frame(2));
        }
        let after = video_frame_set(&app);
        assert_eq!(before.cells, after.cells, "a gallery cell changed");
        assert_eq!(before.stage, after.stage, "the Stage changed");
        assert_eq!(
            before.screen_preview, after.screen_preview,
            "the share changed"
        );
        assert_eq!(
            before.camera_preview,
            Some(1),
            "the baseline slot was not 1"
        );
        assert_eq!(after.camera_preview, Some(2), "the advanced slot was not 2");
        assert!(
            should_redraw_video(&app),
            "an advanced camera preview did not read as a change"
        );
    }

    #[test]
    fn a_fullscreen_meeting_with_an_unchanged_picture_asks_for_frame_events() {
        // Fullscreen in a live meeting keeps the per-vsync pump: a single
        // `Resized` redraw's present may not compose on DX12 borderless
        // fullscreen, so the pump re-presents every vsync while fullscreen
        // (`.opencode/zr-cua-loop/phase2a2-dx12/diag-fullscreen-freeze.md`).
        // With the picture unchanged and no probe, the fullscreen-meeting term
        // is what asks. Removing that term and restoring the
        // `!wants_frame_events` assertion makes this fail — the negative proof.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting_for_tests());
        app.probe = None;
        app.video_presented = Some(video_frame_set(&app));
        app.window_fullscreen = true;
        assert!(
            wants_frame_events(&app),
            "a fullscreen meeting with an unchanged picture asked for no frame events"
        );
    }

    #[test]
    fn a_moving_picture_never_arms_the_per_vsync_pump() {
        // Sprint 1B: video motion is presented by the coalesced media
        // `VideoFrame` nudge (≤30 Hz), so even a moved picture leaves
        // `wants_frame_events` false in a windowed meeting. The key proxy still
        // sees the change, and a fullscreen meeting keeps its compose pump.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting_for_tests());
        app.probe = None;
        app.video_presented = Some(video_frame_set(&app));
        app.window_fullscreen = false;
        assert!(
            !wants_frame_events(&app),
            "a still meeting asked for a frame per vsync"
        );
        app.meeting.as_mut().expect("meeting").grid.tick();
        assert!(
            should_redraw_video(&app),
            "the key proxy did not see the moved picture"
        );
        assert!(
            !wants_frame_events(&app),
            "motion armed the per-vsync pump and defeated the ≤30 Hz coalescer"
        );
        app.window_fullscreen = true;
        assert!(
            wants_frame_events(&app),
            "a fullscreen meeting must keep its compose pump"
        );
    }

    #[test]
    fn fullscreen_without_a_meeting_asks_for_no_frame_events() {
        // The fullscreen pump is gated on a live meeting: the lobby/pre-join
        // never pumps, so a meetingless fullscreen window asks for nothing even
        // with no probe and no recorded picture.
        let mut app = app_for_tests();
        app.meeting = None;
        app.probe = None;
        app.window_fullscreen = true;
        assert!(
            !wants_frame_events(&app),
            "a meetingless fullscreen window pumped frame events"
        );
    }

    /// An app in a presenting live meeting: `bob` publishes and presents, and
    /// the frame buffer is built by hand (the live thread never publishes
    /// here), with the screen in slot 1 — one publisher means one camera and
    /// one screen. Windowed, with no probe: once the baseline is recorded a
    /// still picture must leave `wants_frame_events` false; motion or a
    /// fullscreen window arms it.
    fn presenting_app_for_tests() -> App {
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        let mut live = live_for_tests();
        live.layout.publishers = vec!["bob".to_string()];
        live.share.presenter = Some("bob".to_string());
        assert_eq!(
            live.layout.screen_slot_for("bob"),
            Some(1),
            "bob's screen must be slot 1"
        );
        live.frames = std::sync::Arc::new(std::sync::Mutex::new(vec![None; 2]));
        meeting.live = Some(live);
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting);
        app.probe = None;
        app.window_fullscreen = false;
        app
    }

    /// Write one remote screen generation into slot 1, the way the media
    /// thread publishes it.
    fn write_presenter_frame(
        app: &App,
        generation: u64,
        frame: std::sync::Arc<openroom_client_media::frame::YuvFrame>,
    ) {
        app.meeting
            .as_ref()
            .expect("meeting")
            .live
            .as_ref()
            .expect("live")
            .frames
            .lock()
            .expect("frames")[1] = Some((generation, frame));
    }

    #[test]
    fn a_still_live_meeting_asks_for_no_frame_events_but_a_new_picture_does() {
        // The new invariant: a live meeting with a presenter and publishers,
        // whose recorded picture has not moved, must NOT ask for the per-vsync
        // `frames()` pump. A new picture reads as a change and a coalesced
        // media `VideoFrame` nudge is the message (and redraw) that presents it
        // and advances the baseline back to still.
        let mut app = presenting_app_for_tests();
        let frame = std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(2, 2));
        write_presenter_frame(&app, 7, frame.clone());
        app.video_presented = Some(video_frame_set(&app));
        assert!(
            !should_redraw_video(&app),
            "the recorded picture read as a change"
        );
        assert!(
            !wants_frame_events(&app),
            "a still live meeting with a presenter armed the per-vsync pump"
        );

        write_presenter_frame(&app, 8, frame);
        assert!(
            should_redraw_video(&app),
            "a new screen picture did not read as a change"
        );
        assert!(
            !wants_frame_events(&app),
            "a moved picture armed the per-vsync pump (the coalesced nudge presents it)"
        );

        let _ = update(
            &mut app,
            Message::Media(media::Event::VideoFrame { generation: 1 }),
        );
        assert!(
            !should_redraw_video(&app),
            "the media nudge did not advance the presented baseline"
        );
        assert!(
            !wants_frame_events(&app),
            "the media nudge left the per-vsync pump armed"
        );
    }

    #[test]
    fn video_keys_follow_frame_generation_cards_and_name_changes() {
        let mut app = presenting_app_for_tests();
        // Clear the presenter so the publisher is a placeholder card in slot 0.
        {
            let live = app
                .meeting
                .as_mut()
                .expect("meeting")
                .live
                .as_mut()
                .expect("live");
            live.share.presenter = None;
            live.layout
                .names
                .insert("bob".to_string(), "Bob".to_string());
        }
        app.video_presented = Some(video_frame_set(&app));
        assert!(!should_redraw_video(&app), "a still card read as a change");

        // The shared frame generation is part of the key: a buffer purge or a
        // published picture bumps it even before any slot value is inspected.
        {
            let live = app
                .meeting
                .as_mut()
                .expect("meeting")
                .live
                .as_mut()
                .expect("live");
            live.frame_gen
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        assert!(
            should_redraw_video(&app),
            "a bumped frame generation did not read as a change"
        );
        app.video_presented = Some(video_frame_set(&app));

        // A renamed participant changes the card's label hash.
        {
            let live = app
                .meeting
                .as_mut()
                .expect("meeting")
                .live
                .as_mut()
                .expect("live");
            live.layout
                .names
                .insert("bob".to_string(), "Bobby".to_string());
        }
        assert!(
            should_redraw_video(&app),
            "a renamed card did not read as a change"
        );
        app.video_presented = Some(video_frame_set(&app));

        // Placeholder to picture and picture generation changes both read.
        let frame = std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(2, 2));
        {
            let live = app
                .meeting
                .as_mut()
                .expect("meeting")
                .live
                .as_mut()
                .expect("live");
            live.frames.lock().expect("frames")[0] = Some((3, frame.clone()));
        }
        assert!(
            should_redraw_video(&app),
            "placeholder -> picture did not read as a change"
        );
        app.video_presented = Some(video_frame_set(&app));
        {
            let live = app
                .meeting
                .as_mut()
                .expect("meeting")
                .live
                .as_mut()
                .expect("live");
            live.frames.lock().expect("frames")[0] = Some((4, frame));
        }
        assert!(
            should_redraw_video(&app),
            "an advanced visible slot generation did not read as a change"
        );

        // A gallery page change swaps which camera slots are visible, so the
        // key changes even with every buffer generation untouched.
        {
            let live = app
                .meeting
                .as_mut()
                .expect("meeting")
                .live
                .as_mut()
                .expect("live");
            live.layout.publishers = ["bob", "c2", "c3", "c4", "c5"]
                .iter()
                .map(|id| id.to_string())
                .collect();
            live.gallery_page_size = 4;
            live.gallery_page = 0;
            live.share.presenter = None;
        }
        app.video_presented = Some(video_frame_set(&app));
        {
            let live = app
                .meeting
                .as_mut()
                .expect("meeting")
                .live
                .as_mut()
                .expect("live");
            live.gallery_page = 1;
        }
        assert!(
            should_redraw_video(&app),
            "a gallery page change did not read as a change"
        );
    }

    #[test]
    fn media_nudges_redraw_thirty_frames_without_keeping_a_per_vsync_pump() {
        // Remote screen generations land one by one; each reads as a change,
        // each coalesced media nudge is the redraw that presents it and
        // advances the baseline, and a windowed still meeting leaves the
        // per-vsync pump disarmed between pictures. A fullscreen meeting keeps
        // its DX12 compose pump regardless of picture motion.
        let mut app = presenting_app_for_tests();
        let frame = std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(2, 2));
        write_presenter_frame(&app, 1, frame.clone());
        app.video_presented = Some(video_frame_set(&app));
        assert!(
            !wants_frame_events(&app),
            "a still presenting meeting armed the per-vsync pump"
        );
        for generation in 2..=30u64 {
            if generation == 15 {
                app.window_fullscreen = true;
            }
            if generation == 25 {
                app.window_fullscreen = false;
            }
            write_presenter_frame(&app, generation, frame.clone());
            assert!(
                should_redraw_video(&app),
                "generation {generation} did not read as a change"
            );
            let _ = update(
                &mut app,
                Message::Media(media::Event::VideoFrame { generation }),
            );
            assert!(
                !should_redraw_video(&app),
                "the nudge did not record generation {generation} as presented"
            );
            if generation == 15 {
                assert!(
                    wants_frame_events(&app),
                    "a fullscreen meeting dropped the compose pump"
                );
            }
            if generation == 25 {
                assert!(
                    !wants_frame_events(&app),
                    "leaving fullscreen left the per-vsync pump armed"
                );
            }
        }
        assert!(!app.window_fullscreen);
        assert!(
            !wants_frame_events(&app),
            "the windowed meeting ended with a per-vsync pump armed"
        );
    }

    #[test]
    fn a_live_meeting_without_publishers_stays_quiet_when_still() {
        // Live but alone — the default layout and share, no publishers and no
        // presenter — stays quiet once the baseline is recorded: the old
        // always-on active-video term is gone and nothing arms a pump.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.probe = None;
        app.window_fullscreen = false;
        app.video_presented = Some(video_frame_set(&app));
        assert!(
            !wants_frame_events(&app),
            "a live meeting without publishers pumped frame events"
        );
    }

    #[test]
    fn a_tick_advances_the_baseline_and_leaves_no_pump_armed() {
        // The housekeeping tick is itself a redraw, so it records what it
        // showed as the presented baseline; a windowed meeting with no probe
        // then wants no per-vsync `frames()` pump. (The old RC1 assumption
        // that the tick must leave the picture unrecorded belonged to the
        // always-armed continuity pump this design replaces.)
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting_for_tests());
        app.probe = None;
        app.video_presented = Some(video_frame_set(&app));
        assert!(
            !should_redraw_video(&app),
            "the baseline did not start equal to the picture"
        );
        app.meeting.as_mut().expect("meeting").grid.tick();
        assert!(
            should_redraw_video(&app),
            "an advanced generation did not read as a change"
        );
        let _ = update(&mut app, Message::Tick);
        assert!(
            !should_redraw_video(&app),
            "the tick's own redraw left its picture unrecorded"
        );
        assert!(
            !wants_frame_events(&app),
            "the housekeeping tick left a per-vsync pump armed"
        );
    }

    #[test]
    fn wants_frame_events_terms_keep_probe_and_fullscreen_pumps() {
        // The pure term table: an ordinary windowed meeting asks for no
        // per-vsync frames whether still or moving (video is presented by the
        // coalesced media nudge); a probe always does and a fullscreen meeting
        // keeps its compose pump. Motion is deliberately NOT a term.
        assert!(!wants_frame_events_terms(false, false));
        assert!(
            wants_frame_events_terms(true, false),
            "a probe must still receive per-vsync frame events"
        );
        assert!(
            wants_frame_events_terms(false, true),
            "a fullscreen meeting must keep its compose pump"
        );
    }

    #[test]
    fn a_tick_seeds_the_presented_baseline_when_absent() {
        // With no baseline recorded, the first tick records the current
        // picture as presented (so a still picture asks for no pump), and a
        // later generation advance then reads as a change.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting_for_tests());
        app.probe = None;
        assert!(
            app.video_presented.is_none(),
            "the baseline started recorded"
        );
        let _ = update(&mut app, Message::Tick);
        assert!(
            !should_redraw_video(&app),
            "the first tick did not seed the baseline"
        );
        app.meeting.as_mut().expect("meeting").grid.tick();
        assert!(
            should_redraw_video(&app),
            "an advanced generation after seeding did not read as a change"
        );
    }
    #[test]
    fn the_fullscreen_action_is_a_no_op_without_a_live_session() {
        // The synthetic budget grid has no Stage for fullscreen to act on.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting_for_tests());
        let _ = update(
            &mut app,
            Message::Stage(meeting::StageMsg::SetFullscreen(true)),
        );
        assert!(
            !app.window_fullscreen,
            "the synthetic grid was put fullscreen"
        );
    }

    #[test]
    fn the_room_length_notice_carries_the_numbers_it_names() {
        // Both length failures name the numbers in the heading itself,
        // filled in — never a raw {min}/{max} template — and carry no
        // duplicated detail sentence.
        for error in [
            RoomIdError::TooShort { min: 4 },
            RoomIdError::TooLong { max: 64 },
        ] {
            let notice = room_notice(Lang::Vi, error, &DEFAULT_RULES);
            assert!(
                notice.heading.contains('4'),
                "heading without the min: {}",
                notice.heading
            );
            assert!(
                notice.heading.contains("64"),
                "heading without the max: {}",
                notice.heading
            );
            assert!(
                !notice.heading.contains('{'),
                "heading shows a raw placeholder: {}",
                notice.heading
            );
            assert!(
                notice.detail.is_none(),
                "the length sentence was duplicated into the detail: {:?}",
                notice.detail
            );
        }
    }

    #[test]
    fn a_network_failure_is_retryable_and_a_refusal_is_not() {
        let net = notice_for_failure(
            Lang::Vi,
            &JoinFailure::Network("127.0.0.1:1: refused".into()),
        );
        assert!(net.retryable);
        assert_eq!(net.heading, i18n::t(Lang::Vi, K::ErrNetwork));

        let locked = notice_for_failure(
            Lang::Vi,
            &JoinFailure::Locked {
                server_says: "the room is locked".into(),
            },
        );
        assert!(!locked.retryable);
        assert_eq!(locked.detail.as_deref(), Some("the room is locked"));
    }

    #[test]
    fn a_seated_host_and_guest_differ_only_in_role() {
        let issued = Issued {
            room_id: "hop-1".into(),
            participant_id: "p-1".into(),
            token: "tok_secret".into(),
            has_passcode: false,
            transition: None,
        };
        let host = seat(&issued, Role::Host, "An");
        let guest = seat(&issued, Role::Guest, "An");
        assert_eq!(host.role, Role::Host);
        assert_eq!(guest.role, Role::Guest);
        assert!(!format!("{host:?}").contains("tok_secret"));
    }

    #[test]
    fn the_random_id_satisfies_the_strict_policy_it_demonstrates() {
        let strict = RoomIdRules {
            min_len: 4,
            max_len: 64,
            require_all_classes: true,
        };
        for _ in 0..64 {
            let id = welcome::random_room_id();
            assert!(
                roomid::parse_room_id(&id, &strict).is_ok(),
                "generated id `{id}` fails the policy it advertises"
            );
        }
    }

    #[test]
    fn an_invitation_argument_names_a_room() {
        // A full URL, a bare fragment and a fragment with no room.
        let cases = [
            ("http://host/#join=hop-1", Some("hop-1".to_string())),
            ("join=hop-1&passcode=x", Some("hop-1".to_string())),
            ("http://host/", None),
        ];
        for (arg, want) in cases {
            let fragment = arg.split_once('#').map(|(_, f)| f).unwrap_or(arg);
            assert_eq!(link::parse_fragment(fragment).map(|(room, _)| room), want);
        }
    }

    /// One roster row, for the presence tests. `hand_raised`/`speaking` default
    /// to false; the room's flags are set per test.
    fn roster_entry(id: &str, name: &str, role: &str) -> openroom_proto::ws::RosterEntry {
        openroom_proto::ws::RosterEntry {
            participant_id: id.into(),
            name: name.into(),
            role: role.into(),
            mic_muted: false,
            camera_off: false,
            host_muted: false,
            hand_raised: false,
            speaking: false,
        }
    }

    #[test]
    fn a_moderation_press_dismisses_a_pending_removal() {
        let mut app = app_for_tests();
        app.remove_pending = Some("bob".into());
        // `app_for_tests` has no net worker and no seat, so the call stops after
        // the confirmation is dismissed; the dismissal is the model effect here.
        let _ = update(
            &mut app,
            Message::Moderate(crate::net::ModAction::Mute("bob".into())),
        );
        assert_eq!(
            app.remove_pending, None,
            "a moderation press left a stale confirmation"
        );
    }

    #[test]
    fn a_host_reads_its_role_from_the_roster_over_the_seat() {
        let mut app = app_for_tests();
        app.phase = JoinPhase::Seated(seat(
            &Issued {
                room_id: "hop-1".into(),
                participant_id: "me".into(),
                token: "tok_secret".into(),
                has_passcode: false,
                transition: None,
            },
            Role::Host,
            "An",
        ));
        assert_eq!(app.my_role(), Some(Role::Host));
        // The roster's own statement is the truth once it arrives.
        app.roster = vec![roster_entry("me", "An", "cohost")];
        assert_eq!(app.my_role(), Some(Role::CoHost));
    }

    #[test]
    fn the_room_lock_lands_and_clears_with_the_meeting() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        // A seated meeting: the `Ended` teardown (and its `clear_presence`) only
        // runs while a live session is present, so the clear needs one to drop.
        app.meeting = Some(seated_meeting_for_tests());
        let _ = update(
            &mut app,
            Message::Media(media::Event::Room(media::RoomState {
                me: "me".into(),
                roster: vec![roster_entry("me", "An", "host")],
                chat: Vec::new(),
                my_hand: false,
                locked: true,
            })),
        );
        assert!(app.room_locked, "the room lock did not land");
        let _ = update(&mut app, Message::Media(media::Event::Ended));
        assert!(!app.room_locked, "the lock survived the meeting");
    }

    #[test]
    fn a_host_removal_returns_to_the_start_and_names_the_cause() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(seated_meeting_for_tests());
        let _ = update(&mut app, Message::Media(media::Event::Removed));
        assert_eq!(
            app.screen,
            Screen::Welcome,
            "a removal stayed on the meeting screen"
        );
        assert!(app.meeting.is_none(), "the meeting survived a removal");
        assert_eq!(
            app.notice.as_ref().map(|n| n.heading.as_str()),
            Some(i18n::t(Lang::Vi, K::ErrJoinRemoved)),
            "the removal did not name its cause"
        );
    }

    fn chat_line(id: &str, sender: &str, text: &str) -> openroom_proto::ws::ChatLine {
        openroom_proto::ws::ChatLine {
            msg_id: id.into(),
            sender_id: sender.into(),
            sender_name: sender.into(),
            sent_at_ms: 0,
            text: text.into(),
        }
    }

    /// A meeting whose media thread exists (an unreachable base), so the collab
    /// commands have a handle to reach and the dock's hand control is drawn.
    fn seated_meeting_for_tests() -> Meeting {
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        meeting
    }

    #[test]
    fn chat_lines_land_and_count_as_unread_until_chat_opens() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting_for_tests());

        // The join's own history arrives with the panel closed: reading it is not
        // news, so it is not unread.
        let room = |chat: Vec<openroom_proto::ws::ChatLine>, my_hand: bool| media::RoomState {
            me: "me".into(),
            roster: vec![
                roster_entry("me", "An", "host"),
                roster_entry("bob", "Bob", "guest"),
            ],
            chat,
            my_hand,
            locked: false,
        };
        let _ = update(
            &mut app,
            Message::Media(media::Event::Room(room(
                vec![chat_line("1", "bob", "hi"), chat_line("2", "me", "hello")],
                false,
            ))),
        );
        assert_eq!(app.roster.len(), 2, "the roster did not land");
        assert_eq!(app.chat.len(), 2, "the history did not land");
        assert_eq!(app.chat_unread, 0, "the join's own history read as unread");

        // A peer's line while Chat is closed is unread; this client's own is not.
        let _ = update(
            &mut app,
            Message::Media(media::Event::Room(room(
                vec![
                    chat_line("1", "bob", "hi"),
                    chat_line("2", "me", "hello"),
                    chat_line("3", "bob", "are you there?"),
                    chat_line("4", "me", "yes"),
                ],
                true,
            ))),
        );
        assert_eq!(app.chat_unread, 1, "only the peer's line is unread");
        assert!(app.hand_raised, "the server's own hand did not land");

        // Opening Chat spends the count and shows the transcript.
        let _ = update(&mut app, Message::TogglePanel(PanelTab::Chat));
        assert_eq!(app.panel, Some(PanelTab::Chat));
        assert_eq!(app.chat_unread, 0, "opening Chat left a badge");
        assert_eq!(app.chat.len(), 4);

        // A line arriving while Chat is open is already read.
        let _ = update(
            &mut app,
            Message::Media(media::Event::Room(room(
                vec![
                    chat_line("1", "bob", "hi"),
                    chat_line("2", "me", "hello"),
                    chat_line("3", "bob", "are you there?"),
                    chat_line("4", "me", "yes"),
                    chat_line("5", "bob", "ok"),
                ],
                true,
            ))),
        );
        assert_eq!(app.chat_unread, 0, "an open Chat badged a new line");

        // Closing Chat and a new peer line badges again.
        let _ = update(&mut app, Message::TogglePanel(PanelTab::Chat));
        assert_eq!(app.panel, None);
        let _ = update(
            &mut app,
            Message::Media(media::Event::Room(room(
                vec![
                    chat_line("5", "bob", "ok"),
                    chat_line("6", "bob", "one more"),
                ],
                true,
            ))),
        );
        assert_eq!(app.chat_unread, 1, "a closed Chat did not badge a new line");
    }

    #[test]
    fn the_hand_toggle_is_optimistic_and_reaches_the_room() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(seated_meeting_for_tests());

        let _ = update(&mut app, Message::ToggleHand);
        assert!(app.hand_raised, "the hand did not go up on the press");
        assert!(
            live_commands(&app)
                .iter()
                .any(|c| matches!(c, crate::media::Command::SetHand(true))),
            "the raise did not reach the room socket: {:?}",
            live_commands(&app)
        );

        let _ = update(&mut app, Message::ToggleHand);
        assert!(!app.hand_raised, "the hand did not come down");
        assert!(
            live_commands(&app)
                .iter()
                .any(|c| matches!(c, crate::media::Command::SetHand(false))),
            "the lower did not reach the room socket"
        );
    }

    #[test]
    fn sending_chat_trims_and_clears_the_composer() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(seated_meeting_for_tests());

        // Whitespace-only is a no-op: the server rejects it anyway.
        app.chat_input = "   ".into();
        let _ = update(&mut app, Message::ChatSubmit);
        assert!(
            !live_commands(&app)
                .iter()
                .any(|c| matches!(c, crate::media::Command::SendChat(_))),
            "a blank body reached the room"
        );
        assert_eq!(app.chat_input, "   ", "a blank body cleared the composer");

        // A real body is sent trimmed and the composer clears.
        app.chat_input = "  hello  ".into();
        let _ = update(&mut app, Message::ChatSubmit);
        assert!(app.chat_input.is_empty(), "the composer did not clear");
        assert!(
            live_commands(&app)
                .iter()
                .any(|c| matches!(c, crate::media::Command::SendChat(t) if t == "hello")),
            "the trimmed body did not reach the room: {:?}",
            live_commands(&app)
        );
    }

    #[test]
    fn leaving_a_meeting_forgets_the_room_presence() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(seated_meeting_for_tests());
        app.roster = vec![roster_entry("bob", "Bob", "guest")];
        app.chat = vec![chat_line("1", "bob", "hi")];
        app.hand_raised = true;
        app.panel = Some(PanelTab::People);
        app.chat_unread = 3;
        app.chat_input = "a draft".into();

        let _ = app.leave_meeting();

        assert!(app.roster.is_empty(), "the roster outlived the meeting");
        assert!(app.chat.is_empty(), "the transcript outlived the meeting");
        assert!(!app.hand_raised, "the hand stayed up after leaving");
        assert!(app.panel.is_none(), "the drawer outlived the meeting");
        assert_eq!(app.chat_unread, 0, "the unread badge outlived the meeting");
        assert!(
            app.chat_input.is_empty(),
            "the composer outlived the meeting"
        );
    }

    #[test]
    fn a_window_close_request_leaves_the_meeting_and_returns_to_welcome() {
        // Row50 s5-opus20 ended silently with no shutdown/panic trace, so a
        // graceful close and an abrupt end were indistinguishable. This arm
        // now logs its entry before it tears down; assert that line reaches
        // a subscriber (deleting it must fail this test) as well as the
        // leave path's effects on `App` state. The `iced::exit()` task it
        // returns is not run here: the meeting is gone and the screen is
        // back at Welcome. The capture scope covers only the `update` call,
        // so parallel tests' logging is unaffected.
        //
        // The in-memory sink mirrors the Buf-style MakeWriter pattern in
        // `logging::tests` (that one is a local to its own test, so it is
        // copied here rather than shared).
        #[derive(Clone, Default)]
        struct Buf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Buf {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Buf {
            type Writer = Buf;
            fn make_writer(&'a self) -> Buf {
                self.clone()
            }
        }

        use tracing_subscriber::layer::SubscriberExt;
        let sink = Buf::default();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(sink.clone()),
        );

        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting_for_tests());

        tracing::subscriber::with_default(subscriber, || {
            let _ = update(&mut app, Message::CloseRequested);
        });

        let logged = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert!(
            logged.contains("window close requested"),
            "the close arm's entry line must reach the subscriber: {logged}"
        );
        assert!(
            app.meeting.is_none(),
            "the meeting outlived the window close"
        );
        assert_eq!(app.screen, Screen::Welcome);
        assert!(
            matches!(app.phase, JoinPhase::Idle),
            "the join phase outlived the window close"
        );
    }

    #[test]
    fn net_quality_and_reconnect_failure_update_the_chip_and_keep_the_meeting() {
        // W2-L16: quality and reconnect events are App-level chip state, not
        // a teardown: the meeting (and its live handle) survives a failure
        // so the banner's Retry can reach the media thread.
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);

        // FnF-4: the metrics ride the same event and land on the App.
        let _ = on_media(
            &mut app,
            media::Event::NetQuality {
                quality: NetQuality::Poor,
                rtt_ms: Some(420.0),
                loss_pct: Some(7.5),
            },
        );
        assert_eq!(app.net_quality, NetQuality::Poor);
        assert_eq!(app.net_rtt_ms, Some(420.0));
        assert_eq!(app.net_loss_pct, Some(7.5));

        let _ = on_media(
            &mut app,
            media::Event::NetQuality {
                quality: NetQuality::Disconnected,
                rtt_ms: None,
                loss_pct: None,
            },
        );
        assert_eq!(app.net_quality, NetQuality::Disconnected);
        assert!(app.meeting.is_some(), "a quality event left the meeting");

        let _ = on_media(&mut app, media::Event::Reconnecting { attempt: 2 });
        assert_eq!(app.reconnect_attempt, Some(2));
        assert!(!app.reconnect_failed);

        let _ = on_media(&mut app, media::Event::ReconnectFailed { attempts: 8 });
        assert!(app.reconnect_failed, "the failure was not latched");
        assert_eq!(app.reconnect_attempt, Some(8));
        assert!(app.meeting.is_some(), "a failed reconnect left the meeting");
        assert!(
            app.meeting.as_ref().expect("meeting").live.is_some(),
            "the live handle was dropped on reconnect failure"
        );

        let _ = update(&mut app, Message::RetryReconnect);
        assert!(
            !app.reconnect_failed,
            "retry did not clear the failure latch"
        );
        assert!(
            live_commands(&app)
                .iter()
                .any(|c| matches!(c, crate::media::Command::RetryReconnect)),
            "retry sent no RetryReconnect command: {:?}",
            live_commands(&app)
        );
    }

    #[test]
    fn a_reconnected_event_clears_the_chip_state() {
        let mut app = app_for_tests();
        app.reconnect_attempt = Some(3);
        app.reconnect_failed = true;
        app.net_quality = NetQuality::Disconnected;
        app.net_rtt_ms = Some(420.0);
        app.net_loss_pct = Some(7.5);
        let _ = on_media(&mut app, media::Event::Reconnected);
        assert_eq!(app.reconnect_attempt, None);
        assert!(!app.reconnect_failed);
        assert_eq!(app.net_quality, NetQuality::Good);
        // Stale metrics do not survive a reconnect.
        assert_eq!(app.net_rtt_ms, None);
        assert_eq!(app.net_loss_pct, None);
    }

    #[test]
    fn sync_none_still_dispatches_setscreen() {
        // The deadlock: with the wanted exclusion already applied, sync
        // issues no affinity task, so no CaptureExcluded reply will ever
        // arrive to spend the pending capture. The start must dispatch
        // SetScreen directly instead of hanging.
        use crate::media::{Command, ScreenReply};

        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.screen_share = Some(ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        });
        app.share_picker_open = true;
        app.capture_exclusion_attempted = Some(true);
        app.capture_excluded = true;

        let _ = update(&mut app, Message::StartShare(CaptureTarget::Monitor(1)));
        assert_eq!(
            app.pending_capture_target, None,
            "the pending capture hung on a sync that issued no task"
        );
        assert!(
            live_commands(&app).iter().any(|command| matches!(
                command,
                Command::SetScreen {
                    on: true,
                    target: CaptureTarget::Monitor(1)
                }
            )),
            "sync None swallowed the SetScreen dispatch: {:?}",
            live_commands(&app)
        );
    }

    #[test]
    fn an_unrelated_idle_screen_reply_does_not_cancel_an_in_flight_start_but_tab_closed_does() {
        use crate::media::ScreenReply;

        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.share_capture_intent = true;
        app.pending_capture_target = Some(CaptureTarget::Monitor(1));
        app.active_share_start_id = Some(7);
        app.share_start_id = 7;
        let reply = |tab_closed: bool| {
            media::Event::Screen(ScreenReply {
                sharing: false,
                claiming: false,
                control: true,
                error: None,
                target_closed: false,
                tab_paused: false,
                tab_closed,
            })
        };

        // A plain idle report queued ahead of the chain must not wipe the
        // in-flight start.
        let _ = update(&mut app, Message::Media(reply(false)));
        assert!(
            app.share_capture_intent,
            "an unrelated idle reply cancelled the intent"
        );
        assert_eq!(app.pending_capture_target, Some(CaptureTarget::Monitor(1)));
        assert_eq!(app.active_share_start_id, Some(7));

        // A tab-closed report is terminal for the start even mid-flight.
        let _ = update(&mut app, Message::Media(reply(true)));
        assert!(!app.share_capture_intent, "tab_closed left the intent set");
        assert_eq!(app.pending_capture_target, None);
        assert_eq!(
            app.active_share_start_id, None,
            "tab_closed left the start in flight"
        );
    }

    #[test]
    fn a_stale_begin_capture_from_a_previous_room_is_ignored() {
        use crate::media::ScreenReply;

        let idle_reply = || ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        };
        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.screen_share = Some(idle_reply());
        app.share_picker_open = true;
        let chosen = CaptureTarget::Window {
            hwnd: 4242,
            process_name: "chrome.exe".to_string(),
            class_name: "Chrome_WidgetWin_1".to_string(),
            minimized: false,
            width: 1280,
            height: 720,
        };
        let _ = update(&mut app, Message::StartShare(chosen.clone()));
        let stale_id = app
            .active_share_start_id
            .expect("the Room A start is in flight");
        assert_eq!(app.pending_capture_target, Some(chosen.clone()));

        let _ = app.leave_meeting();
        // Room B: a fresh live meeting, idle share, no start in flight.
        let mut meeting_b = meeting_for_tests();
        meeting_b.live = Some(live_for_tests());
        app.meeting = Some(meeting_b);
        app.screen = Screen::Meeting;
        app.screen_share = Some(idle_reply());

        let _ = update(
            &mut app,
            Message::BeginCapture(stale_id, chosen.clone(), None),
        );
        assert!(
            !app.share_capture_intent,
            "the stale BeginCapture set the capture intent in Room B"
        );
        assert!(
            live_commands(&app).is_empty(),
            "the stale BeginCapture dispatched in Room B: {:?}",
            live_commands(&app)
        );
    }

    #[test]
    fn refresh_share_targets_mid_start_does_not_swallow_setscreen() {
        use crate::media::{Command, ScreenReply};

        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        app.meeting = Some(meeting);
        app.screen_share = Some(ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        });
        app.share_picker_open = true;
        let chosen = CaptureTarget::Window {
            hwnd: 4242,
            process_name: "chrome.exe".to_string(),
            class_name: "Chrome_WidgetWin_1".to_string(),
            minimized: false,
            width: 1280,
            height: 720,
        };
        let _ = update(&mut app, Message::StartShare(chosen.clone()));
        let share_id = app.active_share_start_id.expect("the start is in flight");
        assert_eq!(app.pending_capture_target, Some(chosen.clone()));

        // A refresh whose enumeration no longer lists the chosen window
        // must not re-pick the target under the in-flight start: the
        // affinity reply compares pending against share_target, and a
        // re-pick would swallow SetScreen.
        app.share_targets = vec![(
            CaptureTarget::Monitor(1),
            TargetLabel::Monitor {
                number: 1,
                size: Some((1920, 1080)),
                primary: true,
            },
        )];
        let _ = update(&mut app, Message::RefreshShareTargets);
        assert_eq!(
            app.share_target, chosen,
            "refresh re-picked the target mid-start"
        );
        assert_eq!(app.pending_capture_target, Some(chosen.clone()));

        let _ = update(&mut app, Message::SelfMaximized(share_id, false));
        let _ = update(
            &mut app,
            Message::BeginCapture(share_id, chosen.clone(), None),
        );
        let _ = update(&mut app, Message::CaptureExcluded(share_id, true));
        assert!(
            matches!(
                live_commands(&app).as_slice(),
                [
                    Command::SetShareAudio(false),
                    Command::SetScreen { on: true, target }
                ] if *target == chosen
            ),
            "the refreshed start did not dispatch SetScreen on the chosen window: {:?}",
            live_commands(&app)
        );
    }

    #[test]
    fn a_late_joined_reply_after_leaving_prejoin_is_ignored() {
        let issued = Issued {
            room_id: "hop-1".into(),
            participant_id: "p-1".into(),
            token: "tok_late".into(),
            has_passcode: false,
            transition: None,
        };

        // Late Ok: must not yank the user out of Welcome into a meeting.
        let mut app = app_for_tests();
        app.screen = Screen::Prejoin;
        app.join_seq = 1;
        let _ = update(&mut app, Message::PrejoinBack);
        assert_eq!(
            app.join_seq, 2,
            "PrejoinBack did not advance the join sequence"
        );
        let _ = update(
            &mut app,
            Message::Net(net::Event::Joined(1, Ok(issued.clone()))),
        );
        assert_eq!(
            app.screen,
            Screen::Welcome,
            "a late Joined(Ok) left Welcome"
        );
        assert!(
            matches!(app.phase, JoinPhase::Idle),
            "a late Joined(Ok) seated the client"
        );
        assert!(app.meeting.is_none(), "a late Joined(Ok) opened a meeting");

        // Late Err: must not force the pre-join screen or a notice.
        let mut app = app_for_tests();
        app.screen = Screen::Prejoin;
        app.join_seq = 1;
        let _ = update(&mut app, Message::PrejoinBack);
        let _ = update(
            &mut app,
            Message::Net(net::Event::Joined(
                1,
                Err(openroom_client_core::http::ApiError::Decode(
                    "late refusal".into(),
                )),
            )),
        );
        assert_eq!(
            app.screen,
            Screen::Welcome,
            "a late Joined(Err) forced the pre-join screen"
        );
        assert!(app.notice.is_none(), "a late Joined(Err) raised a notice");
        assert!(matches!(app.phase, JoinPhase::Idle));
    }

    #[test]
    fn an_empty_first_room_snapshot_makes_the_next_remote_line_unread() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(meeting_for_tests());
        let room = |chat: Vec<openroom_proto::ws::ChatLine>| media::RoomState {
            me: "me".into(),
            roster: Vec::new(),
            chat,
            my_hand: false,
            locked: false,
        };

        let _ = update(
            &mut app,
            Message::Media(media::Event::Room(room(Vec::new()))),
        );
        assert_eq!(app.chat_seen, ChatSeen::Empty);
        assert_eq!(app.chat_unread, 0);

        let _ = update(
            &mut app,
            Message::Media(media::Event::Room(room(vec![chat_line("1", "bob", "hi")]))),
        );
        assert_eq!(
            app.chat_unread, 1,
            "the first real line after an empty history was not unread"
        );
        assert_eq!(app.chat_seen, ChatSeen::LastId("1".to_string()));
    }

    #[test]
    fn leaving_a_meeting_preserves_the_saved_devices() {
        use openroom_client_media::device_select::DeviceId;

        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(seated_meeting_for_tests());
        app.settings.microphone = Some("mic-saved".into());
        app.settings.speaker = Some("spk-saved".into());
        app.settings.camera = Some("cam-saved".into());
        app.mic_device = DeviceSelection::Default;
        app.speaker_device = DeviceSelection::Default;
        app.camera_device = DeviceSelection::Default;

        let _ = app.leave_meeting();
        assert_eq!(
            app.mic_device,
            DeviceSelection::Specific(DeviceId::new("mic-saved"))
        );
        assert_eq!(
            app.speaker_device,
            DeviceSelection::Specific(DeviceId::new("spk-saved"))
        );
        assert_eq!(
            app.camera_device,
            DeviceSelection::Specific(DeviceId::new("cam-saved"))
        );
    }

    #[test]
    fn a_removal_resets_push_to_talk_overlays_and_net_stats() {
        use crate::media::MicReply;

        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        let mut meeting = seated_meeting_for_tests();
        meeting.mic = Some(MicReply {
            sending: false,
            control_enabled: true,
        });
        app.meeting = Some(meeting);
        let _ = on_ptt_press(&mut app);
        assert!(app.ptt_active, "setup: push-to-talk did not engage");
        app.settings_open = true;
        app.devices_open = true;
        app.share_picker_open = true;
        app.device_notice = Some((DeviceKind::Camera, FallbackReason::Lost));
        app.headphones_ack = true;
        app.mic_level = 0.5;
        app.hand_raised = true;
        app.server_hand = true;
        app.net_quality = NetQuality::Poor;
        app.net_rtt_ms = Some(420.0);
        app.net_loss_pct = Some(7.5);
        app.reconnect_attempt = Some(2);
        app.reconnect_failed = true;
        app.net_jitter_p95_ms = 9.0;
        app.screen_share = Some(crate::media::ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        });

        let _ = update(&mut app, Message::Media(media::Event::Removed));
        assert!(!app.ptt_active, "a removal left push-to-talk held");
        assert_eq!(app.ptt_restore, None);
        assert_eq!(app.mic_level, 0.0);
        assert!(!app.settings_open, "a removal left settings open");
        assert!(!app.devices_open, "a removal left the device modal open");
        assert!(
            !app.share_picker_open,
            "a removal left the share picker open"
        );
        assert!(app.device_notice.is_none());
        assert!(!app.headphones_ack);
        assert!(!app.hand_raised && !app.server_hand);
        assert_eq!(app.net_quality, NetQuality::Good);
        assert_eq!(app.net_rtt_ms, None);
        assert_eq!(app.net_loss_pct, None);
        assert_eq!(app.reconnect_attempt, None);
        assert!(!app.reconnect_failed);
        assert_eq!(app.net_jitter_p95_ms, 0.0);
        assert!(
            app.screen_share.is_none(),
            "a removal left a share control behind"
        );
        assert_eq!(app.active_share_start_id, None);
        assert_eq!(app.pending_capture_target, None);
        assert!(!app.share_capture_intent);
        assert_eq!(app.screen, Screen::Welcome);
        assert!(app.meeting.is_none());
    }

    #[test]
    fn late_media_events_after_leaving_do_not_mutate_the_welcome_state() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(seated_meeting_for_tests());
        let _ = app.leave_meeting();
        assert_eq!(app.screen, Screen::Welcome);
        assert!(app.notice.is_none());

        let _ = update(
            &mut app,
            Message::Media(media::Event::ShareAudio(crate::media::ShareAudioReply {
                available: true,
                active: true,
                error: None,
            })),
        );
        assert!(
            app.share_audio.is_none(),
            "a late ShareAudio landed on Welcome"
        );

        let _ = update(
            &mut app,
            Message::Media(media::Event::Room(media::RoomState {
                me: "me".into(),
                roster: vec![roster_entry("bob", "Bob", "guest")],
                chat: vec![chat_line("1", "bob", "hi")],
                my_hand: true,
                locked: true,
            })),
        );
        assert!(app.roster.is_empty(), "a late Room landed on Welcome");
        assert!(app.chat.is_empty());
        assert!(!app.hand_raised && !app.room_locked);
        assert_eq!(app.chat_unread, 0);

        let _ = update(
            &mut app,
            Message::Media(media::Event::Failed("late failure".into())),
        );
        assert_eq!(app.screen, Screen::Welcome, "a late Failed left Welcome");
        assert!(
            app.notice.is_none(),
            "a late Failed raised a notice on Welcome"
        );
        assert!(matches!(app.phase, JoinPhase::Idle));
    }

    #[test]
    fn entering_a_meeting_clears_share_copy_and_overlays() {
        let mut app = app_for_tests();
        app.share = Some(Share {
            room: "hop-1".into(),
            passcode: String::new(),
            link: "http://localhost/#join=hop-1".into(),
            qr: None,
        });
        app.copy = Some((CopyKind::Link, Delay::start(Duration::from_secs(2))));
        app.settings_open = true;
        app.devices_open = true;
        app.device_notice = Some((DeviceKind::Camera, FallbackReason::Lost));

        app.enter_meeting("An", true, true);
        assert!(app.share.is_none(), "the share screen state outlived entry");
        assert!(app.copy.is_none(), "a stale Copied label outlived entry");
        assert!(!app.settings_open, "settings outlived entry");
        assert!(!app.devices_open, "the device modal outlived entry");
        assert!(
            app.device_notice.is_none(),
            "a device notice outlived entry"
        );
        assert_eq!(app.screen, Screen::Meeting);
        assert!(app.meeting.is_some());
    }

    #[test]
    fn modified_space_never_starts_push_to_talk() {
        use crate::media::MicReply;

        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        meeting.live = Some(live_for_tests());
        meeting.mic = Some(MicReply {
            sending: false,
            control_enabled: true,
        });
        app.meeting = Some(meeting);

        for modifiers in [
            keyboard::Modifiers::ALT,
            keyboard::Modifiers::CTRL,
            keyboard::Modifiers::LOGO,
        ] {
            let _ = on_key_pressed(&mut app, Key::Named(Named::Space), modifiers);
            assert!(!app.ptt_active, "a modified Space talked");
        }
        assert!(
            live_commands(&app).is_empty(),
            "a modified Space sent a command"
        );

        // Positive control: the plain press still talks.
        let _ = on_key_pressed(
            &mut app,
            Key::Named(Named::Space),
            keyboard::Modifiers::default(),
        );
        assert!(app.ptt_active, "plain Space stopped talking");
    }

    #[test]
    fn push_to_talk_and_gallery_keys_are_refused_while_the_share_picker_is_open() {
        use crate::media::MicReply;

        let mut app = app_for_tests();
        let mut meeting = meeting_for_tests();
        let mut live = live_for_tests();
        live.layout.publishers = (0..25).map(|i| format!("p{i}")).collect();
        live.gallery_page_size = 9;
        meeting.live = Some(live);
        meeting.mic = Some(MicReply {
            sending: false,
            control_enabled: true,
        });
        app.meeting = Some(meeting);
        app.share_picker_open = true;

        let _ = on_ptt_press(&mut app);
        assert!(
            !app.ptt_active,
            "Space talked while the share picker was up"
        );
        let _ = on_key_pressed(
            &mut app,
            Key::Named(Named::PageDown),
            keyboard::Modifiers::default(),
        );
        let page = app
            .meeting
            .as_ref()
            .expect("meeting")
            .live
            .as_ref()
            .expect("live")
            .gallery_page;
        assert_eq!(
            page, 0,
            "PageDown turned the gallery while the share picker was up"
        );
        assert!(
            live_commands(&app).is_empty(),
            "a refused key sent a command"
        );

        // Positive controls with the picker closed.
        app.share_picker_open = false;
        let _ = on_ptt_press(&mut app);
        assert!(
            app.ptt_active,
            "Space stopped talking once the picker closed"
        );
        let _ = on_ptt_release(&mut app);
        let _ = on_key_pressed(
            &mut app,
            Key::Named(Named::PageDown),
            keyboard::Modifiers::default(),
        );
        let page = app
            .meeting
            .as_ref()
            .expect("meeting")
            .live
            .as_ref()
            .expect("live")
            .gallery_page;
        assert_eq!(page, 1, "PageDown stopped turning once the picker closed");
    }

    #[test]
    fn a_stale_share_tabs_reply_is_rejected() {
        let tab = BrowserTabInfo {
            hwnd: 1,
            browser_name: "Chrome".to_string(),
            window_title: "Window".to_string(),
            tab_title: "Tab".to_string(),
            tab_index: 0,
            runtime_id: Vec::new(),
            is_active: true,
        };
        let mut app = app_for_tests();
        app.share_tabs_loading = true;
        let current_gen = app.share_tabs_gen;

        let _ = update(
            &mut app,
            Message::ShareTabsReady(current_gen + 99, vec![tab.clone()]),
        );
        assert!(app.share_tabs.is_empty(), "a stale tabs reply landed");
        assert!(
            app.share_tabs_loading,
            "a stale tabs reply cleared the loading line"
        );

        let _ = update(&mut app, Message::ShareTabsReady(current_gen, vec![tab]));
        assert_eq!(
            app.share_tabs.len(),
            1,
            "the current tabs reply did not land"
        );
        assert!(!app.share_tabs_loading);
    }

    #[test]
    fn a_reseat_clears_the_hand() {
        let mut app = app_for_tests();
        app.phase = JoinPhase::Seated(seat(
            &Issued {
                room_id: "hop-1".into(),
                participant_id: "me".into(),
                token: "tok_secret".into(),
                has_passcode: false,
                transition: None,
            },
            Role::Host,
            "An",
        ));
        app.hand_raised = true;
        app.server_hand = true;

        let _ = on_media(
            &mut app,
            media::Event::Reseated {
                participant_id: "me-2".into(),
                token: "tok_fresh".into(),
            },
        );
        assert!(!app.hand_raised, "a reseat left the hand up");
        assert!(!app.server_hand, "a reseat left the server hand up");
    }

    #[test]
    fn an_in_session_toggle_wins_over_the_file_choice() {
        // The lobby snap-back: with no live handle the accessors resolve
        // env over file, so a toggle recorded only in the file would
        // reappear unchanged. The session override is checked first.
        let mut app = app_for_tests();
        app.settings.aec3_enabled = true;
        app.aec_session_override = Some(false);
        assert!(
            !app.aec_enabled(),
            "AEC read the file over the session toggle"
        );

        app.settings.rnnoise_enabled = true;
        app.ns_session_override = Some(false);
        assert!(
            !app.ns_enabled(),
            "NS read the file over the session toggle"
        );

        app.settings.hw_video_policy = HwEncodeChoice::Hardware;
        app.hw_session_override = Some(HwEncodeChoice::Software);
        assert_eq!(app.hw_encode(), HwEncodeChoice::Software);

        // And the settings press records the override it persists.
        let path = std::env::temp_dir().join(format!(
            "zr-settings-override-test-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_file(&path);
        app.settings_path = path.clone();
        let _ = update(&mut app, Message::SetAec(true));
        assert_eq!(app.aec_session_override, Some(true));
        assert!(app.aec_enabled());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn text_submit_and_redo_arm_the_whiteboard_ticker() {
        let mut app = app_for_tests();
        app.wb.open = true;
        app.wb.allow_draw = true;
        app.wb.text_edit = Some(crate::whiteboard::WbTextEdit {
            pos: openroom_proto::canvas::NormPoint { x: 100, y: 200 },
            value: "hello".to_string(),
        });
        let _ = update(
            &mut app,
            Message::Whiteboard(crate::whiteboard::WbMsg::TextSubmit),
        );
        assert!(
            app.wb.wb_ticker.is_some(),
            "a text commit left no ticker to expire its optimistic object"
        );

        // Seed one redo entry (a local commit, then an undo), drop the
        // ticker, and redo: the re-commit must arm it again.
        app.wb.wb_ticker = None;
        app.wb.scene.set_local_author(42);
        let id = openroom_proto::canvas::ObjectId {
            author: 42,
            local_seq: 900,
        };
        let data = openroom_proto::canvas::CanvasObjectData::Rect {
            style: openroom_proto::canvas::StrokeStyle {
                color_rgba: 0xff00_00ff,
                width_bp: 100,
            },
            min: openroom_proto::canvas::NormPoint { x: 10, y: 10 },
            max: openroom_proto::canvas::NormPoint { x: 20, y: 20 },
        };
        app.wb
            .scene
            .apply_commit_broadcast_on_page(0, id, 1, 1, data.clone());
        app.wb.scene.note_local_commit_on_page(0, id, data);
        assert!(
            app.wb.scene.undo().is_some(),
            "the seeded commit did not undo"
        );
        // The pen dock is the sheet's redo control now; with the board open
        // it routes to the whiteboard's redo, which is optimistic and must
        // arm the ticker that can roll it back.
        let _ = update(&mut app, Message::Pen(PenMsg::Redo));
        assert!(
            app.wb.wb_ticker.is_some(),
            "a redo commit left no ticker to expire its optimistic object"
        );
    }

    #[test]
    fn an_unconfirmed_optimistic_commit_is_rolled_back_and_resynced_on_tick() {
        let mut app = app_for_tests();
        let id = openroom_proto::canvas::ObjectId {
            author: 42,
            local_seq: 7,
        };
        let data = openroom_proto::canvas::CanvasObjectData::Rect {
            style: openroom_proto::canvas::StrokeStyle {
                color_rgba: 0xff00_00ff,
                width_bp: 100,
            },
            min: openroom_proto::canvas::NormPoint { x: 10, y: 10 },
            max: openroom_proto::canvas::NormPoint { x: 20, y: 20 },
        };
        app.wb
            .scene
            .apply_commit_broadcast_on_page(0, id, 3, 1, data);
        assert!(
            app.wb.scene.object(id).is_some(),
            "the seed object is missing"
        );
        app.wb.pending_commits.insert(id, 1_000);
        app.wb.last_resync_ms = None;
        whiteboard_tick_at(&mut app, 1_000 + crate::whiteboard::PENDING_COMMIT_TTL_MS);
        assert!(
            app.wb.scene.object(id).is_none(),
            "the unconfirmed object survived the tick"
        );
        assert!(
            app.wb.last_resync_ms.is_some(),
            "the tick did not request a resync"
        );
    }

    // ---- screen annotation --------------------------------------------------

    fn ann_state_msg(
        active: bool,
        session: u32,
        presenter: u64,
        allow: bool,
        revision: u64,
    ) -> CanvasMsg {
        CanvasMsg::AnnotationStateBroadcast {
            active,
            share_session: session,
            presenter_id: presenter,
            allow_viewers_annotate: allow,
            revision,
        }
    }

    fn ann_rect() -> CanvasObjectData {
        CanvasObjectData::Rect {
            style: openroom_proto::canvas::StrokeStyle {
                color_rgba: 0xff00_00ff,
                width_bp: 100,
            },
            min: NormPoint { x: 100, y: 100 },
            max: NormPoint { x: 200, y: 200 },
        }
    }

    fn ann_commit_msg(session: u32, author: u64, seq: u32, z: u64, revision: u64) -> CanvasMsg {
        CanvasMsg::ObjectCommitBroadcast {
            scope: CanvasScope::ScreenAnnotation {
                share_session: session,
            },
            author,
            local_seq: seq,
            z_order: z,
            revision,
            data: ann_rect(),
        }
    }

    #[test]
    fn annotation_state_broadcast_activates_and_resets_on_session_change() {
        let mut app = app_for_tests();
        app.ann.set_local_author(11);
        handle_canvas_msg(&mut app, ann_state_msg(true, 5, 99, false, 1));
        assert!(app.ann.active);
        assert_eq!(app.ann.session, 5);
        assert_eq!(
            app.ann.scene.scope,
            CanvasScope::ScreenAnnotation { share_session: 5 }
        );
        assert!(!app.ann.allow_viewers);
        assert!(
            app.ann.overlay.is_none(),
            "a viewer never runs the presenter overlay"
        );

        handle_canvas_msg(&mut app, ann_commit_msg(5, 99, 1, 1, 2));
        let id = ObjectId {
            author: 99,
            local_seq: 1,
        };
        assert!(
            app.ann.scene.object(id).is_some(),
            "the annotation commit did not land"
        );

        // A new session is a fresh layer: the old session's object is gone.
        handle_canvas_msg(&mut app, ann_state_msg(true, 6, 99, true, 3));
        assert_eq!(app.ann.session, 6);
        assert!(app.ann.scene.object(id).is_none());
        assert!(app.ann.allow_viewers);

        // Inactive forgets everything.
        handle_canvas_msg(&mut app, ann_state_msg(false, 0, 0, false, 4));
        assert!(!app.ann.active);
        assert_eq!(app.ann.session, 0);
        assert!(app.ann.scene.objects_in_z_order().is_empty());
    }

    #[test]
    fn annotation_snapshot_stream_routes_to_the_ann_assembler() {
        let mut app = app_for_tests();
        app.ann.set_local_author(11);
        handle_canvas_msg(&mut app, ann_state_msg(true, 12, 99, false, 1));
        // Frame the SFU's annotation stream by hand: the state broadcast
        // first, then one commit broadcast, each u16-LE length-prefixed.
        let mut stream = Vec::new();
        let frame = |stream: &mut Vec<u8>, bytes: &[u8]| {
            stream.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
            stream.extend_from_slice(bytes);
        };
        frame(
            &mut stream,
            &openroom_proto::canvas::encode_annotation_state_broadcast(true, 12, 99, false, 2),
        );
        frame(
            &mut stream,
            &openroom_proto::canvas::encode_object_commit_broadcast(
                CanvasScope::ScreenAnnotation { share_session: 12 },
                99,
                5,
                3,
                3,
                &ann_rect(),
            ),
        );
        let split = stream.len() / 2;
        for (chunk_idx, chunk) in [(0u16, &stream[..split]), (1u16, &stream[split..])] {
            handle_canvas_msg(
                &mut app,
                CanvasMsg::BoardSnapshotChunk {
                    snapshot_id: 1,
                    revision: 3,
                    chunk_idx,
                    total_chunks: 2,
                    payload: chunk.to_vec(),
                },
            );
        }
        assert!(
            app.ann
                .scene
                .object(ObjectId {
                    author: 99,
                    local_seq: 5,
                })
                .is_some(),
            "the annotation snapshot's commit did not land"
        );
        assert_eq!(
            app.wb.snapshot.snapshot_id(),
            None,
            "the whiteboard assembler was touched by an annotation snapshot"
        );
        assert_eq!(app.ann.snapshot_started_ms, None);
    }

    #[test]
    fn annotation_snapshot_replaces_the_scene_instead_of_adding_to_it() {
        let mut app = app_for_tests();
        app.ann.set_local_author(11);
        handle_canvas_msg(&mut app, ann_state_msg(true, 12, 99, false, 1));
        // An object that exists locally but not in the snapshot (cleared
        // while this viewer was away): it must not survive the resync.
        let stale = ObjectId {
            author: 99,
            local_seq: 1,
        };
        handle_canvas_msg(&mut app, ann_commit_msg(12, 99, 1, 1, 2));
        assert!(app.ann.scene.object(stale).is_some());
        // The snapshot: state at revision 3 plus one different object.
        let mut stream = Vec::new();
        let frame = |stream: &mut Vec<u8>, bytes: &[u8]| {
            stream.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
            stream.extend_from_slice(bytes);
        };
        frame(
            &mut stream,
            &openroom_proto::canvas::encode_annotation_state_broadcast(true, 12, 99, false, 3),
        );
        frame(
            &mut stream,
            &openroom_proto::canvas::encode_object_commit_broadcast(
                CanvasScope::ScreenAnnotation { share_session: 12 },
                99,
                7,
                2,
                3,
                &ann_rect(),
            ),
        );
        apply_ann_snapshot_payload(&mut app, &stream, 100).expect("the snapshot applies");
        assert!(
            app.ann.scene.object(stale).is_none(),
            "an object absent from the snapshot survived as a ghost"
        );
        assert!(
            app.ann
                .scene
                .object(ObjectId {
                    author: 99,
                    local_seq: 7,
                })
                .is_some(),
            "the snapshot's own object did not land"
        );
    }

    #[test]
    fn annotation_snapshot_replaces_a_scene_that_is_ahead_of_its_revision() {
        let mut app = app_for_tests();
        app.ann.set_local_author(11);
        handle_canvas_msg(&mut app, ann_state_msg(true, 12, 99, false, 1));
        // A local optimistic commit pushes the scene revision past the
        // snapshot's revision (50 vs 3).
        handle_canvas_msg(&mut app, ann_commit_msg(12, 11, 2, 2, 50));
        let local = ObjectId {
            author: 11,
            local_seq: 2,
        };
        app.ann.pending_commits.insert(local, 0);
        assert!(app.ann.scene.object(local).is_some());
        assert!(app.ann.scene.revision() > 3);
        // The resync is authoritative even though its revision is lower.
        let mut stream = Vec::new();
        let frame = |stream: &mut Vec<u8>, bytes: &[u8]| {
            stream.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
            stream.extend_from_slice(bytes);
        };
        frame(
            &mut stream,
            &openroom_proto::canvas::encode_annotation_state_broadcast(true, 12, 99, false, 3),
        );
        frame(
            &mut stream,
            &openroom_proto::canvas::encode_object_commit_broadcast(
                CanvasScope::ScreenAnnotation { share_session: 12 },
                99,
                7,
                2,
                3,
                &ann_rect(),
            ),
        );
        apply_ann_snapshot_payload(&mut app, &stream, 100).expect("the snapshot applies");
        assert!(
            app.ann.scene.object(local).is_none(),
            "an object the snapshot does not have survived the resync"
        );
        assert!(
            app.ann
                .scene
                .object(ObjectId {
                    author: 99,
                    local_seq: 7,
                })
                .is_some(),
            "the snapshot's own object did not land"
        );
        assert!(
            app.ann.pending_commits.is_empty(),
            "the replacement must clear optimistic commit bookkeeping"
        );
    }

    #[test]
    fn annotation_clear_viewers_broadcast_preserves_presenter_objects() {
        let mut app = app_for_tests();
        app.ann.set_local_author(11);
        handle_canvas_msg(&mut app, ann_state_msg(true, 7, 99, true, 1));
        handle_canvas_msg(&mut app, ann_commit_msg(7, 99, 1, 1, 2));
        handle_canvas_msg(&mut app, ann_commit_msg(7, 11, 2, 2, 3));
        let presenter_id = ObjectId {
            author: 99,
            local_seq: 1,
        };
        let viewer_id = ObjectId {
            author: 11,
            local_seq: 2,
        };
        assert!(app.ann.scene.object(presenter_id).is_some());
        assert!(app.ann.scene.object(viewer_id).is_some());

        handle_canvas_msg(
            &mut app,
            CanvasMsg::BoardClearBroadcast {
                scope: CanvasScope::ScreenAnnotation { share_session: 7 },
                clear_mode: ClearMode::ClearViewers,
                actor_id: 99,
                revision: 4,
            },
        );
        assert!(
            app.ann.scene.object(presenter_id).is_some(),
            "clear-viewers removed the presenter's own object"
        );
        assert!(
            app.ann.scene.object(viewer_id).is_none(),
            "clear-viewers kept a viewer's object"
        );
    }

    #[test]
    fn annotation_overlay_frame_projects_remote_objects_strokes_and_tags() {
        let mut app = app_for_tests();
        app.ann.set_local_author(11);
        handle_canvas_msg(&mut app, ann_state_msg(true, 8, 11, true, 1));
        handle_canvas_msg(&mut app, ann_commit_msg(8, 99, 3, 1, 2));
        handle_canvas_msg(
            &mut app,
            CanvasMsg::StrokeDeltaBroadcast {
                scope: CanvasScope::ScreenAnnotation { share_session: 8 },
                author: 99,
                local_seq: 4,
                tool: ToolKind::Pen,
                style: openroom_proto::canvas::StrokeStyle {
                    color_rgba: 0x1122_33ff,
                    width_bp: 100,
                },
                is_start: true,
                points: vec![NormPoint { x: 1000, y: 2000 }],
            },
        );
        let frame = presenter_overlay_frame(&app);
        assert_eq!(
            frame.objects.len(),
            1,
            "the remote commit is missing from the overlay frame"
        );
        assert_eq!(
            frame.live.len(),
            1,
            "the remote live stroke is missing from the overlay frame"
        );
        assert_eq!(
            frame.tags.len(),
            1,
            "the remote author tag is missing from the overlay frame"
        );
        assert_eq!(
            frame.tags[0].name,
            format!("{:04x}", 99 & 0xFFFF),
            "an author the roster does not know falls back to short hex"
        );
        assert!(frame.animate, "live content must keep the overlay timer on");
    }

    #[test]
    fn annotation_revoke_cancels_the_local_viewer_stroke() {
        let mut app = app_for_tests();
        app.ann.set_local_author(11);
        handle_canvas_msg(&mut app, ann_state_msg(true, 9, 99, true, 1));
        let now = reaction_now_ms();
        let out = crate::whiteboard::ann_pointer_pressed(
            &mut app.ann,
            NormPoint::from_f32(0.2, 0.2),
            now,
        );
        assert!(!out.is_empty(), "the start delta did not go out");
        assert!(app.ann.stroke_in_progress);
        assert!(!app.ann.scene.live_strokes.is_empty());

        handle_canvas_msg(
            &mut app,
            CanvasMsg::AnnotationControl {
                allow_viewers_annotate: false,
            },
        );
        assert!(!app.ann.allow_viewers);
        assert!(
            !app.ann.stroke_in_progress,
            "the revoked stroke stayed in progress"
        );
        assert!(
            app.ann.scene.live_strokes.is_empty(),
            "the live preview survived the revoke"
        );
        assert!(
            app.ann.status.is_some(),
            "the viewer toolbar was not told why"
        );
    }

    #[test]
    fn annotation_control_revoke_clears_the_inline_text_edit() {
        let mut app = app_for_tests();
        app.ann.set_local_author(11);
        handle_canvas_msg(&mut app, ann_state_msg(true, 9, 99, true, 1));
        app.ann.tool = WbTool::Text;
        let _ = on_ann_msg(
            &mut app,
            AnnMsg::PointerPressed(NormPoint::from_f32(0.3, 0.3)),
        );
        assert!(app.ann.text_edit.is_some(), "the text editor did not open");
        handle_canvas_msg(
            &mut app,
            CanvasMsg::AnnotationControl {
                allow_viewers_annotate: false,
            },
        );
        assert!(
            app.ann.text_edit.is_none(),
            "an invisible editor still suppresses every shortcut"
        );
    }

    #[test]
    fn annotation_state_revoke_clears_the_inline_text_edit() {
        let mut app = app_for_tests();
        app.ann.set_local_author(11);
        handle_canvas_msg(&mut app, ann_state_msg(true, 9, 99, true, 1));
        app.ann.tool = WbTool::Text;
        let _ = on_ann_msg(
            &mut app,
            AnnMsg::PointerPressed(NormPoint::from_f32(0.3, 0.3)),
        );
        assert!(app.ann.text_edit.is_some(), "the text editor did not open");
        handle_canvas_msg(&mut app, ann_state_msg(true, 9, 99, false, 2));
        assert!(
            app.ann.text_edit.is_none(),
            "the state broadcast's revoke left the editor behind"
        );
    }

    // ---- files --------------------------------------------------------------

    /// A seated identity, so the file paths that check `app.me()` (the local
    /// sender id) run as they would in a meeting.
    fn seat_me(app: &mut App) {
        app.phase = JoinPhase::Seated(seat(
            &Issued {
                room_id: "hop-1".into(),
                participant_id: "me".into(),
                token: "tok_test".into(),
                has_passcode: false,
                transition: None,
            },
            Role::Guest,
            "An",
        ));
    }

    /// Open every data channel the way the media thread reports it, so the file
    /// paths that require `or-files` run as they do in a live meeting. Goes
    /// through the production event (`on_media`'s `DataChannelsReady` arm),
    /// not a direct poke of the snapshot field.
    fn open_data_channels(app: &mut App) {
        let _ = update(
            app,
            Message::Media(media::Event::DataChannelsReady {
                rt: true,
                rel: true,
                files: true,
            }),
        );
    }

    /// One offer broadcast for `file_id`, from `sender_id`.
    fn offer_broadcast(
        file_id: u64,
        sender_id: u64,
        name: &str,
        size_bytes: u64,
        sha256: [u8; 32],
    ) -> FileMsg {
        FileMsg::FileOfferBroadcast {
            file_id,
            sender_id,
            size_bytes,
            chunk_size: FILE_CHUNK_SIZE,
            sha256,
            name: name.to_string(),
            mime: String::new(),
        }
    }

    #[test]
    fn files_offer_and_withdraw_broadcasts_move_the_catalog() {
        let mut app = app_for_tests();
        // A peer offers a file with a hostile name.
        handle_file_msg(
            &mut app,
            offer_broadcast(7, 42, "..\\..\\evil.pdf", 1024, [0x11; 32]),
        );
        let offer = app
            .files
            .catalog
            .get(7)
            .expect("the offer was not catalogued");
        assert_eq!(
            offer.name, "evil.pdf",
            "the catalog kept an unsanitized name"
        );
        assert_eq!(offer.sha256, [0x11; 32]);
        assert!(!offer.dangerous);
        assert_eq!(offer.status, OfferStatus::Available);

        // A re-broadcast refreshes the metadata but keeps the status.
        app.files.catalog.mark_downloading(7);
        handle_file_msg(
            &mut app,
            offer_broadcast(7, 42, "evil.exe", 2048, [0x22; 32]),
        );
        let offer = app.files.catalog.get(7).expect("still held");
        assert_eq!(offer.size_bytes, 2048);
        assert!(
            offer.dangerous,
            "the dangerous flag did not follow the new extension"
        );
        assert_eq!(offer.status, OfferStatus::Downloading { progress: 0.0 });

        // A withdraw broadcast settles the offer.
        handle_file_msg(
            &mut app,
            FileMsg::FileWithdrawBroadcast {
                file_id: 7,
                sender_id: 42,
                reason: WithdrawReason::WithdrawnBySender,
            },
        );
        assert_eq!(
            app.files.catalog.get(7).map(|offer| &offer.status),
            Some(&OfferStatus::Withdrawn)
        );

        // A sender who left settles every live offer of theirs.
        handle_file_msg(&mut app, offer_broadcast(8, 43, "left.pdf", 10, [0x33; 32]));
        handle_file_msg(
            &mut app,
            FileMsg::FileWithdrawBroadcast {
                file_id: 8,
                sender_id: 43,
                reason: WithdrawReason::SenderLeft,
            },
        );
        assert_eq!(
            app.files.catalog.get(8).map(|offer| &offer.status),
            Some(&OfferStatus::SenderLeft)
        );
    }

    #[test]
    fn files_abort_cleans_up_the_transfer_and_marks_the_download_failed() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(seated_meeting_for_tests());
        open_data_channels(&mut app);
        handle_file_msg(
            &mut app,
            offer_broadcast(5, 42, "report.pdf", 4096, [0x44; 32]),
        );
        file_download(&mut app, 5);
        assert_eq!(app.files.incoming.len(), 1, "the download did not open");
        assert_eq!(app.files.downloads_active, 1);
        let transfer_id = *app.files.incoming.keys().next().expect("a transfer");

        // The sender abandons it.
        handle_file_msg(
            &mut app,
            FileMsg::FileAbort {
                transfer_id,
                peer_id: 42,
                reason: FileAbortReason::SenderLeft,
            },
        );
        assert!(
            app.files.incoming.is_empty(),
            "the incoming transfer survived an abort"
        );
        assert_eq!(app.files.downloads_active, 0, "the active count went stale");
        assert!(
            matches!(
                app.files.catalog.get(5).map(|offer| &offer.status),
                Some(OfferStatus::Failed { .. })
            ),
            "an aborted download was not marked failed"
        );
        assert!(
            app.files
                .worker
                .sent_commands()
                .contains(&files_worker::Command::CancelDownload { transfer_id }),
            "the worker was not told to delete the part file"
        );
    }

    #[test]
    fn files_stalled_download_is_aborted_by_the_tick_at_the_timeout() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(seated_meeting_for_tests());
        open_data_channels(&mut app);
        handle_file_msg(
            &mut app,
            offer_broadcast(6, 42, "slow.bin", 100, [0x55; 32]),
        );
        file_download(&mut app, 6);
        let transfer_id = *app.files.incoming.keys().next().expect("a transfer");
        let started = app.files.started_ms[&transfer_id];

        // One millisecond short of the timeout: still running.
        files_tick(
            &mut app,
            started + openroom_client_core::files::TRANSFER_STALL_TIMEOUT_MS - 1,
        );
        assert_eq!(app.files.incoming.len(), 1, "aborted before the timeout");

        // At the timeout: aborted, cancelled in the worker, catalogued failed.
        files_tick(
            &mut app,
            started + openroom_client_core::files::TRANSFER_STALL_TIMEOUT_MS,
        );
        assert!(
            app.files.incoming.is_empty(),
            "the stalled download survived"
        );
        assert!(
            matches!(
                app.files.catalog.get(6).map(|offer| &offer.status),
                Some(OfferStatus::Failed { .. })
            ),
            "the stalled offer was not marked failed"
        );
        assert!(
            app.files
                .worker
                .sent_commands()
                .contains(&files_worker::Command::CancelDownload { transfer_id })
        );
    }

    #[test]
    fn files_accepted_chunks_go_to_the_worker_and_ack_every_four() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(seated_meeting_for_tests());
        seat_me(&mut app);
        open_data_channels(&mut app);
        let me_id = sender_id_for_participant("me");
        let size = u64::from(FILE_CHUNK_SIZE) * 4;
        handle_file_msg(
            &mut app,
            offer_broadcast(8, 42, "big.bin", size, [0x66; 32]),
        );
        file_download(&mut app, 8);
        let transfer_id = *app.files.incoming.keys().next().expect("a transfer");

        let chunk = vec![0xABu8; 1024];
        for chunk_idx in 0..4u32 {
            handle_file_msg(
                &mut app,
                FileMsg::FileChunk {
                    transfer_id,
                    dest_peer_id: me_id,
                    chunk_idx,
                    is_final: false,
                    data: chunk.clone(),
                },
            );
        }
        let writes = app
            .files
            .worker
            .sent_commands()
            .into_iter()
            .filter(|command| matches!(command, files_worker::Command::WriteChunk { .. }))
            .count();
        assert_eq!(writes, 4, "an accepted chunk was not handed to the worker");

        // Four chunks is one ack window: exactly one FileAck went out (the
        // pull start is the other control on the channel).
        let controls: Vec<FileMsg> = live_commands(&app)
            .into_iter()
            .filter_map(|command| match command {
                crate::media::Command::SendFileControl(bytes) => openroom_proto::files::decode(
                    openroom_proto::datachannel::DataChannelKind::Reliable,
                    &bytes,
                )
                .ok(),
                _ => None,
            })
            .collect();
        let acks: Vec<FileMsg> = controls
            .into_iter()
            .filter(|msg| matches!(msg, FileMsg::FileAck { .. }))
            .collect();
        assert_eq!(acks.len(), 1, "expected one ack, got {}", acks.len());
        assert_eq!(
            acks[0],
            FileMsg::FileAck {
                transfer_id,
                peer_id: me_id,
                next_expected_chunk: 4,
                grant_credits: 4,
            }
        );

        // A chunk for another peer is dropped whole (defensive id check).
        handle_file_msg(
            &mut app,
            FileMsg::FileChunk {
                transfer_id,
                dest_peer_id: me_id ^ 1,
                chunk_idx: 4,
                is_final: false,
                data: chunk,
            },
        );
        assert_eq!(
            app.files
                .incoming
                .get(&transfer_id)
                .map(|transfer| transfer.expected_chunk_idx),
            Some(4),
            "a chunk addressed to someone else advanced the transfer"
        );
    }

    #[test]
    fn files_pull_start_opens_the_upload_and_serves_the_granted_credits() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(seated_meeting_for_tests());
        seat_me(&mut app);
        let me_id = sender_id_for_participant("me");
        let source = PathBuf::from("C:/tmp/report.pdf");
        app.files.upload_paths.insert(9, source.clone());
        handle_file_msg(
            &mut app,
            offer_broadcast(
                9,
                me_id,
                "report.pdf",
                u64::from(FILE_CHUNK_SIZE) * 4,
                [0x77; 32],
            ),
        );

        // A receiver opens a transfer with two credits.
        handle_file_msg(
            &mut app,
            FileMsg::FilePullStart {
                file_id: 9,
                transfer_id: 77,
                peer_id: 42,
                initial_credits: 2,
            },
        );
        let upload = app
            .files
            .outgoing
            .get(&77)
            .expect("the upload did not open");
        assert_eq!(upload.total_chunks, 4);
        assert_eq!(upload.credits_remaining, 0);
        assert_eq!(app.files.uploads_active, 1);
        let sent = app.files.worker.sent_commands();
        assert!(
            sent.contains(&files_worker::Command::BindUpload {
                transfer_id: 77,
                path: source,
            }),
            "the source was not bound: {sent:?}"
        );
        let serves = |commands: &[files_worker::Command]| {
            commands
                .iter()
                .filter(|command| matches!(command, files_worker::Command::ServeChunk { .. }))
                .count()
        };
        assert_eq!(serves(&sent), 2, "two credits did not serve two chunks");

        // An ack grants one more: one more chunk is served.
        handle_file_msg(
            &mut app,
            FileMsg::FileAck {
                transfer_id: 77,
                peer_id: 42,
                next_expected_chunk: 2,
                grant_credits: 1,
            },
        );
        assert_eq!(
            serves(&app.files.worker.sent_commands()),
            3,
            "the granted credit served no chunk"
        );
    }

    #[test]
    fn files_cancelling_a_download_marks_it_failed_and_cancels_the_worker() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(seated_meeting_for_tests());
        seat_me(&mut app);
        open_data_channels(&mut app);
        handle_file_msg(
            &mut app,
            offer_broadcast(10, 42, "cancel.pdf", 64, [0x88; 32]),
        );
        file_download(&mut app, 10);
        let transfer_id = *app.files.incoming.keys().next().expect("a transfer");

        file_cancel(&mut app, 10);
        assert!(
            app.files.incoming.is_empty(),
            "the download survived Cancel"
        );
        assert_eq!(app.files.downloads_active, 0);
        assert!(
            matches!(
                app.files.catalog.get(10).map(|offer| &offer.status),
                Some(OfferStatus::Failed { .. })
            ),
            "a cancelled download was not marked failed"
        );
        assert!(
            app.files
                .worker
                .sent_commands()
                .contains(&files_worker::Command::CancelDownload { transfer_id })
        );
        // And the sender is told, with the Cancelled reason.
        let aborts: Vec<FileMsg> = live_commands(&app)
            .into_iter()
            .filter_map(|command| match command {
                crate::media::Command::SendFileControl(bytes) => Some(
                    openroom_proto::files::decode(
                        openroom_proto::datachannel::DataChannelKind::Reliable,
                        &bytes,
                    )
                    .expect("a decodable control"),
                ),
                _ => None,
            })
            .collect();
        assert!(
            aborts.iter().any(|msg| matches!(
                msg,
                FileMsg::FileAbort {
                    transfer_id: id,
                    reason: FileAbortReason::Cancelled,
                    ..
                } if *id == transfer_id
            )),
            "no Cancelled abort reached the sender: {aborts:?}"
        );
    }

    #[test]
    fn files_timeout_uses_the_finalize_deadline_once_fully_transferred() {
        let stall = openroom_client_core::files::TRANSFER_STALL_TIMEOUT_MS;
        // Mid-transfer: the 15 s inactivity stall is the deadline.
        assert!(!transfer_timeout_reached(false, 1_000, 1_000 + stall - 1));
        assert!(transfer_timeout_reached(false, 1_000, 1_000 + stall));
        // Fully transferred (all chunks sent / all bytes received): waiting for
        // FileComplete or the worker's fsync+rename gets the longer deadline.
        assert!(
            !transfer_timeout_reached(true, 1_000, 1_000 + stall),
            "a fully transferred one was billed as stalled at 15 s"
        );
        assert!(!transfer_timeout_reached(
            true,
            1_000,
            1_000 + FILE_FINALIZE_TIMEOUT_MS - 1
        ));
        assert!(transfer_timeout_reached(
            true,
            1_000,
            1_000 + FILE_FINALIZE_TIMEOUT_MS
        ));
        // A regressed clock is an age of zero, never a wraparound.
        assert!(!transfer_timeout_reached(false, 5_000, 0));
        assert!(!transfer_timeout_reached(true, 5_000, 0));
    }

    #[test]
    fn files_a_fully_received_download_gets_the_finalize_deadline() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(seated_meeting_for_tests());
        seat_me(&mut app);
        open_data_channels(&mut app);
        let me_id = sender_id_for_participant("me");
        let size = u64::from(FILE_CHUNK_SIZE);
        handle_file_msg(
            &mut app,
            offer_broadcast(11, 42, "one.bin", size, [0x99; 32]),
        );
        file_download(&mut app, 11);
        let transfer_id = *app.files.incoming.keys().next().expect("a transfer");
        // One full chunk is the whole declared file: every byte received.
        handle_file_msg(
            &mut app,
            FileMsg::FileChunk {
                transfer_id,
                dest_peer_id: me_id,
                chunk_idx: 0,
                is_final: true,
                data: vec![0xCD; FILE_CHUNK_SIZE as usize],
            },
        );
        let incoming = &app.files.incoming[&transfer_id];
        assert_eq!(incoming.received_bytes, size, "the chunk was not accepted");
        assert_eq!(incoming.received_bytes, incoming.declared_size);

        // The 15 s stall that aborts a mid-transfer download (the test above)
        // does not apply once every byte is in: the worker may still be
        // verifying, fsyncing and renaming.
        let last = app.files.incoming[&transfer_id].last_activity_ms;
        files_tick(
            &mut app,
            last + openroom_client_core::files::TRANSFER_STALL_TIMEOUT_MS,
        );
        assert!(
            app.files.incoming.contains_key(&transfer_id),
            "a fully received download was aborted at the stall timeout"
        );
        // The longer finalize deadline still applies.
        files_tick(&mut app, last + FILE_FINALIZE_TIMEOUT_MS);
        assert!(
            !app.files.incoming.contains_key(&transfer_id),
            "a download stuck past the finalize deadline survived"
        );
    }

    #[test]
    fn files_download_is_refused_until_the_files_channel_is_ready() {
        let mut app = app_for_tests();
        app.screen = Screen::Meeting;
        app.meeting = Some(seated_meeting_for_tests());
        handle_file_msg(
            &mut app,
            offer_broadcast(12, 42, "later.pdf", 64, [0xAA; 32]),
        );

        // or-files not open yet: the press is refused, the card stays
        // Available and a reason is set for the drawer.
        app.data_channels_ready = (true, true, false);
        file_download(&mut app, 12);
        assert!(
            app.files.incoming.is_empty(),
            "a pull started with no files channel"
        );
        assert_eq!(
            app.files.catalog.get(12).map(|offer| &offer.status),
            Some(&OfferStatus::Available),
            "the refused offer did not stay Available"
        );
        assert_eq!(
            app.files.notice.as_deref(),
            Some(i18n::t(Lang::Vi, K::RoomFileChannelNotReady)),
            "no reason was shown for the refused press"
        );

        // Once the channel opens, the same press starts the pull.
        app.data_channels_ready = (true, true, true);
        file_download(&mut app, 12);
        assert_eq!(app.files.incoming.len(), 1, "the download did not start");
        assert!(
            app.files.notice.is_none(),
            "the stale reason survived the start"
        );
    }

    #[test]
    fn files_every_abort_reason_is_localised() {
        // All ten wire reasons have a sentence: none reaches the catalog as a
        // raw Debug name (the fallback arm exists only for a future variant).
        let reasons = [
            FileAbortReason::Cancelled,
            FileAbortReason::SenderLeft,
            FileAbortReason::OfferNotFound,
            FileAbortReason::Busy,
            FileAbortReason::SourceModified,
            FileAbortReason::HashMismatch,
            FileAbortReason::Backpressure,
            FileAbortReason::Timeout,
            FileAbortReason::ProtocolError,
            FileAbortReason::IoError,
        ];
        for reason in reasons {
            let text = file_abort_reason_text(Lang::Vi, reason);
            assert!(!text.is_empty(), "{reason:?}: no sentence");
            assert_ne!(
                text,
                format!("{reason:?}"),
                "the Debug name reached the UI for {reason:?}"
            );
        }
        // Backpressure - the one the SFU really sends to a receiver at high
        // water - names congestion rather than the enum.
        assert_eq!(
            file_abort_reason_text(Lang::Vi, FileAbortReason::Backpressure),
            i18n::t(Lang::Vi, K::RoomFileBackpressure)
        );
        // English has its own sentence for every one too.
        for reason in reasons {
            assert_ne!(
                file_abort_reason_text(Lang::En, reason),
                file_abort_reason_text(Lang::Vi, reason),
                "{reason:?}: EN and VI are the same sentence"
            );
        }
    }
}
