//! The meeting's media thread: subscribe, decode, mix — and publish what it did.
//!
//! This is the app-side half of M2's "one unit". It owns a thread that runs the
//! whole receive pipeline ([`openroom_client_media::pipeline::Pipeline`]) against a
//! real room, and it is driven exactly as the rest of the app is: commands in
//! over a channel, events out over a channel that iced streams into the message
//! queue, frames published through a shared buffer rather than as messages
//! (25 tiles at 30 fps is 750 messages a second the UI does not need). The
//! meeting screen reads the shared frames on its own frame clock and the stats
//! snapshot whenever one arrives, so a stalled socket can never stall a frame.
//!
//! Three things are deliberate, and they mirror [`crate::net`]:
//!
//! - **No async runtime.** The thread blocks on a socket with a timeout; the
//!   only future in the app is the channel that wakes iced (ADR-0023).
//! - **Failure is a value.** A room the client cannot subscribe to or a base URL
//!   the transport refuses becomes [`Event::Failed`] with a sentence, shown to
//!   the user, rather than a panic on a worker thread. A roster that names nobody
//!   but this client is not a failure: the receive half is deferred until someone
//!   joins, so a host alone in a room it just created still enters.
//! - **The thread exits when the meeting does.** Dropping the [`Handle`] closes
//!   the command channel and the loop returns; there is no "stop" message to
//!   forget, though [`Command::Stop`] exists so a leave is immediate rather than
//!   at the next pump.
//!
//! The layer policy is *this thread's* job, not the screen's: the governor needs
//! the measured CPU and the decoders, both of which live here. The screen sets a
//! tile's priority and reads the policy's decision back out of the snapshot.

use std::collections::{BTreeMap, VecDeque};
use std::net::{SocketAddr, ToSocketAddrs};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::thread;
use std::time::{Duration, Instant};

use iced::futures::Stream;
use iced::futures::channel::mpsc as fmpsc;

use openroom_client_core::http::{Api, ApiError, OfferKind, TcpTransport};
use openroom_client_core::join::JoinFailure;
use openroom_client_core::secret::Secret;
use openroom_client_media::aec::{EchoCanceller, Nlms, NoCanceller};
use openroom_client_media::aec3::Aec3Canceller;
use openroom_client_media::audio::{EncodeConfig, OPUS_RATE, OpusPureEncoder};
use openroom_client_media::camera_supervisor::{CameraState, Counters};
use openroom_client_media::device_select::{
    self, DeviceInventory, DeviceKind, DeviceSelection, FallbackReason,
};
use openroom_client_media::frame::YuvFrame;
use openroom_client_media::jitter::JitterConfig;
use openroom_client_media::loopback::Loopback;
use openroom_client_media::mic::{MicMode, MicPolicy};
use openroom_client_media::ns::{NoSuppressor, RnnoiseSuppressor, Suppressor};
use openroom_client_media::pipeline::{Pipeline, Stats};
use openroom_client_media::playback::{AudioCapture, NullDevice, Playback};
use openroom_client_media::policy::{Priority, stage_priorities};
use openroom_client_media::publish::Sender as AudioSender;
use openroom_client_media::screen_source::CaptureTarget;
use openroom_client_media::seat::{Seat, SeatError};
use openroom_client_media::send::{PacketSink, SendPath, VideoPacket};
use openroom_client_media::session::{ChannelEvent, Signaller, Subscriber, TransportStats};
use openroom_client_media::synthetic_send::{Paced, ToneCapture, WavReplay};
use openroom_proto::api::{JoinRoom, VideoKind};
use openroom_proto::canvas::CanvasMsg;
use openroom_proto::datachannel::{DataChannelKind, ReactionKind};
use openroom_proto::files::FileMsg;
use openroom_proto::ws::{ChatLine, RosterEntry};

use crate::camera::{Camera, SHUTDOWN_BOUND};
use crate::net_quality::{Estimator, NetQuality, NetSample};
use crate::reconnect::{ReconnectAction, ReconnectPolicy, ReconnectSm, ReconnectState};
use crate::screen::{Floor, OpenSource, PreviewSlot, ScreenOffer, ScreenRuntime, ShareNotice};
use crate::settings::{HwEncodeChoice, HwPolicyAtomic};
use crate::video::{
    CameraPreviewSlot, VIDEO_FPS, VIDEO_QUEUE_CAP, VideoSend, VideoSetup, retire_camera_preview,
};

/// The shared data-channel readiness the publisher leg reports into:
/// `[realtime, reliable, files]`, one slot per kind in
/// `openroom_client_media::session::DATA_CHANNEL_KINDS` order. The send
/// thread updates the slots and emits the snapshot, so the UI follows the one
/// leg that owns the application m-line (the subscriber offers no data
/// channels). A close clears its slot; the write path stays authoritative (it
/// refuses on a closed channel regardless of this snapshot).
pub(crate) type ChannelReadyState = Arc<Mutex<[bool; 3]>>;

/// Fold one channel happening (open/close) into the shared readiness and
/// return the merged snapshot to emit, or `None` when nothing changed.
fn note_channel_ready(
    ready: &ChannelReadyState,
    kind: openroom_proto::datachannel::DataChannelKind,
    open: bool,
) -> Option<(bool, bool, bool)> {
    use openroom_proto::datachannel::DataChannelKind;
    let index = match kind {
        DataChannelKind::Realtime => 0,
        DataChannelKind::Reliable => 1,
        DataChannelKind::Files => 2,
    };
    let mut guard = ready.lock().ok()?;
    if guard[index] == open {
        return None;
    }
    guard[index] = open;
    Some((guard[0], guard[1], guard[2]))
}

/// Forward drained channel happenings to the UI: reactions as themselves,
/// opens/closes as one merged [`Event::DataChannelsReady`] per change.
fn forward_channel_events(
    events: &EventSink,
    ready: &ChannelReadyState,
    happenings: Vec<ChannelEvent>,
) {
    for happening in happenings {
        match happening {
            ChannelEvent::ReactionReceived {
                sender_id,
                kind,
                seq,
            } => {
                events.send(Event::ReactionReceived {
                    sender_id,
                    kind,
                    seq,
                });
            }
            ChannelEvent::Canvas(msg) => {
                events.send(Event::Canvas(msg));
            }
            ChannelEvent::Files(msg) => {
                events.send(Event::Files(msg));
            }
            ChannelEvent::Open { kind } => {
                if let Some((rt, rel, files)) = note_channel_ready(ready, kind, true) {
                    events.send(Event::DataChannelsReady { rt, rel, files });
                }
            }
            ChannelEvent::Close { kind } => {
                if let Some((rt, rel, files)) = note_channel_ready(ready, kind, false) {
                    events.send(Event::DataChannelsReady { rt, rel, files });
                }
            }
        }
    }
}

/// Stack for the threads that drive a str0m session (the media thread and the
/// publisher send thread), in bytes.
///
/// The default 2 MiB is not enough for the receive path: measured in WSL on the
/// SFU regression test, 8 in-flight 32 KiB SCTP chunks overflow a 2 MiB stack
/// while 4 MiB passes. 8 MiB is 2x that passing figure of headroom. For file
/// transfer the measured 8-chunk bound is the worst case: the credit window
/// (`MAX_CREDITS_PER_TRANSFER` = 8 chunks) is what limits in-flight file
/// chunks. The same reliable channel also carries whiteboard snapshots - up to
/// `MAX_SNAPSHOT_CHUNKS` (64) chunks of 32 KiB written back-to-back, which the
/// 2 MiB reliable high-water permits - a larger producer this 8 MiB headroom
/// covers too. A live crash was symbolized on the media
/// thread inside that path (`Pipeline::step -> Subscriber::pump ->
/// JitterBuffer::push -> conceal::BoundaryConceal::render`, exception
/// 0xC0000005 execute at an unmapped address): the root cause is unproven, but
/// the stack pressure there is real measured evidence.
const SESSION_THREAD_STACK_BYTES: usize = 8 * 1024 * 1024;

/// The mixer's rate and width on a machine with no device: what every Opus
/// stream decodes to and what the null sink accepts. With the `audio-device`
/// feature [`open_playback`] returns the real speaker instead, and the mixer
/// takes the device's own rate and width — resampling once, on the way in.
const MIX_RATE: u32 = 48_000;
const MIX_CHANNELS: u16 = 2;

/// The decode budget the governor holds this thread to, in cores (M2's
/// default). It is the pipeline's own CPU, not the process's (ADR-0027).
const BUDGET_CORES: f32 = 1.0;

/// The budget, overridable for a measurement run with `OPENROOM_BUDGET_CORES`. The
/// product uses [`BUDGET_CORES`]; a harness that needs the governor to squeeze
/// on a host whose load would never reach the band can shrink the budget and
/// watch it step.
fn budget_cores() -> f32 {
    std::env::var("OPENROOM_BUDGET_CORES")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|c| *c > 0.0 && c.is_finite())
        .unwrap_or(BUDGET_CORES)
}

/// The pinned decision level for a measurement run, from `OPENROOM_GOVERNOR_PIN`.
///
/// `None` is the product: the governor follows the load. `Some(2)` holds the
/// table's `Visible → Throttle` row so a forced-Throttle run can be measured
/// without needing a host that actually overruns its budget.
fn governor_pin() -> Option<u8> {
    std::env::var("OPENROOM_GOVERNOR_PIN").ok()?.parse().ok()
}

/// How often the media loop re-reads the mic-control file ([`mic_control_path`]).
const MIC_CONTROL_POLL: Duration = Duration::from_millis(100);

/// A measurement-only microphone driver, from `OPENROOM_MIC_CONTROL`.
///
/// Set it to a path and the media loop reads that file (throttled) and applies
/// its verb as if the participant had pressed the mic control: `unmute` opens
/// this client's own microphone and reports it, so under allow mode the server's
/// SFU gate follows. It exists because the browser gate (`-Native`) must prove
/// the consent rule end to end — ADR-0018: no host action may open someone's
/// microphone — and the half that is the participant's *own* unmute has to be
/// performed by the participant, who is headless there. The product never reads
/// it: with the variable unset the loop polls nothing.
fn mic_control_path() -> Option<std::path::PathBuf> {
    std::env::var_os("OPENROOM_MIC_CONTROL").map(std::path::PathBuf::from)
}

/// The verb in the mic-control file: `Some(true)` for `mute`, `Some(false)` for
/// `unmute`, `None` for anything else (an empty or absent file is "no change").
fn read_mic_control(path: &std::path::Path) -> Option<bool> {
    match std::fs::read_to_string(path).ok()?.trim() {
        "mute" => Some(true),
        "unmute" => Some(false),
        _ => None,
    }
}

/// How often the media loop re-reads the camera-control file.
const CAMERA_CONTROL_POLL: Duration = Duration::from_millis(100);

/// A measurement-only camera driver, from `OPENROOM_CAMERA_CONTROL`.
///
/// The same shape and the same reason as [`mic_control_path`]: the `-Native`
/// gate has to prove that turning the camera off stops the video packets while
/// the audio keeps flowing, and the participant is headless there. The file holds
/// `off` or `on`, and the loop applies it exactly as the dock's camera control
/// does ([`Command::SetCamEnabled`] → [`crate::camera::Camera::set_enabled`]), so
/// the state machine, the device release and the reported state are the
/// product's. With the variable unset the loop polls nothing.
fn camera_control_path() -> Option<std::path::PathBuf> {
    std::env::var_os("OPENROOM_CAMERA_CONTROL").map(std::path::PathBuf::from)
}

/// The verb in the camera-control file: `Some(false)` for `off`, `Some(true)`
/// for `on`, `None` for anything else.
fn read_camera_control(path: &std::path::Path) -> Option<bool> {
    match std::fs::read_to_string(path).ok()?.trim() {
        "off" => Some(false),
        "on" => Some(true),
        _ => None,
    }
}

/// The one thing a camera report needs from the room socket.
///
/// A trait rather than the seat's `Outbox` so the state machine below is
/// testable without a connection: the outbox is built inside the seat, which
/// owns a real socket, and the unit test records the reports instead.
trait CameraReports {
    fn set_camera_off(&self, off: bool);
}

impl CameraReports for openroom_client_media::seat::Outbox {
    fn set_camera_off(&self, off: bool) {
        openroom_client_media::seat::Outbox::set_camera_off(self, off);
    }
}

/// Apply the camera control the dock's button performs: ask the supervisor,
/// tell the room, and drop the self-view on a release.
///
/// Every entry point that toggles the camera goes through here — the dock's
/// [`Command::SetCamEnabled`] and the `OPENROOM_CAMERA_CONTROL` measurement driver —
/// so the state machine, the device release **and** the reported state are the
/// product's. A path that only called `set_enabled` would leave the room's
/// `camera_off` stale: a remote viewer would keep the last frame, and the SFU
/// would keep asking a camera-off publisher for keyframes.
///
/// A build with no camera (or a meeting that chose `Source::None`) has nothing
/// to turn on, so the report is `off` whatever `on` asks; the dock's own
/// controls never reach here without a camera, but the measurement driver can.
///
/// `reported` is the value last sent, so the supervisor's own transitions
/// ([`report_camera_state`]) do not repeat this one.
fn apply_camera_control(
    camera: Option<&Camera>,
    on: bool,
    outbox: &impl CameraReports,
    preview: &SelfView,
    reported: &mut Option<bool>,
) {
    if let Some(c) = camera {
        c.set_enabled(on);
    }
    // No device means no picture: the report is then `off` whatever `on` asks,
    // so the measurement driver cannot tell the room about a camera this build
    // does not have. With a device it follows `on` and converges with the
    // supervisor's own transition ([`report_camera_state`]).
    let off = camera.is_none() || !on;
    outbox.set_camera_off(off);
    *reported = Some(off);
    if !on {
        retire_camera_preview(&preview.slot, &preview.epoch);
    }
}

/// Report the state the camera supervisor reached, when the room has not
/// heard it.
///
/// The dock's control is not the only way the camera changes: the device can
/// be lost (unplugged, or claimed by another application) or come back on its
/// own retry. Without this the room keeps drawing the last decoded frame and
/// the SFU keeps asking a camera that produces nothing for keyframes — the
/// FIX-L1 symptom through a second trigger. `Opening` is deliberately silent:
/// it is a device coming up, not a statement about what the room should draw,
/// and reporting it would flap `camera_off` on every retry.
fn report_camera_state(
    outbox: &impl CameraReports,
    reported: &mut Option<bool>,
    state: CameraState,
) {
    let off = match state {
        CameraState::Running => false,
        CameraState::Off | CameraState::Lost | CameraState::Retrying | CameraState::Paused => true,
        CameraState::Opening | CameraState::Stopped => return,
    };
    if *reported != Some(off) {
        outbox.set_camera_off(off);
        *reported = Some(off);
    }
}

/// The shared transport-statistics snapshot the media loop and the UI read
/// through one lock (a single writer, many readers).
type SharedTransportStats = std::sync::Arc<std::sync::Mutex<TransportStats>>;

/// How often the media loop re-reads the screen-control file.
const SCREEN_CONTROL_POLL: Duration = Duration::from_millis(100);

/// A measurement-only screen-share driver, from `OPENROOM_SCREEN_CONTROL`.
///
/// The same shape and the same reason as [`mic_control_path`] and
/// [`camera_control_path`]: the `-Native` gate has to observe the desktop
/// *start* a share end to end through a server — the floor claim, the
/// `Screen`-tagged offer and the encoded frames — and the participant is
/// headless there. The file holds `start` or `stop`, and the loop applies it
/// exactly as the dock's share control does ([`Command::SetScreen`] → the send
/// thread's `apply_share`), so the claim, the report and the teardown are the
/// product's. With the variable unset the loop polls nothing.
fn screen_control_path() -> Option<std::path::PathBuf> {
    std::env::var_os("OPENROOM_SCREEN_CONTROL").map(std::path::PathBuf::from)
}

/// The verb in the screen-control file: `Some(true)` for `start`, `Some(false)`
/// for `stop`, `None` for anything else (an empty or absent file is no change).
fn read_screen_control(path: &std::path::Path) -> Option<bool> {
    match std::fs::read_to_string(path).ok()?.trim() {
        "start" => Some(true),
        "stop" => Some(false),
        _ => None,
    }
}

/// Apply the participant's own microphone choice: flip the policy, tell the room
/// (so the server's SFU gate follows the participant's own state), and report it
/// to the UI. Runs on the send thread, which owns the path; `tell` is the room
/// report the caller configured (the seat's outbox in the product).
fn set_self_mic<T: FnMut(bool)>(
    path: &mut SendPath,
    tell: &mut T,
    events: &EventSink,
    muted: bool,
) {
    path.mic_mut().set_self_muted(muted);
    tell(path.mic().self_muted());
    events.send(Event::Mic(mic_reply(path)));
}

/// Why a switch fell back off the device that was asked for. A reopen driven by
/// the backend reporting the device gone is a *loss*; a pick that simply failed
/// to open is an *open error* the user can retry. The two read differently in
/// the dock, so the loop must not conflate them.
fn switch_fallback_reason(on_loss: bool) -> FallbackReason {
    if on_loss {
        FallbackReason::Lost
    } else {
        FallbackReason::OpenFailed
    }
}

/// Whether a loss poll should reopen now, given what it last reopened for.
///
/// A reopen is attempted once per loss, not once per tick: a reopen that is
/// rejected (an unmixable device, or a mixer that refuses the new format) leaves
/// the old, still-lost handle in place, so an unguarded poll would reopen and
/// warn every tick. A device that comes back clears the latch (the caller
/// forgets `reopen_for` when `lost` is false), so a later loss re-fires; a new
/// pick also re-fires because the selection differs.
fn reopen_now(lost: bool, reopen_for: Option<&DeviceSelection>, sel: &DeviceSelection) -> bool {
    lost && reopen_for != Some(sel)
}

/// One switch's outcome: what opened, the selection now in force (to be
/// committed by the caller), and why it is not the requested pick (`None` when
/// it is). `Some(FallbackReason::NoDevices)` means nothing opened and the kind
/// is degraded to silence.
struct Switched<T> {
    device: T,
    effective: DeviceSelection,
    fallback: Option<FallbackReason>,
}

/// The shape every device switch shares: open the pick, then the system default,
/// then degrade (silence / a null sink) so a bad pick or a vanished device never
/// kills the meeting. Pure over the opener and the degrade, so the three branches
/// and the reason they report are testable without a real device.
///
/// A reopen driven by a loss (`on_loss`) reports `Lost` even when it lands on
/// the pick itself: the backend said the device went away, and the dock tells
/// the user so rather than staying silent.
fn switch_with<T>(
    label: &str,
    sel: &DeviceSelection,
    on_loss: bool,
    mut open: impl FnMut(&DeviceSelection) -> Result<T, String>,
    degrade: impl FnOnce() -> T,
) -> Switched<T> {
    match open(sel) {
        Ok(device) => Switched {
            device,
            effective: sel.clone(),
            fallback: on_loss.then_some(FallbackReason::Lost),
        },
        Err(e) => {
            tracing::warn!(error = %e, "{label} switch failed; falling back to the system default");
            match open(&DeviceSelection::Default) {
                // A reopen after the backend reported the device gone says so;
                // a pick that merely failed to open is an open error.
                Ok(device) => Switched {
                    device,
                    effective: DeviceSelection::Default,
                    fallback: Some(switch_fallback_reason(on_loss)),
                },
                Err(e2) => {
                    tracing::warn!(error = %e2, "no {label} after the switch; degrading");
                    Switched {
                        device: degrade(),
                        effective: DeviceSelection::Default,
                        fallback: Some(FallbackReason::NoDevices),
                    }
                }
            }
        }
    }
}

/// Build a fresh microphone for a switch, falling back to the system default and
/// then to silence, so a bad pick or a vanished device never kills the meeting.
/// Returns the capture, the selection now in force, and, when it is not the
/// device that was asked for, why.
fn build_switched_capture(sel: &DeviceSelection, on_loss: bool) -> Switched<Box<dyn AudioCapture>> {
    switch_with(
        "microphone",
        sel,
        on_loss,
        open_microphone_selected,
        silent_capture,
    )
}

/// Apply a microphone switch on the send thread: rebuild the capture, tap it
/// with the *same* meter slot (or the dock's level would go dead), and hand the
/// path a fresh canceller aligned to the new device. The microphone policy lives
/// inside the path and is untouched, so a muted participant stays muted across
/// the switch and the room's host mute still holds.
///
/// `current` is the selection in force before the attempt: a swap the path
/// rejects leaves that device open, so the notice reports it rather than the
/// pick that failed (which would leave the modal ticking a device not open).
#[allow(clippy::too_many_arguments)] // one arg per piece of the swap under test
fn switch_mic(
    path: &mut SendPath,
    sel: &DeviceSelection,
    current: &DeviceSelection,
    output_delay: &AtomicU64,
    mic_level: &MicLevel,
    aec_enabled: &Arc<AtomicBool>,
    events: &EventSink,
    on_loss: bool,
) -> Option<DeviceSelection> {
    let switched = build_switched_capture(sel, on_loss);
    let capture: Box<dyn AudioCapture> =
        Box::new(LevelTap::new(switched.device, Arc::clone(mic_level)));
    let device_delay =
        frames_for_us(capture.capture_delay_us_avg() + output_delay.load(Ordering::Relaxed));
    // The fresh canceller carries the same settings toggle as the publisher
    // build's, around the same environment-selected choice: a switch must not
    // silently re-enable cancellation the user turned off (or drop the
    // canceller they turned on). The suppressor inside the path is untouched
    // by the swap and keeps its own wrapper and flag across it.
    let choice = aec_choice(std::env::var("OPENROOM_AEC").ok().as_deref());
    let canceller = Box::new(ToggleCanceller::new(
        canceller(device_delay),
        choice,
        Arc::clone(aec_enabled),
        device_delay,
    ));
    match path.swap_capture(capture, canceller, device_delay) {
        Ok(()) => {
            // Report the selection actually in force, not the one asked for: a
            // pick that failed to open lands on the system default (or on
            // silence), and the dock must hear that rather than the dead pick.
            if switched.fallback == Some(FallbackReason::NoDevices) {
                tracing::warn!(
                    reason = ?FallbackReason::NoDevices,
                    "no microphone device; the microphone is silent"
                );
            } else if switched.effective == *sel {
                if on_loss {
                    tracing::info!(selection = ?switched.effective, "microphone switched");
                } else {
                    tracing::info!(selection = ?switched.effective, "audio mic switched");
                }
            } else {
                tracing::warn!(
                    selection = ?switched.effective,
                    reason = ?switched.fallback,
                    "microphone switch fell back to the system default"
                );
            }
            if let Some(reason) = switched.fallback {
                events.send(Event::DeviceNotice {
                    kind: DeviceKind::Mic,
                    reason,
                    selection: Some(switched.effective.clone()),
                });
            }
            Some(switched.effective)
        }
        Err(e) => {
            tracing::warn!(error = %e, "microphone switch rejected; keeping the current device");
            events.send(Event::DeviceNotice {
                kind: DeviceKind::Mic,
                reason: FallbackReason::OpenFailed,
                selection: Some(current.clone()),
            });
            None
        }
    }
}

/// The jitter-buffer policy, overridable for a measurement run with
/// `OPENROOM_AUDIO_JITTER`.
///
/// The product default is the mean-based adaptive target. The sweep's
/// alternative holds the observed p95 plus a margin:
///
/// - `mean` (or unset) — [`JitterConfig::lan`] unchanged.
/// - `p95` — the p95 floor with the default [`JitterConfig::p95_margin_frames`].
/// - `p95:<ms>` — the p95 floor with this margin in milliseconds.
///
/// Anything unrecognised falls back to the product default rather than failing a
/// meeting on a typo.
fn jitter_config() -> JitterConfig {
    let mut cfg = JitterConfig::lan();
    let Ok(raw) = std::env::var("OPENROOM_AUDIO_JITTER") else {
        return cfg;
    };
    let raw = raw.trim();
    if raw == "mean" || raw.is_empty() {
        return cfg;
    }
    if let Some(rest) = raw.strip_prefix("p95") {
        let margin = rest
            .strip_prefix(':')
            .and_then(|ms| ms.trim().parse::<f64>().ok())
            .filter(|ms| *ms >= 0.0 && ms.is_finite())
            .map(|ms| {
                (ms / 1000.0 * f64::from(openroom_client_media::jitter::RATE)).round() as usize
            })
            .unwrap_or(cfg.p95_margin_frames);
        cfg = cfg.with_p95_floor(margin);
    }
    cfg
}

/// The device-side lead, overridable for the ring-depth experiment with
/// `OPENROOM_AUDIO_LEAD_MS`. The product default is the pacer's 80 ms; the value is
/// clamped by `Pipeline::with_lead_ms` to the legal 40–160 ms range.
fn lead_override_ms() -> Option<u64> {
    std::env::var("OPENROOM_AUDIO_LEAD_MS").ok()?.parse().ok()
}

/// How long between stats snapshots. Half a second is a UI cadence, not a
/// measurement one: the probe measures per frame, the screen only has to look
/// alive.
const SNAPSHOT_EVERY: Duration = Duration::from_millis(500);

/// How often the seat's screen-share state is read for the UI. The same
/// half-second cadence as the stats snapshot: a Stage that changes hands this
/// late is still immediate to a person watching.
const SHARE_POLL: Duration = Duration::from_millis(500);

/// How long a roster change waits before the subscriber is re-offered. The
/// SFU pins a subscriber's routes at accept, so a changed publisher list (a
/// late Web join, a reload/rejoin with a new participant id) needs a fresh
/// subscriber offer; the debounce coalesces a burst of roster frames into one
/// offer and the latest roster always wins.
const ROSTER_REBUILD_DEBOUNCE: Duration = Duration::from_millis(400);
/// How long a failed subscriber roster rebuild waits before retrying. The
/// current pipeline keeps running meanwhile.
const ROSTER_REBUILD_RETRY: Duration = Duration::from_secs(1);

/// How often a promoted presenter screen with no decoded picture yet is
/// re-asked for a keyframe: the promotion ask is once, so a screen held
/// behind the SFU first-keyframe gate needs the retry to start at all.
const PRESENTER_KEYFRAME_RETRY: Duration = Duration::from_secs(1);
/// How long a promoted presenter may go without a decoded picture before
/// the once-per-episode warning: long enough for a slow start, short
/// enough that a black Stage is named in the log within seconds.
const PRESENTER_NO_PICTURE_WARN: Duration = Duration::from_secs(10);

/// How often the seat's presence (roster, chat, hand) is read for the UI. Faster
/// than the share poll because a hand going up and a chat line arriving are
/// things people watch happen; a fifth of a second is under the threshold where
/// that reads as lag.
const PRESENCE_POLL: Duration = Duration::from_millis(200);

/// How often this client's own microphone level is sampled for the active-speaker
/// signal, and the smoothing around it. A level at or above the onset starts
/// speech; it is held for the hold time after the last loud sample, so the flag
/// does not flicker in the pauses between words. The threshold is on the meter's
/// 0..=1 (dB) scale, not the browser's linear RMS, so it is the desktop's own
/// number rather than a copy.
const SPEAKING_POLL: Duration = Duration::from_millis(250);
/// The meter level, on the same 0..=1 scale, at or above which this client is
/// treated as speaking. Public because the meeting screen marks this client's own
/// tile from the same meter (app.mic_level) before the server's echo arrives, so
/// the two thresholds cannot drift apart.
pub const SPEAKING_ONSET: f32 = 0.4;
const SPEAKING_HOLD: Duration = Duration::from_millis(900);

/// One poll of the active-speaker detector: the flag and the hold deadline a
/// step later. A loud sample starts speaking and refreshes the hold; a quiet
/// one keeps a running hold alive but never restarts it; a muted microphone
/// (the user's own or a host's) drops it at once, so the hold can never
/// outlive the mute. Kept pure so the timing is testable without a device or a
/// clock.
fn speaking_step(
    was_speaking: bool,
    loud: bool,
    muted: bool,
    now: Instant,
    hold_until: Instant,
) -> (bool, Instant) {
    if muted {
        return (false, now);
    }
    let hold_until = if loud {
        now + SPEAKING_HOLD
    } else {
        hold_until
    };
    (loud || (was_speaking && now < hold_until), hold_until)
}

/// How long the loop blocks on the socket before checking its commands. Short
/// enough that a leave is prompt, long enough that an idle meeting is not a
/// spin. It is also the send path's pump cadence, so it bounds the capture ring
/// backlog: a 20 ms wait let ~18 ms of audio sit unread in the device ring
/// before every read, and the send probe measured it (`capture_queue_ms_avg`).
/// 5 ms holds the backlog near one device period without a busy loop.
const PUMP_WAIT: Duration = Duration::from_millis(5);

/// How long a failed deferred receive build waits before it retries. A roster
/// change still triggers a build at once; this timer is for the failure that no
/// later message would otherwise retry, so a host is never left with a guest it
/// can see but cannot hear.
const RECEIVE_RETRY: Duration = Duration::from_secs(2);

/// How often the process's CPU is sampled for the governor.
const LOAD_INTERVAL: Duration = Duration::from_millis(500);

/// How often the audio path is summarised in the log. A defect that takes
/// minutes to become audible must leave a series of measurements, not one
/// snapshot at the end.
const AUDIO_LOG_EVERY: Duration = Duration::from_secs(60);

/// The base for live tiles' texture ids, so they can never collide with the
/// synthetic grid's (which counts from one).
const LIVE_ID_BASE: u64 = 1 << 40;

/// Where the newest decoded picture for each slot lives, shared with the UI.
///
/// `(generation, frame)`: the generation is what tells the renderer the picture
/// changed, exactly as the synthetic grid's frame index does, so one tile is not
/// re-uploaded when only its neighbour moved.
pub type Frames = Arc<Mutex<Vec<Option<(u64, Arc<YuvFrame>)>>>>;

/// How the subscriber laid the meeting out: the publishers, in offer order.
///
/// Camera slots are `0..publishers.len()` and the screen slots follow, one per
/// publisher in the same order, so a participant's screen is
/// `publishers.len() + index`. The UI maps a presenter id to its screen slot
/// with [`Layout::screen_slot_for`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    /// The publishers this client subscribes to, in the subscriber's offer
    /// order. Empty until the first [`Event::Layout`].
    pub publishers: Vec<String>,
    /// Display names, by participant id, from the roster the thread reads at
    /// join. A participant who joined after this client has no entry, and the
    /// Stage bar falls back to the id rather than inventing a name.
    pub names: std::collections::BTreeMap<String, String>,
}

impl Layout {
    /// The screen slot for publisher `id`, if this client subscribes to them:
    /// the screen half follows the camera half in the same order.
    pub fn screen_slot_for(&self, id: &str) -> Option<usize> {
        self.publishers
            .iter()
            .position(|p| p == id)
            .map(|i| self.publishers.len() + i)
    }

    /// The display name the roster gave participant `id`, if it was in it.
    pub fn name_for(&self, id: &str) -> Option<&str> {
        self.names.get(id).map(String::as_str)
    }
}

/// The room's screen-share state, mirroring the seat's socket: who is
/// presenting (if anyone) and the room's share policy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShareState {
    /// The presenting participant's id, or `None` when the room is not sharing.
    pub presenter: Option<String>,
    /// "all" | "host_only", as the server stated it. Empty until `Joined`.
    pub policy: String,
}

/// The room's live presence, as the seat's socket last reported it: the roster
/// (each participant's name, role, mic/camera flags, hand and speaking state),
/// the recent chat transcript, and this client's own hand.
///
/// The media thread polls [`openroom_client_media::seat::PresenceSignals`] and hands
/// the UI a whole snapshot on every change, rather than a per-field event: the
/// roster and transcript are small and bounded, so one value is simpler to keep
/// consistent than a delta stream that could arrive out of order.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomState {
    /// This client's own participant id, so the UI can mark its own roster row
    /// and not count its own messages as unread.
    pub me: String,
    /// The room's roster, in join order.
    pub roster: Vec<RosterEntry>,
    /// The recent chat, oldest first, bounded to the server's ring size.
    pub chat: Vec<ChatLine>,
    /// This client's own hand, as the server last stated it. The button is
    /// optimistic; this is the truth that follows.
    pub my_hand: bool,
    /// Whether the room is locked, as the server last stated it. Room-wide, so
    /// every participant shows the same badge.
    pub locked: bool,
}

/// The local screen share, as the send thread last reported it.
///
/// Distinct from [`ShareState`], which is the *room's* presenter and policy:
/// this is this client's own share, and it is what the dock's share control
/// reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenReply {
    /// Whether this client is sharing right now.
    pub sharing: bool,
    /// A share transition is in flight: the claim has been sent and its
    /// answer has not arrived, so the dock says so and refuses a second
    /// press. False while stopped, and while another transition runs.
    pub claiming: bool,
    /// Whether this meeting offered a screen m-line, so the dock's control is
    /// pressable only when a share can be backed. A meeting with no screen
    /// source draws it disabled, with `RoomShareUnavailable` beside it.
    pub control: bool,
    /// The sentence from a start that failed or a share that died.
    pub error: Option<String>,
    /// True exactly when a live window share ended because its window was
    /// closed. It is the one end that is neither the user's stop nor an error:
    /// the send thread reports it so the dock can name the cause without
    /// painting a failure. Mutually exclusive with `error`.
    pub target_closed: bool,
    /// True while a browser-tab share is paused because another tab is
    /// showing: the share is still up (sharing stays true), but no live
    /// frames go out. Mutually exclusive with tab_closed and with
    /// target_closed.
    pub tab_paused: bool,
    /// True exactly when a live browser-tab share ended because its tab was
    /// closed. Like target_closed it is neither the user's stop nor an
    /// error. Mutually exclusive with tab_paused and with target_closed.
    pub tab_closed: bool,
}

/// This client's own system-audio share, as the send thread last reported it.
///
/// `available` is a property of the build and OS (does a capture backend
/// exist); `active` is whether the loopback is running and mixed into the
/// outbound audio right now. The picker draws its checkbox from `available`;
/// the live-share cue shows `active` and any `error`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareAudioReply {
    /// Whether this build and OS can capture system audio at all.
    pub available: bool,
    /// Whether the loopback capture is running and mixed into the send path.
    pub active: bool,
    /// The sentence from a capture that failed to start, if any.
    pub error: Option<String>,
}

/// Everything the thread needs to start: the deployment, the room, who we are.
pub struct Start {
    /// The deployment's base URL (`http://host:port`).
    pub base: String,
    pub room: String,
    /// This client's own participant id, so it does not subscribe to itself.
    pub me: String,
    pub token: Secret,
    /// This client's display name and the room passcode, retained for the
    /// meeting's life so a Tier-2 rebuild can re-join presenting the
    /// credential it already holds. Never logged.
    pub display_name: String,
    pub passcode: String,
    /// Whether the meeting starts with its camera on. The supervisor is built
    /// with this before its worker starts, so a meeting that begins camera-off
    /// never opens the device even for one pull.
    pub cam: bool,
    /// Whether the meeting starts with its own microphone muted: the pre-join
    /// lobby's answer, applied to the room's mic policy before the first block,
    /// so choosing "mic off" there never leaks one frame of room audio.
    pub initial_mic_muted: bool,
    /// The devices the meeting opens on, as the lobby picked them. The speaker
    /// and the camera are opened on the media thread; the microphone is opened
    /// on the send thread, so the pick rides `SendSetup` there. `Default`
    /// follows the OS default, re-resolved on every open.
    pub mic_device: DeviceSelection,
    pub speaker_device: DeviceSelection,
    pub camera_device: DeviceSelection,
    /// Test seam: when set, replaces the environment's camera source. The
    /// app passes None, so a shipped meeting reads the environment
    /// exactly as before.
    pub camera_source_override: Option<crate::camera::Source>,
    /// Test seam: when set, replaces the environment's publish mode. The
    /// app passes None, so a shipped meeting reads the environment
    /// exactly as before.
    pub publish_override: Option<Publish>,
}

/// What a publisher sends, from `OPENROOM_PUBLISH` or the product's own default.
///
/// A measurement run names a source whose level is known, which is exactly what
/// the smoke gate needs a receiver to check. An unset `OPENROOM_PUBLISH` is the
/// product's interactive meeting, which opens [`Publish::Product`] when it can
/// back a screen share and [`Publish::DataOnly`] otherwise (see `publish_for`):
/// every meeting has a publisher leg, because that is the leg carrying the
/// room's data channels. The product's own audio
/// m-line carries the machine's microphone, so the dock's Mute/PTT control and
/// its level meter act on real voice.
#[derive(Clone, Debug)]
pub enum Publish {
    /// A 440 Hz tone, the audio twin of the counter frame.
    Tone,
    /// A local speech WAV, replayed as if it were a microphone. The file is
    /// never committed.
    Speech(std::path::PathBuf),
    /// The machine's own microphone (the WSLg input path). This is the ear
    /// round's mode: what the operator speaks is what Chrome receives.
    Mic,
    /// The product's interactive publisher, opened when `OPENROOM_PUBLISH` is unset
    /// and the meeting can back a screen share.
    ///
    /// It publishes the camera when one is configured, a `Screen`-tagged m-line
    /// the user can start, and the machine's own microphone on its audio m-line,
    /// which every media publisher offer carries. The dock's Mute/PTT control and its
    /// level meter act on that capture; when no device can be opened the audio
    /// falls back to a silent track, so a share never fails for want of a
    /// microphone. That is what makes a launched meeting able to share and to
    /// speak with one click, with no variable to set.
    Product,
    /// The data-only publisher: no capture, no media m-line, only the three
    /// data channels.
    ///
    /// A meeting always has a publisher leg so the room's data channels exist
    /// (reactions ride them), even when there is nothing to send: this is what
    /// `publish_for` selects when no screen source and no `OPENROOM_PUBLISH`
    /// source is configured. It opens no device and carries no microphone
    /// (`carries_microphone` is false), so the dock offers no microphone
    /// control over it.
    DataOnly,
}

impl Publish {
    /// Whether this publisher carries a microphone the dock can mute.
    ///
    /// Every mode that offers an audio m-line does: the measurement sources are
    /// real or generated, and the product's interactive meeting opens the
    /// machine's microphone (falling back to silence only when no device can be
    /// opened, which a mute still acts on). The data-only publisher is the
    /// exception - it has no audio m-line at all. Written as an exhaustive match
    /// so a new variant must decide here.
    fn carries_microphone(&self) -> bool {
        match self {
            Publish::Tone | Publish::Speech(_) | Publish::Mic | Publish::Product => true,
            Publish::DataOnly => false,
        }
    }
}

/// Read `OPENROOM_PUBLISH` (`tone`, `speech` or `mic`), or `None` when it is unset.
///
/// Unset is not "subscribe-only" on its own: `publish_for` turns it into
/// [`Publish::Product`] when the meeting can back a screen share (so a launched
/// meeting offers one) and [`Publish::DataOnly`] otherwise.
fn publish_mode() -> Result<Option<Publish>, String> {
    match std::env::var("OPENROOM_PUBLISH").as_deref() {
        Ok("tone") => Ok(Some(Publish::Tone)),
        Ok("mic") => Ok(Some(Publish::Mic)),
        Ok("speech") => {
            let path = std::env::var_os("OPENROOM_PUBLISH_WAV")
                .ok_or("OPENROOM_PUBLISH=speech needs OPENROOM_PUBLISH_WAV=<path to a WAV>")?;
            Ok(Some(Publish::Speech(path.into())))
        }
        Ok("") | Err(_) => Ok(None),
        Ok(other) => Err(format!(
            "OPENROOM_PUBLISH={other:?} is not `tone`, `speech` or `mic`"
        )),
    }
}

/// Which publisher this meeting opens, from `OPENROOM_PUBLISH` or the defaults.
///
/// `OPENROOM_PUBLISH` names a measurement source and always wins. With it unset, the
/// product's interactive meeting opens [`Publish::Product`] when it can back a
/// screen share, so the Share control is pressable from the first tick with no
/// variable set; a meeting with no screen source opens [`Publish::DataOnly`]
/// instead. It is never `None`: the publisher leg carries the room's data
/// channels, so it exists even when there is nothing to send.
fn publish_for(or_publish: Option<Publish>, has_screen: bool) -> Option<Publish> {
    match or_publish {
        Some(mode) => Some(mode),
        None if has_screen => Some(Publish::Product),
        // Nothing to send, but the channels still want a leg: reactions ride
        // the publisher's reliable channel, and the subscriber offers none.
        None => Some(Publish::DataOnly),
    }
}

/// Whether this run offers and sends video, from `OPENROOM_VIDEO`.
///
/// On by default: a meeting that publishes audio and has a camera should show
/// its camera. `OPENROOM_VIDEO=off` (or `none`/`0`) is the `-Native` negative control:
/// the publisher offers no video m-line at all, so a receiver sees no track and
/// the video spec must fail — the proof that what it asserts is the video path
/// and not the harness staying green.
fn video_enabled() -> bool {
    !matches!(
        std::env::var("OPENROOM_VIDEO")
            .ok()
            .as_deref()
            .map(str::trim),
        Some("off" | "none" | "0")
    )
}

/// Whether a stale seat credential may be refreshed by re-joining, from
/// `OPENROOM_STALE_REJOIN`.
///
/// On by default: a seat the server has forgotten after a drop is refreshed
/// by one re-join presenting the old credential, so a removal stays a
/// removal and a drop does not end the meeting. `off`/`none`/`0` is the
/// negative control: the stale credential runs the ordinary Tier-2 failure
/// path instead.
fn stale_rejoin_enabled() -> bool {
    !matches!(
        std::env::var("OPENROOM_STALE_REJOIN")
            .ok()
            .as_deref()
            .map(str::trim),
        Some("off" | "none" | "0")
    )
}

/// Whether the transport-stats feeder polls the session caches, from
/// the OPENROOM_NET_STATS environment variable (FnF-4). On by default;
/// off/none/0 reproduces the pre-FnF-4 behaviour exactly (legacy
/// jitter/gap/error signals only, no RTT/loss inputs). Read per feeder
/// tick, at one site.
fn net_stats_enabled_from(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim), Some("off" | "none" | "0"))
}

fn net_stats_enabled() -> bool {
    net_stats_enabled_from(std::env::var("OPENROOM_NET_STATS").ok().as_deref())
}

/// Whether keyframe requests are honoured, from `OPENROOM_PLI`.
///
/// On by default. `OPENROOM_PLI=off` is the negative control for keyframe recovery:
/// the mask still fills (a PLI reaches the session) but the encoder never forces
/// an IDR from it, so a receiver that needs a keyframe stays broken.
fn pli_enabled() -> bool {
    !matches!(
        std::env::var("OPENROOM_PLI").ok().as_deref().map(str::trim),
        Some("off" | "none" | "0")
    )
}

/// Whether the video send's encode-cost governor may shed the high layer, from
/// `OPENROOM_VIDEO_GOVERNOR`.
///
/// On by default. `OPENROOM_VIDEO_GOVERNOR=off` encodes both layers on every frame
/// regardless of cost, for a measurement run that wants the full encode cost of
/// the two layers on every frame rather than of whatever shape the governor
/// settled on.
fn governor_enabled() -> bool {
    !matches!(
        std::env::var("OPENROOM_VIDEO_GOVERNOR")
            .ok()
            .as_deref()
            .map(str::trim),
        Some("off" | "none" | "0")
    )
}

/// The Opus framing this process sends, from `OPENROOM_OPUS_FRAME_MS`.
///
/// 20 ms is the product default: one frame is one packet at the rate a real
/// microphone uses. `OPENROOM_OPUS_FRAME_MS=10` is the measured opt-in — it halves the
/// framing wait (`frame_age`) and gives the receiver a finer floor, at double the
/// packet rate. Any other value (or none) keeps the 20 ms default, so a typo
/// cannot select a framing Opus does not have.
fn encode_config() -> EncodeConfig {
    if std::env::var("OPENROOM_OPUS_FRAME_MS").ok().as_deref() == Some("10") {
        EncodeConfig {
            frame_samples: OPUS_RATE as usize / 100,
            ..EncodeConfig::default()
        }
    } else {
        EncodeConfig::default()
    }
}

/// Convert a device-layer delay in microseconds to frames at Opus's 48 kHz.
fn frames_for_us(us: u64) -> usize {
    (u128::from(us) * u128::from(OPUS_RATE) / 1_000_000) as usize
}

/// The three echo-canceller choices, parsed once so the UI and the media
/// thread cannot disagree about which one is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AecChoice {
    /// The explicit opt-out (`OPENROOM_AEC=off` / `headset-only`): no canceller, and
    /// the dock shows the "echo cancellation off - use headphones" warning.
    HeadsetOnly,
    Nlms,
    /// The shipped default since the Track 1B acceptance (2026-11-27): the
    /// pure-Rust AEC3 in `openroom_client_media::aec3`.
    #[default]
    Aec3,
}

/// Parse `OPENROOM_AEC`. **Unset is the shipped `Aec3`** (Track 1B acceptance,
/// 2026-11-27); `off` and `headset-only` are the explicit opt-out to the
/// un-cancelled `HeadsetOnly` (the dock warning then shows), and `nlms` selects
/// the experimental adaptive canceller. An unknown value keeps the shipped
/// default, so a typo does not silently take the audio off AEC3.
///
/// Case-sensitive by design: the variable is a switch an operator types, and
/// `AEC3`/`Nlms` are not the documented values. They fall through to the
/// default (`Aec3`), which is the path the product already ships.
pub fn aec_choice(opt_in: Option<&str>) -> AecChoice {
    match opt_in {
        Some("off") | Some("headset-only") => AecChoice::HeadsetOnly,
        Some("nlms") => AecChoice::Nlms,
        // Unset, `aec3`, and any unrecognised value: the shipped AEC3 default.
        _ => AecChoice::Aec3,
    }
}

impl AecChoice {
    /// Whether the selected canceller actually cancels echo. `HeadsetOnly` is
    /// the explicit `off`/`headset-only` opt-out (the un-cancelled
    /// `NoCanceller`); `Aec3` (the default) and `Nlms` are the ones that do.
    pub fn cancels_echo(self) -> bool {
        !matches!(self, Self::HeadsetOnly)
    }
}

/// The echo canceller the meeting runs: the AEC3 default unless the operator
/// explicitly opts out. `OPENROOM_AEC=off` / `headset-only` selects the un-cancelled
/// `NoCanceller`; `OPENROOM_AEC=nlms` selects the experimental adaptive canceller
/// aligned to the device-reported delay (`device_delay_frames`, capture + output
/// buffer) as its starting point and re-aligned by the send path's live
/// estimate; `OPENROOM_AEC=aec3` (or unset, the shipped default since the Track 1B
/// acceptance, 2026-11-27) selects the pure-Rust AEC3 and its own internal
/// delay estimator.
///
/// The default is a **value**, not a `cfg`: AEC3 ships by default, the two
/// other paths are values, and this is the one place the choice is made.
fn canceller(device_delay_frames: usize) -> Box<dyn EchoCanceller> {
    canceller_for(
        std::env::var("OPENROOM_AEC").ok().as_deref(),
        device_delay_frames,
    )
}

/// The pure half of [`canceller`], so the default is testable without touching
/// the process environment: `None` (unset) is the shipped `Aec3`; `off` /
/// `headset-only` is the un-cancelled `NoCanceller`; the explicit `nlms` and
/// `aec3` names select real cancellers, aligned to the device delay they were
/// handed.
fn canceller_for(opt_in: Option<&str>, device_delay_frames: usize) -> Box<dyn EchoCanceller> {
    canceller_for_choice(aec_choice(opt_in), device_delay_frames)
}

/// Build a fresh canceller for an already-resolved AecChoice. The pure
/// half canceller_for and the settings toggle's rebuild both construct
/// through here, so the two paths cannot disagree about what a choice
/// means: Nlms aligned to the device delay, Aec3 (the shipped default), or
/// the un-cancelled NoCanceller for the explicit opt-out.
fn canceller_for_choice(choice: AecChoice, device_delay_frames: usize) -> Box<dyn EchoCanceller> {
    match choice {
        AecChoice::Nlms => Box::new(Nlms::new(device_delay_frames, 32)),
        AecChoice::Aec3 => Box::new(Aec3Canceller::new(device_delay_frames)),
        AecChoice::HeadsetOnly => Box::new(NoCanceller),
    }
}

/// The noise suppressor the send path runs: RNNoise by default, pass-through
/// only when the operator opts out with `OPENROOM_NS=off` (or `none`).
///
/// The default is **on**, unlike the canceller above, because the defect this
/// track targets is the microphone's 90–100 % headphone-volume hiss: a sender
/// does not hear it on their own loopback but every listener does, so "leave it
/// off unless asked" would ship the hiss to the room. `off` exists as an A/B
/// control — run the same room with and without the suppressor and compare the
/// listener's recording, without rebuilding.
fn suppressor() -> Box<dyn Suppressor> {
    suppressor_for(std::env::var("OPENROOM_NS").ok().as_deref())
}

/// The pure half of [`suppressor`], so the choice is testable without touching
/// the process environment: `None` (no opt-out) is RNNoise; `"off"`/`"none"` is
/// the pass-through; any other value warns and keeps RNNoise, because a typo in
/// `OPENROOM_NS` must not turn suppression off behind the operator's back.
fn suppressor_for(sel: Option<&str>) -> Box<dyn Suppressor> {
    match sel {
        Some("off") | Some("none") => Box::new(NoSuppressor),
        Some(other) if other != "rnnoise" => {
            tracing::warn!(ns = other, "unknown OPENROOM_NS; using rnnoise");
            Box::new(RnnoiseSuppressor::new())
        }
        Some(_) | None => Box::new(RnnoiseSuppressor::new()),
    }
}

/// Whether echo cancellation is on for this meeting: the environment wins
/// when it is present and non-empty (`OPENROOM_AEC=off`/`headset-only` is off,
/// everything else — `nlms`, `aec3`, and any typo, exactly as
/// [`aec_choice`] reads it — is on), and the persisted settings choice is
/// the answer otherwise. Pure over the two inputs so the precedence is
/// pinned by a test rather than by the process environment.
///
/// Negative control for the primary: deleting the env arm (always returning
/// `file`) makes a `OPENROOM_AEC=off` launch cancel again, which the resolver
/// tests below then fail on.
pub fn resolve_aec_enabled(env: Option<&str>, file: bool) -> bool {
    match env {
        Some(value) if !value.trim().is_empty() => aec_choice(env).cancels_echo(),
        _ => file,
    }
}

/// Whether noise suppression is on for this meeting, with the same
/// precedence as [`resolve_aec_enabled`]. The env reading mirrors
/// [`suppressor_for`] exactly: `off`/`none` is off, and every other present
/// value — `rnnoise`, and any typo — is on, because a typo must not turn
/// suppression off behind the operator's back. A blank value counts as
/// absent and falls through to the persisted choice.
pub fn resolve_ns_enabled(env: Option<&str>, file: bool) -> bool {
    match env {
        Some("off") | Some("none") => false,
        Some(value) if !value.trim().is_empty() => true,
        _ => file,
    }
}

/// Whether OPENROOM_AEC is set (non-blank) right now, i.e. whether the env half
/// of resolve_aec_enabled would seed the startup value. The settings UI
/// uses this to badge the AEC row "set by env at startup": in a meeting the
/// live toggle still wins until the next launch, which re-seeds from env.
pub fn aec_env_override_active() -> bool {
    std::env::var("OPENROOM_AEC")
        .ok()
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
}

/// Whether OPENROOM_NS is set (non-blank) right now (see aec_env_override_active).
pub fn ns_env_override_active() -> bool {
    std::env::var("OPENROOM_NS")
        .ok()
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
}

/// The settings screen's echo-cancellation toggle, as a canceller wrapper.
///
/// The send path has no post-build setter and AEC3 has no reset, so a flip
/// cannot reconfigure the live object: while the shared flag is off this
/// wrapper skips `process` entirely (the inner object, and its filter
/// state, is dropped), and on the false-to-true edge the next `process`
/// builds a fresh canceller for the recorded choice at the last delay the
/// path set. Installed at both build sites (the publisher build and a
/// microphone switch's capture swap), always around the same [`AecChoice`]
/// the environment selected, so the toggle changes only whether
/// cancellation runs, never which canceller it is.
///
/// Negative control: deleting the bypass (always forwarding to the inner)
/// leaves a disabled toggle cancelling, which the wrapper tests fail on.
struct ToggleCanceller {
    inner: Option<Box<dyn EchoCanceller>>,
    choice: AecChoice,
    enabled: Arc<AtomicBool>,
    last_delay: usize,
    rebuild: Arc<dyn Fn(AecChoice, usize) -> Box<dyn EchoCanceller> + Send + Sync>,
}

impl ToggleCanceller {
    fn new(
        inner: Box<dyn EchoCanceller>,
        choice: AecChoice,
        enabled: Arc<AtomicBool>,
        device_delay_frames: usize,
    ) -> Self {
        Self {
            inner: Some(inner),
            choice,
            enabled,
            last_delay: device_delay_frames,
            rebuild: Arc::new(canceller_for_choice),
        }
    }

    /// Test construction with a counting rebuild seam, so a test can prove
    /// the re-enable edge builds fresh without building a real AEC3.
    #[cfg(test)]
    fn for_test(
        inner: Box<dyn EchoCanceller>,
        choice: AecChoice,
        enabled: Arc<AtomicBool>,
        device_delay_frames: usize,
        rebuild: Arc<dyn Fn(AecChoice, usize) -> Box<dyn EchoCanceller> + Send + Sync>,
    ) -> Self {
        Self {
            inner: Some(inner),
            choice,
            enabled,
            last_delay: device_delay_frames,
            rebuild,
        }
    }
}

impl EchoCanceller for ToggleCanceller {
    fn name(&self) -> &'static str {
        if !self.enabled.load(Ordering::Relaxed) {
            return "off";
        }
        match &self.inner {
            Some(inner) => inner.name(),
            None => match self.choice {
                AecChoice::Aec3 => "aec3",
                AecChoice::Nlms => "nlms",
                AecChoice::HeadsetOnly => "headset-only",
            },
        }
    }

    fn delay_frames(&self) -> usize {
        self.inner
            .as_ref()
            .map_or(self.last_delay, |inner| inner.delay_frames())
    }

    fn process(&mut self, mic: &mut [f32], reference: &[f32]) {
        if !self.enabled.load(Ordering::Relaxed) {
            // Bypass: the inner canceller is dropped, not merely skipped, so
            // the re-enable edge below cannot resurrect stale filter state.
            self.inner = None;
            return;
        }
        if self.inner.is_none() {
            self.inner = Some((self.rebuild)(self.choice, self.last_delay));
        }
        if let Some(inner) = &mut self.inner {
            inner.process(mic, reference);
        }
    }

    fn set_delay(&mut self, frames: usize) {
        self.last_delay = frames;
        if let Some(inner) = &mut self.inner {
            inner.set_delay(frames);
        }
    }

    fn estimated_delay_ms(&self) -> Option<f64> {
        if !self.enabled.load(Ordering::Relaxed) {
            return None;
        }
        self.inner
            .as_ref()
            .and_then(|inner| inner.estimated_delay_ms())
    }
}

/// The settings screen's noise-suppression toggle, as a suppressor wrapper:
/// while the shared flag is off, `process` is skipped entirely, and on the
/// false-to-true edge the inner suppressor is reset first, so RNNoise does
/// not resume from the state it carried when it was switched off. The
/// wrapper object itself persists for the meeting (a microphone switch swaps
/// the capture and canceller, and the send path resets this suppressor on
/// that swap — forwarded here), so only the flag crosses threads.
///
/// Negative control: deleting the bypass leaves a disabled toggle still
/// suppressing, which the wrapper tests fail on.
struct ToggleSuppressor {
    inner: Box<dyn Suppressor>,
    enabled: Arc<AtomicBool>,
    was_enabled: bool,
}

impl ToggleSuppressor {
    fn new(inner: Box<dyn Suppressor>, enabled: Arc<AtomicBool>) -> Self {
        let was_enabled = enabled.load(Ordering::Relaxed);
        Self {
            inner,
            enabled,
            was_enabled,
        }
    }
}

impl Suppressor for ToggleSuppressor {
    fn name(&self) -> &'static str {
        if !self.enabled.load(Ordering::Relaxed) {
            return "off";
        }
        self.inner.name()
    }

    fn process(&mut self, frame: &mut [f32]) {
        let on = self.enabled.load(Ordering::Relaxed);
        if on && !self.was_enabled {
            self.inner.reset();
        }
        self.was_enabled = on;
        if on {
            self.inner.process(frame);
        }
    }

    fn reset(&mut self) {
        self.inner.reset();
    }
}

// -- the audio send path, on its own thread -----------------------------------
//
// Step 4 safety. Audio capture, encode and RTP send used to share the media
// loop with the receive pipeline's `step()`, which waits on the socket and
// decodes every video frame that arrived — tens of milliseconds in a busy room.
// That made the microphone's frame age a function of how busy the video was.
// The send path now owns a thread: the loop only hands it the far-end reference
// (for echo cancellation and the delay estimator) and the participant's mute
// choice, and nothing the video, the camera or the UI does can delay a capture
// frame.
//
// The thread *opens* the capture device rather than receiving one: `cpal`'s
// stream is `!Send` on Linux, so the device must be built on the thread that
// reads it. It is also where the RTP session is offered — construction errors
// are handed back to the caller once, before the meeting starts, through the
// rendezvous in `AudioSend::start`, so a failed publisher still fails the
// meeting the way the inline version did.

/// The participant's own mute choice, the only command the loop sends the
/// capture path. (The room's rules the path folds in itself, off the seat's
/// atoms, so a host mute reaches it without a message.)
enum SendCmd {
    SelfMuted(bool),
    /// Reopen the microphone on `sel` without touching the mute policy: the
    /// send thread owns the capture device (cpal streams are `!Send`), so a
    /// device switch is a message to it, not a mutation of the path.
    SwitchMic(DeviceSelection),
    /// Start or stop this client's screen share. A start captures `target`; a
    /// stop ignores it, so the two states share one variant.
    Share {
        on: bool,
        target: CaptureTarget,
    },
    /// The participant toggled "share system audio". The send thread starts or
    /// stops the WASAPI process-loopback capture to match a live share.
    ShareAudio(bool),
    /// Write one reaction on the publisher's reliable data channel.
    Reaction(ReactionKind),
    /// Write one encoded canvas (whiteboard) message on the publisher's data
    /// channel for `kind` (`or-rt` for laser/stroke deltas, `or-rel` for the
    /// rest; the publisher re-derives the channel from the opcode byte).
    Canvas {
        kind: DataChannelKind,
        bytes: Vec<u8>,
    },
    /// Write one already-encoded file control message (offer, withdraw,
    /// pull start, ack, abort, complete) on the reliable data channel. These
    /// are small and rare, so they are written at once - only the bulk chunk
    /// stream needs the pacer.
    FileControl(Vec<u8>),
    /// Queue one already-encoded file chunk for the `or-files` channel. The
    /// send thread's pacer ([`drain_file_queue`]) writes it a few at a time,
    /// staying under [`FILE_CHUNK_BUFFERED_LIMIT`], so a full file queue can
    /// never head-of-line block the audio the same thread carries.
    FileChunk(Vec<u8>),
}

/// Most file chunks one [`FILE_PACE_WINDOW`] writes - a rate, not a per-pass
/// count. The send loop runs every ~1 ms (`SEND_TICK`), so a bare per-pass cap
/// of four would be ~4000 chunks/s and overrun the peer's SCTP receive queue
/// (the live SFU answered "Receive queue full" and then disconnected). Four
/// 32 KiB chunks per 20 ms is 128 KiB per window (~6.25 MiB/s, ~6.55 MB/s):
/// faster than a real link drains, slow enough for the receiver's queue.
const FILE_CHUNKS_PER_PASS: usize = 4;

/// The pacing window: the file stream writes at most
/// [`FILE_CHUNKS_PER_PASS`] chunks per window of this length (a fixed window,
/// not a sliding limiter: a span straddling a boundary can hold two windows).
const FILE_PACE_WINDOW: Duration = Duration::from_millis(20);

/// The file stream's pacing window, used by both drain sites (the media send
/// thread and the data-only publisher loop - each owns its own instance; the
/// two loops are mutually exclusive modes, so one rule is applied twice).
/// `drained` counts the chunks written since `window_start`.
#[derive(Debug, Default)]
struct FilePace {
    window_start: Option<Instant>,
    drained: usize,
}

impl FilePace {
    /// How many chunks may be written now, opening a fresh window when the
    /// current one has elapsed. Pure over `now`, so the window arithmetic is
    /// tested without sleeping.
    fn budget(&mut self, now: Instant) -> usize {
        let expired = match self.window_start {
            Some(start) => now >= start + FILE_PACE_WINDOW,
            None => true,
        };
        if expired {
            self.window_start = Some(now);
            self.drained = 0;
            return FILE_CHUNKS_PER_PASS;
        }
        FILE_CHUNKS_PER_PASS.saturating_sub(self.drained)
    }
}

/// The `or-files` buffered amount at which the pacer stops writing. Half the
/// channel's own high-water ceiling (`FILES_HIGH_WATER_BYTES`, 512 KiB): the
/// pacer stops well before `Sender::write_data` would start refusing, so a
/// chunk is never dropped for backpressure it could have avoided.
const FILE_CHUNK_BUFFERED_LIMIT: usize = 256 * 1024;

/// How many file chunks one pass may write, from the channel's buffered amount
/// and the chunks queued: none once the channel is at
/// [`FILE_CHUNK_BUFFERED_LIMIT`], else at most [`FILE_CHUNKS_PER_PASS`].
///
/// `buffered` is `None` when this session did not offer the files channel (or
/// it is gone). That is not "backed up": an attempt is allowed and
/// `write_data` itself refuses if the channel really is closed - refusing
/// here too would stall a queue that a reopened channel could drain.
fn chunks_to_drain(buffered: Option<usize>, queued: usize) -> usize {
    match buffered {
        Some(buffered) if buffered >= FILE_CHUNK_BUFFERED_LIMIT => 0,
        _ => queued.min(FILE_CHUNKS_PER_PASS),
    }
}

/// The far-end reference the loop hands the send thread: a block the speaker
/// played, at the mix format. A copy, because the mix block is a borrow into the
/// pipeline's scratch and the thread may read it long after the loop has moved
/// on.
struct Reference {
    block: Vec<f32>,
    rate: u32,
    channels: u16,
}

/// What the send thread needs at start-up.
struct SendSetup {
    base: String,
    room: String,
    token: Secret,
    /// The output device's own reported buffer delay, shared with the media
    /// loop: the loop stores the speaker's current value, the send thread adds
    /// it to the capture delay and reports the sum. Shared because the send
    /// thread cannot read the speaker, and the value is only known *after* the
    /// output callbacks have run — not at open.
    output_delay: Arc<AtomicU64>,
    recorder: Option<openroom_client_media::record::Recorder>,
    events: EventSink,
    mic_signals: Arc<openroom_client_media::seat::MicSignals>,
    outbox: openroom_client_media::seat::Outbox,
    /// The keyframe mask shared with the video encoder thread. `Some` offers the
    /// video m-line with two simulcast layers; `None` is an audio-only publisher
    /// (no camera, or `OPENROOM_VIDEO=off`).
    video: Option<Arc<std::sync::atomic::AtomicU64>>,
    /// This client's participant id, for the stop-share body.
    me: String,
    /// The screen half of the offer, when this meeting has a screen source (an
    /// explicit `OPENROOM_SCREEN`, or the real display on a build with the
    /// `screen-wgc` or `screen-portal` feature): the keyframe mask and the
    /// capture factory. `Some` adds a
    /// single-stream `Screen`-tagged m-line beside the camera's.
    screen: Option<ScreenOffer>,
    /// The local Stage's preview slot, shared with the UI. The capture thread
    /// writes the frame it encodes, so a local share has a picture without a
    /// decode round trip through the SFU. Always present; only the screen
    /// runtime writes it.
    preview: PreviewSlot,
    /// The dock's meter slot, created by the handle and shared with the capture
    /// tap the send thread builds: `LevelTap::read` writes the block's level, and
    /// `send_pass` zeroes it whenever the microphone is muted. `0.0` otherwise.
    mic_level: MicLevel,
    /// The microphone the meeting opens on: the lobby's pick, honoured from the
    /// first block. `Default` follows the OS default, re-resolved on every open.
    mic_sel: DeviceSelection,
    /// Whether the meeting starts with its own microphone muted (the lobby's
    /// answer), applied to the room's mic policy before the first block.
    initial_mic_muted: bool,
    /// The settings screen's AEC toggle flag, shared with the UI thread: the
    /// handle owns it and the toggle wrapper reads it per audio frame, so a
    /// flip needs no message to this thread.
    aec_enabled: Arc<AtomicBool>,
    /// The settings screen's NS toggle flag, shared the same way.
    ns_enabled: Arc<AtomicBool>,
    /// The screen encoder's hardware policy, shared with the UI thread: the
    /// screen send loop reads it per frame and recreates its encoder when the
    /// choice changes.
    hw_policy: HwPolicyAtomic,
    /// The publisher leg transport-stats cache, created once by the media
    /// loop and shared into the send thread so stats events can write it
    /// while the loop polls it at 1 Hz (FnF-4).
    transport_stats: Arc<Mutex<TransportStats>>,
    /// The shared data-channel readiness (see [`ChannelReadyState`]),
    /// created by the media loop and reported by the send thread (the
    /// subscriber leg has no data channels).
    channel_ready: ChannelReadyState,
}

/// How many played blocks may wait for the send thread. Eight is 160 ms at the
/// usual 20 ms block: far beyond the thread's few-millisecond lag, and a hard
/// ceiling so a stuck device cannot grow the queue. A dropped reference costs a
/// frame of cancellation, never the meeting.
const REFERENCE_QUEUE_CAP: usize = 8;

/// The send thread's longest sleep between passes: the least `Sender::pump`
/// accepts, so the loop is back well inside one 20 ms frame boundary.
const SEND_TICK: Duration = Duration::from_millis(1);

/// The data-only send loop's tick: it has no capture to pace, so it only has
/// to keep the socket alive (ICE consent and DTLS retransmits run on the order
/// of seconds) and answer commands. 20 ms keeps a reaction's write prompt while
/// waking the thread fifty times less often than the audio loop.
const DATA_ONLY_TICK: Duration = Duration::from_millis(20);

/// Video access units one audio pass may write.
///
/// The pass exists to keep the microphone's cadence, and every `write_video` on
/// this thread costs a full `rtc.poll_output()` flush (`Sender::write_video`
/// flushes per packet because str0m refuses a second write before a poll). An
/// IDR arrives as a burst that fills `VIDEO_QUEUE_CAP`, so draining the whole
/// backlog in one pass makes that pass long enough for the real-time capture
/// device to refill its ring behind it: `capture_queue_ms_max` climbs and the
/// oldest sample sits longer before the wire (`frame_age_ms_max`), which is
/// exactly the bunching the receiver's jitter buffer conceals as crackle. A
/// pass runs about once a millisecond and the encoder produces at most two
/// access units per 33 ms frame, so two per pass drains any backlog many times
/// faster than it can form while keeping every pass short. Whatever is left
/// waits for the next pass, a millisecond away.
const VIDEO_AUS_PER_PASS: usize = 2;

/// The encoded-video receiver retained by the media loop, outside any one
/// publisher generation.
///
/// The receiver itself is single-consumer (try_recv takes &self), so the
/// exclusion is the mutex plus join-before-attach ordering: successive send
/// workers clone this slot, and the previous worker is joined before the next
/// is spawned, so exactly one consumer drains at a time and the receiver
/// survives every publisher stop/start (see the drain_video_slot helper).
type VideoRxSlot = Arc<Mutex<Option<Receiver<VideoPacket>>>>;

/// A handle to the send thread.
struct AudioSend {
    /// Dropping these is the stop signal: the thread's `recv_timeout` returns
    /// `Disconnected` and it closes the device on its way out.
    commands: Option<Sender<SendCmd>>,
    reference: Option<mpsc::SyncSender<Reference>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl AudioSend {
    /// Start the send thread for `mode`, waiting until it has opened the device
    /// and finished its offer so a failure is the caller's to report, exactly as
    /// when the path was built inline.
    fn start(mode: Publish, setup: SendSetup, videos: Option<VideoRxSlot>) -> Result<Self, String> {
        let (command_tx, command_rx) = mpsc::channel::<SendCmd>();
        let (reference_tx, reference_rx) = mpsc::sync_channel::<Reference>(REFERENCE_QUEUE_CAP);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        // A data-only publisher has no capture to cancel, so it runs its own
        // lighter loop and its handle carries no reference channel.
        let data_only = matches!(mode, Publish::DataOnly);
        // Same stack reason as the media thread: this thread pumps the
        // publisher's str0m session, which receives the file chunks (and every
        // other data-channel message) for this client. See
        // [`SESSION_THREAD_STACK_BYTES`].
        let worker = thread::Builder::new()
            .name("zr-audio-send".into())
            .stack_size(SESSION_THREAD_STACK_BYTES)
            .spawn(move || {
                if data_only {
                    data_only_worker(setup, command_rx, ready_tx);
                } else {
                    send_worker(mode, setup, command_rx, reference_rx, videos, ready_tx);
                }
            })
            .map_err(|e| format!("cannot start the audio send thread: {e}"))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                commands: Some(command_tx),
                reference: (!data_only).then_some(reference_tx),
                worker: Some(worker),
            }),
            Ok(Err(e)) => {
                let _ = worker.join();
                Err(e)
            }
            Err(_) => {
                let _ = worker.join();
                Err("the audio send thread closed before it was ready".to_string())
            }
        }
    }

    fn self_muted(&self, muted: bool) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(SendCmd::SelfMuted(muted));
        }
    }

    /// Ask the send thread to start or stop the screen share, capturing
    /// `target` when it starts. The thread owns the claim, the capture and the
    /// frames, so the request is a message, not a call: the UI never waits on a
    /// display opening or a 409.
    fn set_screen(&self, on: bool, target: CaptureTarget) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(SendCmd::Share { on, target });
        }
    }

    /// Ask the send thread to share (or stop sharing) system audio. A message,
    /// not a call: the capture is opened on that thread, which owns the path.
    fn set_share_audio(&self, on: bool) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(SendCmd::ShareAudio(on));
        }
    }

    /// Ask the send thread to write one reaction on its reliable channel.
    fn send_reaction(&self, kind: ReactionKind) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(SendCmd::Reaction(kind));
        }
    }

    /// Ask the send thread to write one encoded canvas message on its data
    /// channel. The bytes are the proto canvas encoding; `kind` is the
    /// channel the caller selected (realtime for laser/stroke deltas,
    /// reliable for everything else).
    fn send_canvas(&self, kind: DataChannelKind, bytes: Vec<u8>) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(SendCmd::Canvas { kind, bytes });
        }
    }

    /// Ask the send thread to reopen the microphone on `sel`. The device is
    /// built on that thread (cpal streams are `!Send`), and the message carries
    /// only the choice, so a device that is slow to open never blocks the loop.
    fn switch_mic(&self, sel: DeviceSelection) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(SendCmd::SwitchMic(sel));
        }
    }

    /// Ask the send thread to write one encoded file control message on the
    /// reliable channel (offer, withdraw, pull start, ack, abort, complete).
    fn send_file_control(&self, bytes: Vec<u8>) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(SendCmd::FileControl(bytes));
        }
    }

    /// Ask the send thread to queue one encoded file chunk for the paced
    /// `or-files` stream (see [`SendCmd::FileChunk`]).
    fn send_file_chunk(&self, bytes: Vec<u8>) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(SendCmd::FileChunk(bytes));
        }
    }

    /// Whether the worker is still running. It ends itself when the RTP session
    /// does, so a `false` is the loop's cue to forget the handle: nothing more
    /// is being sent, and the dock must not keep offering a microphone.
    fn is_alive(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| !w.is_finished())
    }

    fn reference(&self, block: &[f32], rate: u32, channels: u16) {
        if let Some(tx) = &self.reference {
            // Drop the newest block rather than grow: the queue is a lag
            // allowance, not a buffer to hold audio in.
            let _ = tx.try_send(Reference {
                block: block.to_vec(),
                rate,
                channels,
            });
        }
    }

    /// Stop the thread and wait for it to close the device.
    fn stop(&mut self) {
        self.commands.take();
        self.reference.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for AudioSend {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Only a *change* of the room's mic rules is folded in, so an allow-mode
/// self-unmute is not undone by the seat's still-stale `host_muted`; this holds
/// what has been applied so far, across passes.
struct SendState {
    applied_mode: Option<MicMode>,
    applied_host_muted: Option<bool>,
    last_log: Instant,
    /// The microphone pick in force. The send thread keeps it so a device the
    /// backend reports gone reopens the same (or the OS default) without a
    /// round-trip to the UI; the UI's own record is for the modal's tick.
    mic_sel: DeviceSelection,
    /// The pick a loss reopen was last attempted for, so an unmixable reopen is
    /// not retried every tick (see [`reopen_now`]).
    reopen_for: Option<DeviceSelection>,
    /// Whether the participant wants system audio shared ("share system
    /// audio"). The capture runs only while this is true AND a share is live
    /// AND the room has not host-muted us.
    share_audio: bool,
    /// The WASAPI process-loopback capture, owned by the send thread. On a host
    /// with no backend it is inert and `start` returns an error the UI reports.
    loopback: Loopback,
    /// The last system-audio reply sent, so a steady state emits no events.
    loopback_reported: Option<ShareAudioReply>,
    /// The last computed `want`, so the capture opens once per rising edge
    /// rather than being re-attempted every pass.
    loopback_want: bool,
    /// A start failure's sentence, kept until the next rising edge clears it.
    loopback_error: Option<String>,
    /// When the capture was last asked to stop (the falling edge), or `None`
    /// while it is wanted or already stopped. The mix gain only advances while
    /// frames are pumped, so this wall-clock start is what stops a capture whose
    /// send path has gone quiet; see [`loopback_stop_due`].
    loopback_stop_since: Option<Instant>,
    /// The settings screen's AEC toggle flag, carried here so a microphone
    /// switch's fresh canceller is wrapped with the same flag the publisher
    /// build used. The send worker replaces the enabled default with the
    /// handle's shared flag; tests that never set it run with AEC on.
    aec_enabled: Arc<AtomicBool>,
    /// The shared data-channel readiness this thread reports opens/closes
    /// into (see [`ChannelReadyState`]); seeded from the publisher setup, and
    /// the media loop only emits the snapshot (the subscriber leg has no data
    /// channels).
    channel_ready: ChannelReadyState,
    /// Encoded file chunks waiting for the `or-files` channel, drained by the
    /// pacer a few per pass ([`drain_file_queue`]). Bounded in practice by the
    /// receiver's credit window (at most a handful of 32 KiB chunks), so no
    /// cap of its own is needed - the sender never queues more than the
    /// receiver has granted.
    file_queue: VecDeque<Vec<u8>>,
    /// The file stream's rate window ([`FilePace`]): the per-pass drain is
    /// capped by time, not just by count, because this loop runs every 1 ms.
    file_pace: FilePace,
}

impl SendState {
    fn new() -> Self {
        Self {
            applied_mode: None,
            applied_host_muted: None,
            last_log: Instant::now(),
            mic_sel: DeviceSelection::Default,
            reopen_for: None,
            share_audio: false,
            loopback: Loopback::new(),
            loopback_reported: None,
            loopback_want: false,
            loopback_error: None,
            loopback_stop_since: None,
            aec_enabled: Arc::new(AtomicBool::new(true)),
            channel_ready: Arc::new(Mutex::new([false; 3])),
            file_queue: VecDeque::new(),
            file_pace: FilePace::default(),
        }
    }
}

/// What one pass of the send loop did.
enum SendStep {
    /// Carry on.
    Continue,
    /// A minute of audio has passed: the caller writes its send-path line.
    Log,
    /// The command channel closed — the meeting ended and the handle dropped.
    Closed,
    /// The RTP session ended.
    Session,
}

/// The transport half of a pass: write a packet, then advance the socket for the
/// wait and say whether the session is still up.
///
/// One trait rather than two closures so the sink and the socket cannot be two
/// views of the same object: passing `&mut sender` as the sink and again as a
/// `serve` closure would be two mutable borrows of one RTP session.
trait SendSession: PacketSink {
    fn serve(&mut self, wait: Duration) -> bool;
    /// Write one reaction on the reliable data channel. Test sinks have no
    /// session and refuse (the default); the publisher writes for real.
    fn send_reaction(&mut self, _kind: ReactionKind) -> bool {
        false
    }
    /// Write one encoded canvas message on `kind`'s data channel. Test sinks
    /// have no session and refuse (the default); the publisher writes.
    fn send_canvas(&mut self, _kind: DataChannelKind, _bytes: &[u8]) -> bool {
        false
    }
    /// Write one encoded file control message on the reliable data channel.
    /// Test sinks have no session and refuse (the default); the publisher
    /// writes.
    fn send_file_control(&mut self, _bytes: &[u8]) -> bool {
        false
    }
    /// Write one encoded file chunk on the files data channel. Test sinks
    /// have no session and refuse (the default); the publisher writes.
    fn send_file_chunk(&mut self, _bytes: &[u8]) -> bool {
        false
    }
    /// Bytes queued on the files channel and not yet on the wire, or `None`
    /// when this session did not offer it. The pacer reads this before every
    /// chunk (test sinks report nothing to pace).
    fn buffered_files(&mut self) -> Option<usize> {
        None
    }
    /// Data-channel happenings since the last drain. Empty for test sinks.
    fn drain_channel_events(&mut self) -> Vec<ChannelEvent> {
        Vec::new()
    }
    /// Whether ICE/DTLS is up. The send path uses it to keep the pre-connect
    /// startup burst out of the runtime capture-backlog peak.
    fn connected(&self) -> bool;
}

impl SendSession for AudioSender {
    fn serve(&mut self, wait: Duration) -> bool {
        // A publisher still has to read its socket: ICE consent, DTLS and RTCP
        // feedback arrive there, and a sender that never reads it never
        // completes the handshake. The wait is one millisecond — the least
        // `pump` accepts — because the capture cadence wants the loop back.
        self.pump(wait).alive
    }

    fn connected(&self) -> bool {
        self.is_connected()
    }

    fn send_reaction(&mut self, kind: ReactionKind) -> bool {
        AudioSender::send_reaction(self, kind)
    }

    fn send_canvas(&mut self, kind: DataChannelKind, bytes: &[u8]) -> bool {
        AudioSender::send_canvas(self, kind, bytes)
    }

    fn send_file_control(&mut self, bytes: &[u8]) -> bool {
        self.write_data(DataChannelKind::Reliable, bytes)
    }

    fn send_file_chunk(&mut self, bytes: &[u8]) -> bool {
        self.write_data(DataChannelKind::Files, bytes)
    }

    fn buffered_files(&mut self) -> Option<usize> {
        self.buffered_amount(DataChannelKind::Files)
    }

    fn drain_channel_events(&mut self) -> Vec<ChannelEvent> {
        self.take_channel_events()
    }
}

/// The anti-head-of-line pacer: write queued file chunks while the files
/// channel has room, at most the pace's budget for `now` ([`FilePace`]) and
/// never past [`FILE_CHUNK_BUFFERED_LIMIT`]. Returns how many chunks were
/// written.
///
/// The buffered amount is re-read before every chunk, because writing is what
/// fills it: a burst that starts under the limit can reach it mid-pass and the
/// next chunk must then wait for the wire to drain. A refused write puts the
/// chunk back at the front and ends the call - the channel is closed or over
/// its own high-water, and retrying next pass is cheaper than dropping data;
/// a refusal spends no budget. Only written chunks advance the pace, so two
/// calls inside one window can never exceed [`FILE_CHUNKS_PER_PASS`] together.
fn drain_file_queue<Se: SendSession + ?Sized>(
    queue: &mut VecDeque<Vec<u8>>,
    pace: &mut FilePace,
    now: Instant,
    session: &mut Se,
) -> usize {
    let budget = pace.budget(now);
    let mut written = 0;
    while written < budget {
        if chunks_to_drain(session.buffered_files(), queue.len()) == 0 {
            break;
        }
        let Some(payload) = queue.pop_front() else {
            break;
        };
        if session.send_file_chunk(&payload) {
            written += 1;
            pace.drained += 1;
        } else {
            queue.push_front(payload);
            break;
        }
    }
    written
}

/// Drain up to one pass's bound of encoded video access units from the slot
/// into the session, returning how many were handed to it.
///
/// This borrow-drain is the rebind mechanism: the receiver stays in the
/// media-loop slot for the whole meeting and each send generation locks it
/// only around this bounded drain, so stopping a publisher releases only its
/// slot clone and the receiver — with the encoder's sender still connected —
/// survives for the next generation. The lock is taken here and nowhere else,
/// never across the pass's receive wait, and a poisoned lock is recovered the
/// way the preview slot's is (retire_camera_preview in video.rs): the slot's
/// contents are still the receiver, so they stay usable rather than stranding
/// the camera for the rest of the meeting. Reverting this helper to take()
/// single-owner semantics (as_ref borrow below becomes a take) is the FnF-3
/// negative-proof toggle: a second consumer then goes silent.
fn drain_video_slot<S: PacketSink + ?Sized>(slot: &VideoRxSlot, session: &mut S) -> u64 {
    let held = match slot.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let Some(rx) = held.as_ref() else {
        return 0;
    };
    let mut written = 0;
    for _ in 0..VIDEO_AUS_PER_PASS {
        match rx.try_recv() {
            Ok(packet) => {
                let _ = session.write_video(&packet);
                written += 1;
            }
            Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => break,
        }
    }
    written
}

/// The send thread's cadence, one pass: take commands and the far-end
/// reference, fold in the room's microphone rules, emit whatever the capture
/// clock has produced, and give the session its slice.
///
/// Split out of the thread so the isolation test drives this exact loop with a
/// counter sink and no RTP session: "a hung camera pull cannot stall or drop an
/// audio frame" is a claim about this loop, so the test runs this loop.
///
/// `tell` reports the participant's own mute choice to the room. It is the only
/// thing here that touches anything outside the capture path and the session,
/// and neither is allowed to be a blocking video or camera call.
#[allow(clippy::too_many_arguments)]
fn send_pass<Se, T>(
    path: &mut SendPath,
    session: &mut Se,
    commands: &Receiver<SendCmd>,
    references: &Receiver<Reference>,
    videos: Option<&VideoRxSlot>,
    mut screen: Option<&mut ScreenRuntime<HttpFloor>>,
    output_delay: &AtomicU64,
    mic_signals: &openroom_client_media::seat::MicSignals,
    report_mic: bool,
    mic_level: &MicLevel,
    events: &EventSink,
    tell: &mut T,
    state: &mut SendState,
) -> SendStep
where
    Se: SendSession + ?Sized,
    T: FnMut(bool),
{
    // Every wait in this loop is one `SEND_TICK` (1 ms). Windows' default timer
    // tick is 15.6 ms, so without this a 1 ms timeout slips a full tick; `ensure`
    // raises the process resolution once. Idempotent and a no-op off Windows.
    // This narrows the loop's period; it is not by itself enough to hold the
    // `a_hung_camera_pull` max-gap bound (see `crate::win_timer`).
    crate::win_timer::ensure();

    // Commands are the wake-up; the timeout keeps the capture cadence even when
    // there are none.
    match commands.recv_timeout(SEND_TICK) {
        Ok(SendCmd::SelfMuted(muted)) => set_self_mic(path, tell, events, muted),
        Ok(SendCmd::SwitchMic(sel)) => {
            // Commit the selection the swap actually landed on, not the one the
            // UI asked for: a fallback must not be recorded as the requested
            // device (see `switch_mic`).
            if let Some(effective) = switch_mic(
                path,
                &sel,
                &state.mic_sel,
                output_delay,
                mic_level,
                &state.aec_enabled,
                events,
                false,
            ) {
                state.mic_sel = effective;
            }
        }
        Ok(SendCmd::Share { on, target }) => apply_share(screen.as_deref_mut(), on, target, events),
        Ok(SendCmd::ShareAudio(on)) => state.share_audio = on,
        Ok(SendCmd::Reaction(kind)) => {
            let _ = session.send_reaction(kind);
        }
        Ok(SendCmd::Canvas { kind, bytes }) => {
            let _ = session.send_canvas(kind, &bytes);
        }
        Ok(SendCmd::FileControl(bytes)) => {
            let _ = session.send_file_control(&bytes);
        }
        Ok(SendCmd::FileChunk(bytes)) => state.file_queue.push_back(bytes),
        Err(mpsc::RecvTimeoutError::Timeout) => {}
        Err(mpsc::RecvTimeoutError::Disconnected) => return SendStep::Closed,
    }
    // Drain whatever else arrived without waiting again.
    while let Ok(command) = commands.try_recv() {
        match command {
            SendCmd::SelfMuted(muted) => set_self_mic(path, tell, events, muted),
            SendCmd::SwitchMic(sel) => {
                if let Some(effective) = switch_mic(
                    path,
                    &sel,
                    &state.mic_sel,
                    output_delay,
                    mic_level,
                    &state.aec_enabled,
                    events,
                    false,
                ) {
                    state.mic_sel = effective;
                }
            }
            SendCmd::Share { on, target } => apply_share(screen.as_deref_mut(), on, target, events),
            SendCmd::ShareAudio(on) => state.share_audio = on,
            SendCmd::Reaction(kind) => {
                let _ = session.send_reaction(kind);
            }
            SendCmd::Canvas { kind, bytes } => {
                let _ = session.send_canvas(kind, &bytes);
            }
            SendCmd::FileControl(bytes) => {
                let _ = session.send_file_control(&bytes);
            }
            SendCmd::FileChunk(bytes) => state.file_queue.push_back(bytes),
        }
    }
    // A device the backend reported gone (an unplug, or its route moved) must
    // not be drained forever: reopen the current pick — which falls back to the
    // OS default — and tell the UI. A reopen that lands on the pick keeps it,
    // so a replug rebinds it; one that falls back commits the default it opened
    // on instead. The attempt is latched (see [`reopen_now`]): a reopen the
    // send path rejects leaves the old, still-lost handle in place, so an
    // unguarded poll would reopen and warn every tick. The latch clears once the
    // device stops reporting itself lost — a replug, or the silence fallback
    // coming up.
    let lost = path.capture_lost();
    if reopen_now(lost, state.reopen_for.as_ref(), &state.mic_sel) {
        if let Some(effective) = switch_mic(
            path,
            &state.mic_sel,
            &state.mic_sel,
            output_delay,
            mic_level,
            &state.aec_enabled,
            events,
            true,
        ) {
            state.mic_sel = effective;
        }
        state.reopen_for = Some(state.mic_sel.clone());
    } else if !lost {
        state.reopen_for = None;
    }
    // Fold in every played block waiting, oldest first, so the reference reaches
    // the canceller in the order the speaker played it.
    while let Ok(reference) = references.try_recv() {
        path.push_playback(&reference.block, reference.rate, reference.channels);
    }

    let mode_now = mic_signals.mode();
    let host_muted = mic_signals.host_muted();
    let mode_changed = mode_now.is_some() && mode_now != state.applied_mode;
    if (mode_changed || Some(host_muted) != state.applied_host_muted)
        && let Some(m) = mode_now.or(state.applied_mode)
    {
        path.mic_mut().on_joined(m);
        path.mic_mut().on_host_mute(host_muted, m);
        state.applied_mode = Some(m);
        state.applied_host_muted = Some(host_muted);
        // Report the room's microphone rule change to the dock so its control
        // follows the policy; only a publisher that carries a microphone reports
        // one (the data-only publisher has no audio m-line).
        if report_mic {
            events.send(Event::Mic(mic_reply(path)));
        }
    }

    // The device layer's own delay, read *live*: the capture callback's gap
    // (reported by the backend on every block) plus the speaker's buffer, which
    // the media loop publishes as it pumps. At open neither stream has run a
    // callback, so a one-shot read there logged `aec_dev_delay_ms=0.0` beside a
    // non-zero `dev_delay_ms`; this is the refresh that keeps them equal.
    path.set_device_delay(frames_for_us(
        path.capture_delay_us_avg() + output_delay.load(Ordering::Relaxed),
    ));
    // Which capture-backlog peak is live: the connected-only one, so a
    // pre-connect startup burst that saturates the ring cannot mask a runtime
    // spike in the once-a-minute line.
    path.set_connected(session.connected());

    // System audio: start or stop the WASAPI loopback capture to match a live
    // share that opted in, then let the path mix it. `want` folds in the room's
    // host mute, so a strict mute silences the share too.
    let sharing = screen
        .as_deref()
        .is_some_and(|runtime| runtime.is_sharing());
    let want_loopback = sharing && state.share_audio && Loopback::supported() && !host_muted;
    service_loopback(
        path,
        &mut state.loopback,
        want_loopback,
        &mut state.loopback_want,
        &mut state.loopback_error,
        events,
        &mut state.loopback_reported,
        &mut state.loopback_stop_since,
    );

    path.pump(session);
    // A muted microphone is silent to the room whatever the voice level is, and
    // the dock's meter must agree: publish `0.0` on every pass the capture is not
    // sending (a self-mute, or a host mute), on top of whatever the capture tap
    // wrote. A tick that lands mid-pass, between the tap's write and this one,
    // must not show that loud block either; the dock's own `sending` gate
    // (`app::dock_mic_level`) refuses it, so the meter never flickers on a mute.
    // The device is still read - AEC3 keeps its state across the mute - it simply
    // is not heard.
    if !path.mic().sending() {
        store_mic_level(mic_level, 0.0);
    }
    // Video is written *after* the microphone's frame for this pass, so the
    // audio packet is already on the wire before any encoder backlog is
    // touched. Draining is bounded so a video burst cannot lengthen the pass
    // and starve the capture device (see `VIDEO_AUS_PER_PASS`): the queue is
    // bounded and read with `try_recv`, so neither a full queue nor a burst
    // costs an audio frame.
    if let Some(videos) = videos {
        let _ = drain_video_slot(videos, session);
    }
    // The screen share is drained after the camera for the same reason, and
    // bounded the same way: a share must not lengthen the pass past an audio
    // frame. `drain` also ends the share (and gives the floor back) when the
    // capture died, so the loss is visible on the pass that sees it.
    if let Some(runtime) = screen {
        let mut notify = |notice: ShareNotice| report_screen(&notice, events);
        // A claim answered since the last tick is opened here; both calls
        // only look at what already arrived, so neither waits.
        runtime.poll(&mut notify);
        runtime.drain(&mut *session, &mut notify);
    }
    // Data-channel happenings the pump raised (opens, closes, reaction
    // broadcasts on the publisher leg) go to the UI now, merged into the
    // shared readiness snapshot.
    let happenings = session.drain_channel_events();
    if !happenings.is_empty() {
        forward_channel_events(events, &state.channel_ready, happenings);
    }
    // The file chunk pacer runs last: bulk file data is the least urgent
    // traffic on this thread, and the bounded drain keeps the pass short.
    // The pace is the rate cap - this loop runs every 1 ms, so four chunks per
    // call would be thousands per second and overrun the peer's receive queue.
    // `serve` below is what puts the written chunks on the wire.
    let _ = drain_file_queue(
        &mut state.file_queue,
        &mut state.file_pace,
        Instant::now(),
        session,
    );
    if !session.serve(SEND_TICK) {
        return SendStep::Session;
    }

    if state.last_log.elapsed() >= AUDIO_LOG_EVERY {
        state.last_log = Instant::now();
        return SendStep::Log;
    }
    SendStep::Continue
}

/// The send thread: build the path and its session, then pump capture and send
/// on a cadence that only the capture clock sets.
fn send_worker(
    mode: Publish,
    setup: SendSetup,
    commands: Receiver<SendCmd>,
    references: Receiver<Reference>,
    videos: Option<VideoRxSlot>,
    ready: mpsc::SyncSender<Result<(), String>>,
) {
    // Register this thread in MMCSS's "Pro Audio" class for the loop's life — the
    // same class the capture callback runs in. Without it the loop is an
    // ordinary-priority thread competing with the tile render and the H.264
    // encode on the same cores, loses whole capture periods, overruns the 170 ms
    // device ring and puts the audio out in bursts. See `crate::win_timer`.
    let pro_audio = crate::win_timer::enter_pro_audio();
    // One line per meeting, so a report reads whether *this* thread got the class
    // (true on a normal Windows session; false off Windows or if MMCSS refused)
    // rather than inferring it from the capture callback's own grant.
    tracing::info!(mmcss_pro_audio = pro_audio.is_some(), "send loop priority");
    let _pro_audio = pro_audio;
    let SendSetup {
        base,
        room,
        token,
        output_delay,
        recorder,
        events,
        mic_signals,
        outbox,
        video,
        me,
        screen,
        preview,
        mic_level,
        mic_sel,
        initial_mic_muted,
        aec_enabled,
        ns_enabled,
        hw_policy,
        transport_stats,
        channel_ready,
    } = setup;

    let BuiltPublisher {
        mut path,
        mut sender,
        mut screen,
        mic_selection: mic_seed,
    } = match build_publisher(
        &mode,
        &base,
        &room,
        &token,
        &output_delay,
        recorder,
        video.as_ref(),
        &me,
        screen,
        preview,
        &mic_level,
        &mic_sel,
        initial_mic_muted,
        &aec_enabled,
        &ns_enabled,
        &hw_policy,
        &events,
        &transport_stats,
    ) {
        Ok(built) => built,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };

    // The first microphone reply, once the room's rules are known, so the dock
    // shows a control that matches the policy from its first tick. A publisher
    // that carries no microphone reports none; the data-only publisher is the
    // one such leg.
    if reports_mic(&mode, mic_signals.mode().is_some()) {
        events.send(Event::Mic(mic_reply(&path)));
    }
    if ready.send(Ok(())).is_err() {
        return;
    }

    let mut state = SendState::new();
    state.channel_ready = channel_ready;
    // The handle's shared AEC flag: a microphone switch's fresh canceller is
    // wrapped with this same flag (see switch_mic), so the UI toggle governs
    // every canceller this thread installs.
    state.aec_enabled = Arc::clone(&aec_enabled);
    // The selection the microphone actually opened on — the lobby's pick, or the
    // system default it fell back to — so a loss reopens what is in force rather
    // than a pick that never opened.
    state.mic_sel = mic_seed;
    let mut tell = |muted: bool| outbox.set_mic_muted(muted);

    loop {
        let step = send_pass(
            &mut path,
            &mut sender,
            &commands,
            &references,
            videos.as_ref(),
            screen.as_mut(),
            &output_delay,
            &mic_signals,
            mode.carries_microphone(),
            &mic_level,
            &events,
            &mut tell,
            &mut state,
        );
        match step {
            SendStep::Continue => {}
            SendStep::Log => log_send(&path, &sender, &output_delay),
            SendStep::Closed => break,
            SendStep::Session => {
                tracing::warn!("the audio publisher's session ended; nothing more is sent");
                break;
            }
        }
    }

    // A share still up when the meeting ends gives the presenter slot back:
    // dropping the runtime alone would close the capture but leave the room
    // believing this participant is presenting.
    if let Some(runtime) = screen.as_mut() {
        runtime.stop(&mut |_| {});
    }

    // One last line at shutdown: the periodic line is once a minute, so a short
    // call would otherwise log no audio-path counters at all. Reached on a clean
    // stop and on a dead session alike, and `AudioSend`'s own drop joins this
    // thread, so the line is on disk before the meeting's teardown returns.
    log_send(&path, &sender, &output_delay);
}

/// The commands a data-only publisher can act on: a reaction and a canvas
/// message on the reliable channel, a file control written at once, and a
/// file chunk queued for the pacer. Everything else needs a capture path it
/// does not have (mute, microphone switch, screen, share audio), so it is
/// ignored - the dock offers none of those controls over a publisher with no
/// media.
fn handle_data_only_command(
    command: SendCmd,
    sender: &mut AudioSender,
    file_queue: &mut VecDeque<Vec<u8>>,
) {
    match command {
        SendCmd::Reaction(kind) => {
            let _ = sender.send_reaction(kind);
        }
        SendCmd::Canvas { kind, bytes } => {
            let _ = sender.send_canvas(kind, &bytes);
        }
        SendCmd::FileControl(bytes) => {
            let _ = sender.write_data(DataChannelKind::Reliable, &bytes);
        }
        SendCmd::FileChunk(bytes) => file_queue.push_back(bytes),
        _ => {}
    }
}

/// The send thread of a data-only publisher: no capture, no media m-line.
///
/// A meeting always carries a publisher leg so the room's data channels exist
/// (the subscriber offers none; reactions and the rest of the reliable traffic
/// ride this one). With nothing to send, this offers only the application
/// m-line (`AudioSender::connect_data_only`) and pumps it: reaction commands
/// are written here, and the channel happenings are forwarded to the UI exactly
/// as the media send loop forwards them.
fn data_only_worker(
    setup: SendSetup,
    commands: Receiver<SendCmd>,
    ready: mpsc::SyncSender<Result<(), String>>,
) {
    let SendSetup {
        base,
        room,
        token,
        events,
        transport_stats,
        channel_ready,
        ..
    } = setup;
    let signaller = Http {
        api: match TcpTransport::parse(&base) {
            Ok(transport) => Api::new(transport),
            Err(e) => {
                let _ = ready.send(Err(e.to_string()));
                return;
            }
        },
        room,
        token,
        server: route(&base),
        kind: OfferKind::Pub,
    };
    let mut sender = match AudioSender::connect_data_only(&signaller) {
        Ok(sender) => sender,
        Err(e) => {
            let _ = ready.send(Err(e.to_string()));
            return;
        }
    };
    sender.set_transport_stats_handle(transport_stats);
    if ready.send(Ok(())).is_err() {
        return;
    }
    let mut file_queue: VecDeque<Vec<u8>> = VecDeque::new();
    let mut file_pace = FilePace::default();
    loop {
        match commands.recv_timeout(DATA_ONLY_TICK) {
            Ok(command) => handle_data_only_command(command, &mut sender, &mut file_queue),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        while let Ok(command) = commands.try_recv() {
            handle_data_only_command(command, &mut sender, &mut file_queue);
        }
        let happenings = sender.take_channel_events();
        if !happenings.is_empty() {
            forward_channel_events(&events, &channel_ready, happenings);
        }
        // The pacer here runs once per 20 ms tick with its own window, applying
        // the same rate rule as the media send loop's: a burst of commands
        // could otherwise drain the whole queue in one tick, and the window is
        // what keeps each drain site to the documented rate.
        let _ = drain_file_queue(&mut file_queue, &mut file_pace, Instant::now(), &mut sender);
        if !sender.pump(DATA_ONLY_TICK).alive {
            break;
        }
    }
}

/// Turn a share notice into the dock's state. One place, so the started,
/// stopped, closed-window and failed arms cannot disagree about what `control`
/// means, and only the closed-window arm sets `target_closed`.
fn report_screen(notice: &ShareNotice, events: &EventSink) {
    let reply = match notice {
        ShareNotice::Started => ScreenReply {
            sharing: true,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        },
        ShareNotice::Stopped => ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        },
        // A live window share whose window closed: not the user's stop and not
        // an error, so it is reported as its own end and the dock names it.
        ShareNotice::TargetClosed => ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: true,
            tab_paused: false,
            tab_closed: false,
        },
        // A tab share switched away from its tab: still sharing, but paused,
        // so the dock offers Return to shared tab instead of live frames.
        ShareNotice::TabPaused => ScreenReply {
            sharing: true,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: true,
            tab_closed: false,
        },
        ShareNotice::TabResumed => ScreenReply {
            sharing: true,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        },
        ShareNotice::TabClosed => ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: None,
            target_closed: false,
            tab_paused: false,
            tab_closed: true,
        },
        ShareNotice::Failed(reason) => ScreenReply {
            sharing: false,
            claiming: false,
            control: true,
            error: Some(reason.clone()),
            target_closed: false,
            tab_paused: false,
            tab_closed: false,
        },
    };
    events.send(Event::Screen(reply));
}

/// How long a stopped system-audio capture is given to fade out before it is
/// stopped regardless.
///
/// The mix gain only advances while frames are pumped (`LoopbackMix::mix_into`
/// runs from the send path's per-frame `pump`), so a send path that stops
/// producing frames — a dead microphone whose reopen also fails — would never
/// drain the fade and could keep capturing this machine's speaker output for the
/// rest of the meeting. 250 ms is comfortably past the fade, so the graceful
/// drain is the common path and this is only the escape.
const LOOPBACK_FADE_BOUND: Duration = Duration::from_millis(250);

/// Whether a capture that has been asked to stop should be torn down now.
///
/// True once the mix has faded to silence, or once the wall-clock bound since
/// the falling edge has passed — the escape for a send path that is no longer
/// pumped and so can never advance the gain. A capture that is not running, or
/// one whose stop began no time ago, is left alone. Pure, so both the fade and
/// the bound are testable without a device or a send path.
fn loopback_stop_due(running: bool, gain: f32, stop_since: Option<Instant>, now: Instant) -> bool {
    if !running {
        return false;
    }
    if gain <= 0.0 {
        return true;
    }
    stop_since.is_some_and(|t| now.saturating_duration_since(t) >= LOOPBACK_FADE_BOUND)
}

/// Start, stop and report the system-audio capture for the send thread.
///
/// `want` is `true` only while a share is live, the participant opted in, the
/// platform can capture, and the room has not host-muted us. The capture is
/// opened once per rising edge (a failed open is reported, not retried in a
/// tight loop); on a falling edge the mix is told to fade out and the capture is
/// stopped only once it has drained (or the fade bound has passed), so a stop
/// cannot click and cannot outlive the share.
#[allow(clippy::too_many_arguments)]
fn service_loopback(
    path: &mut SendPath,
    loopback: &mut Loopback,
    want: bool,
    want_prev: &mut bool,
    error: &mut Option<String>,
    events: &EventSink,
    reported: &mut Option<ShareAudioReply>,
    stop_since: &mut Option<Instant>,
) {
    let now = Instant::now();
    // Reap a capture thread that exited on its own (the backend could not open
    // the device): drop the stale handle so a later rising edge can retry, and
    // stop claiming it is active.
    if loopback.is_running() && !loopback.is_alive() {
        loopback.stop();
        path.set_loopback(None);
        *stop_since = None;
        if error.is_none() {
            *error = Some("system audio capture stopped unexpectedly".to_string());
        }
    }
    if want && !*want_prev {
        // A rapid off->on flip can land before the falling edge has stopped the
        // capture (it waits for the fade). Starting again would return the
        // backend's "already running" error and paint a failure the audio does
        // not have, so a capture that is still up just keeps its mix — it fades
        // back in — and the error stays clear.
        if loopback.is_running() {
            *error = None;
        } else {
            match loopback.start() {
                Ok(mix) => {
                    path.set_loopback(Some(mix));
                    *error = None;
                }
                Err(e) => *error = Some(e),
            }
        }
        *stop_since = None;
    } else if !want && *want_prev {
        // A falling edge: forget the last failure so a later share re-attempts,
        // and remember when the fade began so a capture that is never pumped
        // cannot outlive the share.
        *error = None;
        *stop_since = Some(now);
    }
    // Stop once the mix has faded to silence; until then it keeps draining the
    // ring so no trailing audio leaks past the stop. The bound is the escape for
    // a send path that has stopped producing frames, so the gain never moves.
    if !want
        && loopback_stop_due(
            loopback.is_running(),
            path.loopback_gain(),
            *stop_since,
            now,
        )
    {
        loopback.stop();
        path.set_loopback(None);
        *stop_since = None;
    }
    if !loopback.is_running() {
        *stop_since = None;
    }
    path.set_loopback_allowed(want && loopback.is_running());
    *want_prev = want;

    let reply = ShareAudioReply {
        available: Loopback::supported(),
        active: loopback.is_running(),
        error: error.clone(),
    };
    if reported.as_ref() != Some(&reply) {
        *reported = Some(reply.clone());
        events.send(Event::ShareAudio(reply));
    }
}

/// The in-flight state a start is reported with: emitted the instant the start
/// is dispatched, before the floor claim's HTTP round trip answers. `claiming`
/// is what the dock shows "Starting..." for and what refuses a second press, so
/// it is the one field a silent revert would visibly break.
fn share_claiming() -> ScreenReply {
    ScreenReply {
        sharing: false,
        claiming: true,
        control: true,
        error: None,
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    }
}

/// The share state every meeting starts with.
///
/// Backed when a screen m-line was offered, so the control starts pressable.
/// Drawn disabled otherwise - a build that cannot capture, or a meeting with no
/// publisher - so the dock shows the control (with `RoomShareUnavailable`)
/// rather than hiding a capability this deployment cannot back.
pub(crate) fn initial_screen_reply(has_screen_offer: bool) -> ScreenReply {
    ScreenReply {
        sharing: false,
        claiming: false,
        control: has_screen_offer,
        error: None,
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    }
}

/// Pair the meeting's publisher with its screen source: the offer the SFU binds
/// and the dock's first reply.
///
/// A publisher with a source offers a `Screen` m-line; every meeting still
/// reports a reply, disabled when there is no offer to back it.
fn offer_for(
    publish: Option<&Publish>,
    screen: Option<OpenSource>,
) -> (Option<ScreenOffer>, ScreenReply) {
    let offer = publish.and_then(|_| {
        screen.map(|open| ScreenOffer {
            pli: Arc::new(AtomicU64::new(0)),
            open,
        })
    });
    let reply = initial_screen_reply(offer.is_some());
    (offer, reply)
}

/// The meeting's publisher, its screen offer and the dock's first reply,
/// decided as one so the three cannot disagree.
///
/// A screen source with no `OPENROOM_PUBLISH` selects [`Publish::Product`]; a source
/// with a publisher also produces the offer that tags a Screen m-line, and the
/// reply backs the control exactly when that offer exists. With no source and no
/// named publisher the meeting still opens a data-only publisher, which offers
/// no screen m-line and leaves the control disabled. It is offered up
/// front because the SFU binds a publisher's routes from the offer; a share
/// cannot appear mid-call without a renegotiation this client does not have, so
/// the m-line exists for the whole meeting and the control decides whether
/// frames ride it.
fn meeting_offer(
    or_publish: Option<Publish>,
    screen: Option<OpenSource>,
) -> (Option<Publish>, Option<ScreenOffer>, ScreenReply) {
    let publish = publish_for(or_publish, screen.is_some());
    let (offer, reply) = offer_for(publish.as_ref(), screen);
    (publish, offer, reply)
}

/// Start or stop the share, and report what happened. Both command reads call
/// this, so the waited-for command and a drained one behave the same.
fn apply_share<F: Floor + Send + Sync + 'static>(
    screen: Option<&mut ScreenRuntime<F>>,
    on: bool,
    target: CaptureTarget,
    events: &EventSink,
) {
    let mut notify = |notice: ShareNotice| report_screen(&notice, events);
    match (screen, on) {
        (Some(runtime), true) => {
            // The claim is an HTTP round trip on the floor thread; until its
            // answer lands the dock reports the in-flight state and refuses
            // another press, so a double click cannot queue two claims.
            events.send(Event::Screen(share_claiming()));
            runtime.start(target, &mut notify);
        }
        (Some(runtime), false) => runtime.stop(&mut notify),
        // A meeting that offered no screen m-line has no share to start;
        // saying so is what keeps the control honest if a command ever
        // arrives anyway.
        (None, _) => {
            events.send(Event::Screen(ScreenReply {
                sharing: false,
                claiming: false,
                control: false,
                error: Some("this meeting has no screen share to start".to_string()),
                target_closed: false,
                tab_paused: false,
                tab_closed: false,
            }));
        }
    }
}

/// The room's presenter slot over the typed HTTP client: the product's
/// [`Floor`]. Claiming is `POST /share` (self-only); releasing is
/// `POST /stop-share` naming this participant. Both are blocking requests;
/// [`ScreenRuntime`] performs them on its own floor thread, never on the send
/// thread, which pumps audio at a 1 ms tick.
struct HttpFloor {
    api: Api<TcpTransport>,
    room: String,
    me: String,
    token: Secret,
}

impl Floor for HttpFloor {
    fn claim(&self) -> Result<(), String> {
        match self.api.start_share(&self.room, &self.token) {
            Ok(_) => Ok(()),
            // The share route has exactly one 409: the single-presenter rule.
            // `JoinFailure` (the client's shared refusal classification) files
            // any 409 as `Full`, so the sentence is written here rather than
            // shown as the join screen's `full`.
            Err(ApiError::Refused(JoinFailure::Full { .. })) => {
                Err("someone else is presenting".to_string())
            }
            Err(e) => Err(format!("the room refused the share: {e}")),
        }
    }

    fn release(&self) -> Result<(), String> {
        self.api
            .stop_share(&self.room, &self.token, &self.me)
            .map_err(|e| e.to_string())
    }
}

/// The audio a publisher with no usable microphone sends: silence.
///
/// Every media publisher offer carries an audio m-line (the SFU binds a
/// publisher's routes from its m-lines), so a meeting whose publisher exists
/// for the screen still needs one. A zero-amplitude tone is exactly silence and keeps the
/// real-time pacing a live microphone has, so the send loop's cadence is
/// unchanged and nothing audible reaches the room. It is the product publisher's
/// fallback when no capture device can be opened, so a screen share never fails
/// for want of a microphone.
fn silent_capture() -> Box<dyn AudioCapture> {
    Box::new(Paced::new(ToneCapture::new(OPUS_RATE, 1, 0.0, 0.0)))
}

/// The live microphone level the dock's meter draws: the send path's most recent
/// capture block, as an `f32` in `0.0..=1.0`, published lock-free.
///
/// `f32::to_bits` in an `AtomicU32`: the audio thread stores with one `Relaxed`
/// write and the UI loads the same way, so the real-time thread takes no lock,
/// sends no message and allocates nothing to feed the meter. `0.0` before the
/// first block, and again whenever a muting pass last wrote it.
pub type MicLevel = Arc<AtomicU32>;

/// Read the meter level: the inverse of [`store_mic_level`].
pub fn read_mic_level(slot: &MicLevel) -> f32 {
    f32::from_bits(slot.load(Ordering::Relaxed))
}

/// Store the meter level, clamped to `0.0..=1.0` and NaN-safe, as one `Relaxed`
/// write.
pub fn store_mic_level(slot: &MicLevel, level: f32) {
    let level = if level.is_finite() {
        level.clamp(0.0, 1.0)
    } else {
        0.0
    };
    slot.store(level.to_bits(), Ordering::Relaxed);
}

/// The meter's floor: a block quieter than -60 dBFS reads as silence.
const METER_FLOOR_DB: f32 = -60.0;
/// How much of the gap a new, louder block closes in one step: a word lands at
/// once rather than easing up.
const METER_ATTACK: f32 = 0.55;
/// How much of the gap a quieter block closes: a pause eases off rather than
/// snapping the bar to zero.
const METER_DECAY: f32 = 0.12;

/// Map a block's RMS to the meter's `0.0..=1.0` scale.
///
/// The scale is in decibels, so a soft word moves the bar the way the ear hears
/// it rather than the way the amplitude squares. Silence and a non-finite input
/// are `0.0`; `0 dBFS` is `1.0`. Pure, so it is tested directly.
fn level_from_rms(rms: f32) -> f32 {
    if !rms.is_finite() || rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0)
}

/// A capture decorator that publishes the block's spoken level for the dock's
/// meter, lock-free.
///
/// The send path owns the boxed device and never exposes the samples it drains,
/// so the meter taps the capture on the way in: `read` forwards the device's
/// samples and, from the same buffer it just filled, computes the block's RMS,
/// maps it through [`level_from_rms`], applies a fast-attack/slow-decay envelope
/// and stores it with [`store_mic_level`]. This is the capture side, before the
/// canceller and the suppressor - exactly what a hardware microphone level meter
/// shows. No allocation and no lock: one `Relaxed` atomic store per block.
struct LevelTap {
    inner: Box<dyn AudioCapture>,
    slot: MicLevel,
    /// The envelope carried between blocks.
    smoothed: f32,
}

impl LevelTap {
    fn new(inner: Box<dyn AudioCapture>, slot: MicLevel) -> Self {
        Self {
            inner,
            slot,
            smoothed: 0.0,
        }
    }
}

impl AudioCapture for LevelTap {
    fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    fn channels(&self) -> u16 {
        self.inner.channels()
    }

    fn read(&mut self, out: &mut [f32]) -> usize {
        let n = self.inner.read(out);
        if n > 0 {
            let mut sum = 0.0f64;
            for &sample in &out[..n] {
                let sample = if sample.is_finite() { sample } else { 0.0 };
                sum += f64::from(sample) * f64::from(sample);
            }
            let rms = (sum / n as f64).sqrt() as f32;
            let target = level_from_rms(rms);
            let k = if target > self.smoothed {
                METER_ATTACK
            } else {
                METER_DECAY
            };
            self.smoothed += (target - self.smoothed) * k;
        }
        store_mic_level(&self.slot, self.smoothed);
        n
    }

    fn level(&self) -> f32 {
        // The trait's `level` is the block's raw RMS, not the perceptually
        // mapped, enveloped value the meter draws, so a generic consumer reads
        // the same quantity from this decorator as from any other capture. The
        // dock reads the meter slot, not this.
        self.inner.level()
    }

    fn queued_frames(&self) -> u32 {
        self.inner.queued_frames()
    }

    fn block_frames(&self) -> u32 {
        self.inner.block_frames()
    }

    fn capture_delay_us_avg(&self) -> u64 {
        self.inner.capture_delay_us_avg()
    }

    fn capture_delay_us_pct(&self, p: f64) -> u64 {
        self.inner.capture_delay_us_pct(p)
    }

    fn capture_delay_is_backend(&self) -> bool {
        self.inner.capture_delay_is_backend()
    }

    fn dropped_samples(&self) -> u64 {
        self.inner.dropped_samples()
    }

    fn device_lost(&self) -> bool {
        // The decorator must not swallow a loss: the send thread asks this
        // capture, and a device that went away inside the tap has to reach it.
        self.inner.device_lost()
    }
}

/// Wrap a capture so it publishes each block's spoken level into `slot` — the
/// same [`LevelTap`] the meeting's publisher applies, shared here so the pre-join
/// lobby's meter and the meeting's dock read the identical signal.
pub(crate) fn tapped_capture(
    capture: Box<dyn AudioCapture>,
    slot: MicLevel,
) -> Box<dyn AudioCapture> {
    Box::new(LevelTap::new(capture, slot))
}

/// What [`build_publisher`] hands the send loop: the live send path, its audio
/// sender, the optional screen runtime it attached, and the microphone
/// selection that actually opened (the lobby's pick, or the system default it
/// fell back to), so a later loss reopens what is in force.
struct BuiltPublisher {
    path: SendPath,
    sender: AudioSender,
    screen: Option<ScreenRuntime<HttpFloor>>,
    mic_selection: DeviceSelection,
}

/// Build the capture path and its RTP session. Runs on the send thread because
/// the capture device must be created where it is read.
#[allow(clippy::too_many_arguments)]
fn build_publisher(
    mode: &Publish,
    base: &str,
    room: &str,
    token: &Secret,
    output_delay: &AtomicU64,
    recorder: Option<openroom_client_media::record::Recorder>,
    video: Option<&Arc<std::sync::atomic::AtomicU64>>,
    me: &str,
    screen: Option<ScreenOffer>,
    preview: PreviewSlot,
    mic_level: &MicLevel,
    mic_sel: &DeviceSelection,
    initial_mic_muted: bool,
    aec_enabled: &Arc<AtomicBool>,
    ns_enabled: &Arc<AtomicBool>,
    hw_policy: &HwPolicyAtomic,
    events: &EventSink,
    transport_stats: &Arc<Mutex<TransportStats>>,
) -> Result<BuiltPublisher, String> {
    let (capture, mic_effective): (Box<dyn AudioCapture>, DeviceSelection) = match mode {
        // The data-only publisher has no capture path: `AudioSend::start` runs
        // `data_only_worker` for it and never calls here. An error rather than
        // a panic keeps that dispatch a reportable contract.
        Publish::DataOnly => return Err("the data-only publisher has no capture path".to_string()),
        Publish::Tone => (Box::new(Paced::new(ToneCapture::a440())), mic_sel.clone()),
        Publish::Speech(path) => {
            let wav = WavReplay::looped(path)
                .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
            (Box::new(Paced::new(wav)), mic_sel.clone())
        }
        Publish::Mic => (open_microphone()?, mic_sel.clone()),
        // The interactive meeting opens the microphone the lobby picked (or the
        // OS default for `DeviceSelection::Default`), falling back to the system
        // default and then to silence, so a bad pick or a build without
        // `audio-device` still joins as a screen-only publisher sending silence.
        // A pick that fell back is reported the way a mid-meeting switch is, and
        // the selection it landed on is handed back so the send thread reopens
        // what is really open, not the dead pick.
        Publish::Product => {
            let switched = build_switched_capture(mic_sel, false);
            if let Some(reason) = switched.fallback {
                events.send(Event::DeviceNotice {
                    kind: DeviceKind::Mic,
                    reason,
                    selection: Some(switched.effective.clone()),
                });
            }
            (switched.device, switched.effective)
        }
    };
    // The dock's meter taps the capture before the send path owns it. `read`
    // publishes the block's level lock-free; the send loop zeroes it whenever
    // the microphone is muted.
    let capture: Box<dyn AudioCapture> = Box::new(LevelTap::new(capture, Arc::clone(mic_level)));
    // The device layer's own delay as it stands now: the capture buffer below
    // the ring (`InputCallbackInfo`) plus the output buffer above the speaker
    // (`OutputCallbackInfo`). At open the callbacks have not run, so this is
    // usually 0; `send_pass` refreshes it every pass. Never the receive path's
    // `mouth_to_ear_ms`.
    let device_delay_frames =
        frames_for_us(capture.capture_delay_us_avg() + output_delay.load(Ordering::Relaxed));
    // Both DSP objects carry the settings screen's toggles: the same shared
    // flags the UI writes, around the environment-selected objects. A flip is
    // then a flag store on the UI thread, never a rebuild of this path.
    let choice = aec_choice(std::env::var("OPENROOM_AEC").ok().as_deref());
    let mut path = SendPath::new(
        capture,
        Box::new(OpusPureEncoder::new(OPUS_RATE, 1, encode_config()).map_err(|e| e.to_string())?),
        Box::new(ToggleCanceller::new(
            canceller(device_delay_frames),
            choice,
            Arc::clone(aec_enabled),
            device_delay_frames,
        )),
        MicPolicy::new(),
    )?
    .with_device_delay(device_delay_frames)
    .with_recorder(recorder)
    .with_suppressor(Box::new(ToggleSuppressor::new(
        suppressor(),
        Arc::clone(ns_enabled),
    )));
    // The lobby's microphone answer, applied before the first block so a "muted"
    // choice never leaks a frame of room audio. A later `Joined` or host-mute
    // message adjusts the room's *mode*, not this participant choice: a host
    // release leaves the participant muted (ADR-0018).
    if initial_mic_muted {
        path.mic_mut().set_self_muted(true);
    }
    let signaller = Http {
        api: Api::new(TcpTransport::parse(base).map_err(|e| e.to_string())?),
        room: room.to_string(),
        token: Secret::new(token.expose().to_string()),
        server: route(base),
        kind: OfferKind::Pub,
    };
    // The masks are shared with the encoder threads *before* the offer, so a
    // session can fold an incoming PLI into one from the first packet. The
    // screen's is taken out of the offer here because the runtime below owns
    // the factory, not the mask.
    let screen_pli = screen.as_ref().map(|offer| Arc::clone(&offer.pli));
    let mut sender = match (video, screen_pli) {
        (Some(pli), Some(screen)) => {
            AudioSender::connect_with_video_and_screen(&signaller, Some(Arc::clone(pli)), screen)
        }
        (Some(pli), None) => AudioSender::connect_with_video(&signaller, Arc::clone(pli)),
        (None, Some(screen)) => {
            AudioSender::connect_with_video_and_screen(&signaller, None, screen)
        }
        (None, None) => AudioSender::connect(&signaller),
    }
    .map_err(|e| e.to_string())?;
    // FnF-4: the send session writes its transport stats into the media
    // loop shared cache from the first stats event on.
    sender.set_transport_stats_handle(Arc::clone(transport_stats));
    // The presenter slot is claimed over the same typed client the offer went
    // through, with a copy of the credential (the signaller above takes the
    // original): a claim is a blocking request and this is the thread that may
    // make one. `allow` is the session's own answer about the m-line, so a
    // runtime can never believe it has a track the offer did not create.
    let screen = match screen {
        Some(offer) => Some(ScreenRuntime::new(
            HttpFloor {
                api: Api::new(TcpTransport::parse(base).map_err(|e| e.to_string())?),
                room: room.to_string(),
                me: me.to_string(),
                token: Secret::new(token.expose().to_string()),
            },
            offer.pli,
            pli_enabled(),
            sender.has_screen(),
            offer.open,
            preview,
            Arc::clone(hw_policy),
        )),
        None => None,
    };
    tracing::info!(
        mode = ?mode,
        canceller = path.canceller_name(),
        ns = path.suppressor_name(),
        video = sender.has_video(),
        screen = sender.has_screen(),
        "publishing into the room"
    );
    Ok(BuiltPublisher {
        path,
        sender,
        screen,
        mic_selection: mic_effective,
    })
}

/// What the UI asks the media thread to do.
///
/// `Gain` is not constructed yet: the per-participant volume control arrives
/// with the device half (M3); it is handled in the loop below, so the seam
/// exists. `Priority` is constructed by the gallery pager: a camera the
/// current page does not show is sent Hidden, and the loop remembers it (see
/// the `Command::Priority` arm) so a presenter re-rank cannot resurrect it.
#[derive(Clone, Debug)]
pub enum Command {
    /// Leave now rather than at the next pump.
    Stop,
    /// This camera slot is (or is no longer) on the gallery page the user is
    /// looking at; the loop applies it over the Stage ranking for cameras.
    Priority { slot: usize, priority: Priority },
    /// This participant's level, `0.0` for mute.
    #[allow(dead_code)]
    Gain { slot: usize, gain: f32 },
    /// The participant pressed the microphone control. Ignored when this client
    /// has no microphone to mute (a data-only publisher, or a meeting with no
    /// publisher at all).
    SetMicMuted(bool),
    /// The participant raised or lowered their hand. Forwarded to the room
    /// socket as `ClientMsg::SetHand`; the server's `hand_raised` fan-out is the
    /// truth the UI follows, so this is not echoed back as an event.
    SetHand(bool),
    /// The participant posted a chat message. Forwarded to the room socket as
    /// `ClientMsg::ChatSend`; the server assigns the author, id and timestamp and
    /// fans the line back to everyone, including this client.
    SendChat(String),
    /// The participant pressed the camera control: turn the meeting's camera on
    /// (opening a device) or off (releasing it).
    SetCamEnabled(bool),
    /// The participant pressed the screen-share control: claim the room's
    /// presenter slot and start capturing `target`, or give the slot back and
    /// stop. Ignored when this meeting offered no screen m-line; the reply says
    /// so. `target` is ignored on a stop.
    SetScreen { on: bool, target: CaptureTarget },
    /// The participant toggled "share system audio" in the share picker. The
    /// preference reaches the send thread, which starts or stops the loopback
    /// capture to match a live share.
    SetShareAudio(bool),
    /// Re-enumerate the machine's microphones, speakers and cameras off the UI
    /// thread. Sent when the device modal opens and when its Refresh is pressed;
    /// answered with [`Event::Devices`].
    RefreshDevices,
    /// Switch the microphone to `sel`. If the pick is gone or fails to open the
    /// thread falls back to the system default; a muted participant stays muted.
    SwitchMic(DeviceSelection),
    /// Switch the speaker (output) to `sel`, falling back to the system default.
    SwitchSpeaker(DeviceSelection),
    /// Switch the camera to `sel`, falling back to the system default.
    SwitchCamera(DeviceSelection),
    /// W2-L16: retry a failed or stalled reconnect now (the meeting
    /// screen's Retry button after a terminal reconnect failure). The
    /// loop asks the reconnect state machine for a manual retry and acts
    /// on the returned action in the same iteration.
    RetryReconnect,
    /// The participant picked a reaction in the dock (or pressed its digit
    /// shortcut). Forwarded to the send thread, which writes it on the
    /// publisher's reliable channel. Every meeting has a publisher leg (a
    /// data-only one when there is nothing to send), so the press always has
    /// a channel to reach. The SFU's broadcast is what puts the reaction on
    /// everyone's overlay, sender included; nothing is echoed here.
    SendReaction(ReactionKind),
    /// Write one encoded canvas (whiteboard) message: `bytes` is the proto
    /// canvas encoding of the message, `kind` the data channel it belongs on
    /// (`or-rt` for laser/stroke deltas, `or-rel` for everything else; the
    /// publisher re-derives the channel from the opcode byte). Boards,
    /// commits and snapshots ride the publisher leg every meeting opens, so
    /// a press always has a channel to reach.
    SendCanvas {
        kind: DataChannelKind,
        bytes: Vec<u8>,
    },
    /// Write one encoded file control message on the publisher's reliable data
    /// channel: the proto file encoding of an offer, withdraw, pull start, ack,
    /// abort or complete. The publisher owns the only data channels every
    /// meeting has, so this is the one route these messages travel.
    SendFileControl(Vec<u8>),
    /// Queue one encoded file chunk for the publisher's paced `or-files`
    /// stream. The send thread holds it until the channel drains (see
    /// [`SendCmd::FileChunk`]), so the UI never blocks on bulk data.
    SendFileChunk(Vec<u8>),
    /// A breakout control-plane action. The HTTP call runs here, where the
    /// transport already lives, and its answer or refusal arrives as a
    /// breakout event: the UI never blocks on the network. `room` is the
    /// meeting room the call addresses (Main for host controls, wherever the
    /// caller sits for member actions).
    Breakout {
        room: String,
        action: BreakoutAction,
    },
}

/// The breakout calls the UI can ask for. Each maps to one endpoint on the
/// server's breakout control plane (`openroom_http::breakout`); the
/// authoritative answer always arrives over the room socket as a snapshot or
/// tree update, so the call's own return value is only checked for refusal.
#[derive(Clone, Debug)]
pub enum BreakoutAction {
    /// `GET /breakout` -- re-read the authoritative snapshot.
    Refresh,
    /// `POST /breakout/open` (host only).
    Open(openroom_proto::breakout::BreakoutOpenRequest),
    /// `POST /breakout/move` (host only).
    Move {
        participant_id: String,
        room_index: u8,
    },
    /// `POST /breakout/join`: self-select, return to Main, or the host hop.
    Join { room_index: u8 },
    /// `POST /breakout/announce` (host only).
    Announce(String),
    /// `POST /breakout/help` (a member inside a breakout).
    Help,
    /// `POST /breakout/extend` (host only).
    Extend(u32),
    /// `POST /breakout/close` (host only).
    Close { countdown_secs: u16 },
}

/// The microphone state the UI shows, read from the send path's one policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MicReply {
    /// Whether the policy would send right now (self and host mute both clear).
    /// The dock derives both its label and its colour from this one value, so it
    /// cannot disagree with the capture; the participant's own *choice* has no
    /// separate reader, so it is not carried here.
    pub sending: bool,
    /// False under a strict host mute: the control is not the participant's.
    pub control_enabled: bool,
}

/// The camera state the UI shows, read from the supervisor's own atomics.
///
/// `state` is what the dock draws and what a transition log line names;
/// `counters` (opens/drops/lost/retries/frames) is the evidence that an off
/// released the device and an on opened a fresh one, and is carried so a report
/// can quote it without a second reader of the supervisor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraReply {
    pub state: CameraState,
    pub counters: Counters,
    /// The reason from the most recent camera failure — an open that failed or a
    /// device that was lost — or `None` while healthy. Carried so the meeting can
    /// show *why* a camera is down (a device held by another application, a
    /// backend HRESULT) rather than only that it is. The supervisor clears it
    /// once a frame flows again, so a recovered camera drops the message.
    pub last_error: Option<String>,
}

impl CameraReply {
    /// Whether the camera is asked to be on. `Off` and `Paused` are the states
    /// where no device is held, so the dock's control offers to turn it on;
    /// every other state (opening, running, a loss, a retry) means the
    /// participant's switch is on and the control should offer to turn it off.
    /// A paused camera is released like an off one, so pressing the control is
    /// also the way to spend a fresh attempt budget.
    pub fn is_on(&self) -> bool {
        !matches!(self.state, CameraState::Off | CameraState::Paused)
    }

    /// Whether the camera is up but not producing — `Lost`/`Retrying`/`Paused` —
    /// so the header can say a device is being recovered or has given up rather
    /// than silently showing a stale "on".
    pub fn is_recovering(&self) -> bool {
        matches!(
            self.state,
            CameraState::Lost | CameraState::Retrying | CameraState::Paused
        )
    }
}

/// What came back.
#[derive(Clone, Debug)]
pub enum Event {
    /// Everything the screen shows about the media, as one value.
    Snapshot(Box<Stats>),
    /// The microphone policy changed, or a publisher came up. `None` would mean
    /// no microphone at all, which is not an event the product emits: the screen
    /// shows no control until the first `Mic`.
    Mic(MicReply),
    /// The camera's state changed (a toggle landing, a loss, a recovery). Emitted
    /// once per transition and once at startup, so a running camera does not
    /// produce an event per tick.
    Camera(CameraReply),
    /// The subscriber's slot layout: cameras `0..n`, screens `n..2n`. Sent once
    /// when the session comes up.
    Layout(Layout),
    /// The room's presenter or share policy changed. Sent once at startup and on
    /// every change.
    Share(ShareState),
    /// The room's live presence changed: the roster (with hand and speaking
    /// flags), the chat transcript, or this client's own hand. A whole snapshot,
    /// sent once at startup (after `Joined` and the chat history arrive) and on
    /// every change.
    Room(RoomState),
    /// This client's own screen share changed (a start, a stop, a loss). Sent
    /// once at startup and on every transition, like `Camera`.
    Screen(ScreenReply),
    /// This client's own system-audio share changed: the loopback capture
    /// started, stopped or failed. Sent once at startup (so the picker knows
    /// whether this build can share) and on every change.
    ShareAudio(ShareAudioReply),
    /// The machine's device inventory, re-enumerated off the UI thread. Sent
    /// when the device modal opens and on its Refresh; the modal's rows are a
    /// snapshot, not a live view, so a hot-plug shows on the next Refresh.
    Devices(DeviceInventory),
    /// A device switch fell back (the pick was gone or would not open), or an
    /// active device was lost and the meeting reopened or degraded it; a loss is
    /// reported even when the reopen lands back on the same pick. The screen
    /// turns it into a one-line notice over the picker.
    DeviceNotice {
        kind: DeviceKind,
        reason: FallbackReason,
        /// The selection now in force for `kind`, when a report carries one:
        /// the screen commits it so the picker stops showing a device that is
        /// not open. `None` is a report with no pick to correct - a camera
        /// notice, or a mic switch with no capture open.
        selection: Option<DeviceSelection>,
    },
    /// The meeting could not be joined to the media at all, or the session is
    /// over. Either way the sentence is for the user.
    Failed(String),
    /// A host removed this member: the socket closed because they were removed,
    /// not because the room ended. The screen names the removal and returns to
    /// the start, exactly as the join-time refusal would.
    Removed,
    /// The session ended cleanly (a leave, or the SFU dropped us).
    Ended,
    /// W2-L16/FnF-4: the estimator network quality and latest transport
    /// metrics. Emitted every estimator tick (1 Hz) so the chip metrics
    /// refresh while the quality word stays the same; logs fire only on a
    /// quality-word change.
    NetQuality {
        quality: NetQuality,
        rtt_ms: Option<f32>,
        loss_pct: Option<f32>,
    },
    /// A new picture (or a cleared frame buffer / local preview) was
    /// published into the shared frame buffer. Carries the shared frame
    /// generation only: what the UI draws is read from the buffer itself.
    /// Periodic and latest-wins, like `Snapshot`/`NetQuality`: coalesced so a
    /// stalled UI wakes once with the newest generation rather than building
    /// a backlog of stale nudges. This is the live meeting's presentation
    /// wake — one message (and therefore one redraw) per new picture — instead
    /// of a continuous per-vsync redraw pump.
    VideoFrame { generation: u64 },
    /// W2-L16: a reconnect attempt is in flight (or a new one was
    /// scheduled). Emitted when the attempt number changes.
    Reconnecting { attempt: u32 },
    /// W2-L16: a reconnect succeeded and media is flowing again.
    Reconnected,
    /// W2-L16: the reconnect budget ran out. Emitted once; the meeting
    /// screen stays up with Retry (the loop keeps running with its pipes
    /// down rather than tearing the session down).
    ReconnectFailed { attempts: u32 },
    /// Tier-2 minted a fresh credential after the old seat was evicted:
    /// this client's own participant id and credential changed under the
    /// same meeting. The app rewrites its seated identity from this; the
    /// token rides here only as the join answers already carry it, and it
    /// is never logged on this side either.
    Reseated {
        participant_id: String,
        token: String,
    },
    /// A reaction broadcast arrived on a data channel. `sender_id` is the
    /// proto FNV id of the sender's participant id
    /// (`sender_id_for_participant`); the app maps it back over its roster.
    ReactionReceived {
        sender_id: u64,
        kind: ReactionKind,
        seq: u32,
    },
    /// The data-channel readiness on the publisher leg (realtime, reliable,
    /// files), emitted whenever it reports an open or a close that changes
    /// the snapshot. The subscriber leg has no data channels.
    DataChannelsReady { rt: bool, rel: bool, files: bool },
    /// A canvas (whiteboard) message arrived on a publisher data channel,
    /// already decoded and channel-checked by the proto canvas decoder. The
    /// whiteboard state machine in `crate::whiteboard` owns what each
    /// variant means; broadcasts are the common case.
    Canvas(CanvasMsg),
    /// A file-transfer message arrived on a publisher data channel, already
    /// decoded and channel-checked by the proto files decoder: an offer or a
    /// withdraw broadcast, a pull, an ack, an abort or a complete on `or-rel`,
    /// or one chunk of file data on `or-files`. The app's file state machine
    /// (`crate::app`'s `FilesState`) owns what each variant means.
    Files(FileMsg),
    /// The authoritative breakout snapshot for this participant: the tree this
    /// room belongs to, its phase and clocks, this client's own position and
    /// any reconnect-affinity transition grant. Sent right after the socket
    /// opens and after every control-plane mutation.
    BreakoutSnapshot(openroom_proto::breakout::BreakoutSnapshot),
    /// The tree-wide breakout state, fanned out to every room on every
    /// mutation. The UI clock and room list track it without a round-trip.
    BreakoutTree(openroom_proto::breakout::BreakoutTreeState),
    /// A move directive addressed to this participant only. It carries the
    /// short-lived transition token, which is the one breakout value that must
    /// never ride a room-wide channel and is never logged.
    BreakoutMove(openroom_proto::breakout::BreakoutMoveDirective),
    /// A host announcement, fanned out across the whole meeting tree. `seq` is
    /// monotonic per session, so a duplicate delivery applies once.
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
    /// A breakout control-plane call was refused or failed; the sentence is
    /// for the user, not a log line.
    BreakoutError(String),
}

/// Capacity of the bounded control-event queue between the media thread and
/// the UI. Control/state-transition events are small and rare; 256 gives the
/// UI a wide buffer while still bounding memory if it stalls.
const EVENT_CONTROL_CAP: usize = 256;

/// The latest-wins mail slots for periodic media events.
///
/// `Snapshot`, `NetQuality` and `VideoFrame` describe "current state", not a
/// history: a newer value supersedes an unread one, so each has a single slot
/// rather than a queue entry. A stalled UI therefore reads the newest value
/// when it resumes instead of accumulating every tick.
#[derive(Default)]
struct PeriodicSlots {
    snapshot: Option<Event>,
    quality: Option<Event>,
    video_frame: Option<Event>,
}

/// The sending ends held under one lock: the futures bounded `Sender::try_send`
/// takes `&mut self`, and both calls are non-blocking so the short mutex is
/// never held across anything that could stall.
struct EventSenders {
    control: fmpsc::Sender<Event>,
    wake: fmpsc::Sender<()>,
}

struct EventShared {
    senders: Mutex<EventSenders>,
    slots: Mutex<PeriodicSlots>,
    /// Control events dropped because the bounded queue was full (newest
    /// dropped, never blocking the media thread).
    dropped_control: AtomicU64,
    /// Periodic updates superseded by a newer one before the UI read them.
    coalesced: AtomicU64,
}

/// The media thread's non-blocking event sink.
///
/// Periodic status ([`Event::Snapshot`], [`Event::NetQuality`],
/// [`Event::VideoFrame`]) goes to latest-wins slots and wakes the UI's stream
/// with a one-slot wake token; every other event is a state transition
/// (`Failed`, `Reseated`, `Share`, `Room`, `Camera`, ...) and is delivered in
/// order through a bounded queue with `try_send`. Sending never blocks and
/// never allocates unboundedly.
#[derive(Clone)]
pub(crate) struct EventSink {
    shared: Arc<EventShared>,
}

impl EventSink {
    /// Route one event: periodic status coalesces, control events queue in
    /// order. Never blocks and never panics.
    fn send(&self, event: Event) {
        let periodic = matches!(
            event,
            Event::Snapshot(_) | Event::NetQuality { .. } | Event::VideoFrame { .. }
        );
        if periodic {
            let replaced = {
                let mut slots = self.shared.slots.lock().unwrap_or_else(|e| e.into_inner());
                let slot = match event {
                    Event::Snapshot(_) => &mut slots.snapshot,
                    Event::NetQuality { .. } => &mut slots.quality,
                    _ => &mut slots.video_frame,
                };
                slot.replace(event).is_some()
            };
            if replaced {
                self.shared.coalesced.fetch_add(1, Ordering::Relaxed);
            }
            // A full wake slot already has a wake pending for this state.
            let mut senders = self
                .shared
                .senders
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let _ = senders.wake.try_send(());
        } else {
            let mut senders = self
                .shared
                .senders
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if senders.control.try_send(event).is_err() {
                let dropped = self.shared.dropped_control.fetch_add(1, Ordering::Relaxed) + 1;
                if dropped == 1 || dropped.is_multiple_of(1024) {
                    tracing::warn!(
                        dropped_control = dropped,
                        "media control-event queue full; dropping newest event"
                    );
                }
            }
        }
    }

    /// Bump-free periodic nudge for a new picture generation (see
    /// [`Event::VideoFrame`]).
    fn video_frame(&self, generation: u64) {
        self.send(Event::VideoFrame { generation });
    }

    #[cfg(test)]
    fn dropped_control(&self) -> u64 {
        self.shared.dropped_control.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn coalesced(&self) -> u64 {
        self.shared.coalesced.load(Ordering::Relaxed)
    }
}

/// The UI's receiving end of [`EventSink`]: the bounded control queue, the
/// wake signal and the periodic slots, exposed as a single stream (or a
/// non-blocking `try_recv` in tests).
pub(crate) struct EventInbox {
    control: fmpsc::Receiver<Event>,
    wake: fmpsc::Receiver<()>,
    shared: Arc<EventShared>,
    pending: VecDeque<Event>,
}

impl EventInbox {
    /// Take the next event without blocking: queued control events in order
    /// first, then the latest periodic values. `None` when nothing is waiting.
    #[cfg(test)]
    pub(crate) fn try_recv(&mut self) -> Option<Event> {
        if let Some(event) = self.pending.pop_front() {
            return Some(event);
        }
        if let Ok(event) = self.control.try_recv() {
            return Some(event);
        }
        let mut slots = self.shared.slots.lock().unwrap_or_else(|e| e.into_inner());
        slots
            .snapshot
            .take()
            .or_else(|| slots.quality.take())
            .or_else(|| slots.video_frame.take())
    }

    #[cfg(test)]
    fn dropped_control(&self) -> u64 {
        self.shared.dropped_control.load(Ordering::Relaxed)
    }
}

impl Stream for EventInbox {
    type Item = Event;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Event>> {
        let this = self.get_mut();
        if let Some(event) = this.pending.pop_front() {
            return Poll::Ready(Some(event));
        }
        // Drain the wake tokens first; a wake only means "look at the slots",
        // and the wake channel is empty again before this poll returns
        // Pending, so a sender's later `try_send` always wakes this task.
        let mut wake_open = true;
        loop {
            match Pin::new(&mut this.wake).poll_next(cx) {
                Poll::Ready(Some(())) => {}
                Poll::Ready(None) => {
                    wake_open = false;
                    break;
                }
                Poll::Pending => break,
            }
        }
        // Periodic state: newest values only, snapshot then quality then the
        // video nudge.
        {
            let mut slots = this.shared.slots.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(event) = slots.snapshot.take() {
                this.pending.push_back(event);
            }
            if let Some(event) = slots.quality.take() {
                this.pending.push_back(event);
            }
            if let Some(event) = slots.video_frame.take() {
                this.pending.push_back(event);
            }
        }
        // Control events in order, then whatever periodic values were queued
        // above. Draining the bounded queue into `pending` is bounded by its
        // capacity (256).
        let mut control_open = true;
        loop {
            match Pin::new(&mut this.control).poll_next(cx) {
                Poll::Ready(Some(event)) => this.pending.push_back(event),
                Poll::Ready(None) => {
                    control_open = false;
                    break;
                }
                Poll::Pending => break,
            }
        }
        if let Some(event) = this.pending.pop_front() {
            return Poll::Ready(Some(event));
        }
        if !control_open && !wake_open {
            return Poll::Ready(None);
        }
        Poll::Pending
    }
}

/// Build the bounded/coalescing event channel: the media thread's sink and
/// the UI's single-consumer inbox.
fn event_channel() -> (EventSink, EventInbox) {
    // futures-channel counts the capacity as `buffer + num_senders` (each
    // sender gets one guaranteed slot); with the one sender held here,
    // `EVENT_CONTROL_CAP - 1` makes the real queue bound EVENT_CONTROL_CAP.
    let (control_tx, control_rx) = fmpsc::channel::<Event>(EVENT_CONTROL_CAP.saturating_sub(1));
    let (wake_tx, wake_rx) = fmpsc::channel::<()>(1);
    let shared = Arc::new(EventShared {
        senders: Mutex::new(EventSenders {
            control: control_tx,
            wake: wake_tx,
        }),
        slots: Mutex::new(PeriodicSlots::default()),
        dropped_control: AtomicU64::new(0),
        coalesced: AtomicU64::new(0),
    });
    (
        EventSink {
            shared: Arc::clone(&shared),
        },
        EventInbox {
            control: control_rx,
            wake: wake_rx,
            shared,
            pending: VecDeque::new(),
        },
    )
}

/// A cheap, shareable handle to the media thread, in the shape of
/// [`crate::net::Handle`] so the two subscriptions are installed the same way.
#[derive(Clone)]
pub struct Handle {
    commands: Sender<Command>,
    events: Arc<Mutex<Option<EventInbox>>>,
    frames: Frames,
    /// The shared monotonic picture-generation counter (see the field of the
    /// same name in `start_with_policies`). Shared with the media thread and
    /// exposed to the UI's [`crate::screens::Live`].
    frame_gen: Arc<AtomicU64>,
    /// The local share's preview slot, created here and shared with the capture
    /// thread, so the UI can draw the frame this client is encoding without a
    /// decode round trip. `None` while nothing is shared.
    preview: PreviewSlot,
    /// The local camera's self-view slot, created here and shared with the video
    /// encode thread, so the UI can draw the frame this client is sending
    /// without a decode round trip. `None` until the first frame is published,
    /// and again once the camera stops producing.
    camera_preview: CameraPreviewSlot,
    /// The dock's meter slot, created here and shared with the capture tap the
    /// send thread builds. The UI clones this and reads it lock-free; the send
    /// thread is the only writer.
    mic_level: MicLevel,
    /// The settings screen's AEC toggle flag, created here beside the meter
    /// slot and shared with the send thread's toggle wrapper. The UI thread
    /// is the writer (a settings flip is a plain store); the send thread only
    /// reads it, once per audio frame.
    aec_enabled: Arc<AtomicBool>,
    /// The settings screen's NS toggle flag, shared the same way.
    ns_enabled: Arc<AtomicBool>,
    /// The screen encoder's hardware-policy code (see crate::settings),
    /// created here and shared with the screen send loop, which recreates
    /// its encoder when the code changes. The UI thread is the writer.
    hw_policy: HwPolicyAtomic,
    /// Set by the media thread as its last act, after the camera's bounded
    /// shutdown. The exit paths wait on it (F8) so a leave can be sure the device
    /// is closed without ever blocking past the camera's own bound.
    stopped: Arc<AtomicBool>,
    /// This client's own participant id, from the `Start` the thread was
    /// spawned with. The UI's self-view tile carries it so a reaction
    /// broadcast naming this participant anchors on that tile; a Tier-2
    /// reseat mints a fresh id, which the app writes back here through
    /// [`Live`](crate::screens::Live) from the `Reseated` event.
    me: String,
    /// Every command this handle dispatched, in order. Test-only: the UI tests
    /// that assert *which* command a control sends read this instead of trying
    /// to observe the media thread, which may be gone by then.
    #[cfg(test)]
    sent: Arc<Mutex<Vec<Command>>>,
    id: u64,
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("media::Handle").finish_non_exhaustive()
    }
}

impl std::hash::Hash for Handle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl Handle {
    /// Start the media thread for `start`.
    ///
    /// This never fails: a thread that cannot reach the room reports
    /// [`Event::Failed`] and exits, and the meeting screen shows the sentence
    /// while the grid stays synthetic. A spawn failure is the only thing that
    /// panics, and it means the OS could not give us a thread at all.
    // Test/measurement entry point (e2e/uitest): the interactive app uses
    // start_with_policies, so this delegating form is unused in bin builds.
    #[allow(dead_code)]
    pub fn start(start: Start, slots: usize) -> Self {
        // The delegating entry point for the measurement and test callers
        // (e2e/uitest): the interactive app starts through
        // start_with_policies with its settings-resolved values, and this
        // resolves the same pure functions against the environment with the
        // shipped defaults (AEC and NS on, hardware policy Auto), so the two
        // entries cannot drift into different policies.
        let aec = resolve_aec_enabled(std::env::var("OPENROOM_AEC").ok().as_deref(), true);
        let ns = resolve_ns_enabled(std::env::var("OPENROOM_NS").ok().as_deref(), true);
        let hw = crate::settings::hw_policy_atomic(crate::settings::resolve_hw_choice(
            std::env::var("OPENROOM_HW_VIDEO").ok().as_deref(),
            HwEncodeChoice::Auto,
        ));
        Self::start_with_policies(start, slots, aec, ns, hw)
    }

    /// Start the media thread with the settings screen's initial toggle
    /// state: whether AEC and noise suppression run, and the screen
    /// encoder's hardware policy. The three values seed the shared atomics
    /// this handle owns; the settings screen then writes those atomics
    /// directly, so its flips reach the send and screen threads with no
    /// message round trip.
    pub fn start_with_policies(
        start: Start,
        slots: usize,
        aec_enabled: bool,
        ns_enabled: bool,
        hw_policy: HwPolicyAtomic,
    ) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let (command_tx, command_rx) = mpsc::channel::<Command>();
        let (event_tx, event_rx) = event_channel();
        let frames: Frames = Arc::new(Mutex::new(vec![None; slots]));
        // The shared monotonic picture-generation counter: bumped whenever a
        // decoded picture is published into `frames`, the buffer is cleared or
        // purged, or a local preview changes; the UI's presentation key reads
        // it and it is what feeds `Event::VideoFrame`.
        let frame_gen: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
        let preview: PreviewSlot = Arc::new(Mutex::new(None));
        let camera_preview = SelfView {
            slot: Arc::new(Mutex::new(None)),
            epoch: Arc::new(AtomicU64::new(0)),
        };
        let mic_level: MicLevel = Arc::new(AtomicU32::new(0));
        let aec_enabled = Arc::new(AtomicBool::new(aec_enabled));
        let ns_enabled = Arc::new(AtomicBool::new(ns_enabled));

        let thread_frames = Arc::clone(&frames);
        let thread_frame_gen = Arc::clone(&frame_gen);
        let thread_preview = Arc::clone(&preview);
        let thread_camera_preview = camera_preview.clone();
        let thread_mic_level = Arc::clone(&mic_level);
        let thread_aec_enabled = Arc::clone(&aec_enabled);
        let thread_ns_enabled = Arc::clone(&ns_enabled);
        let thread_hw_policy = Arc::clone(&hw_policy);
        let stopped = Arc::new(AtomicBool::new(false));
        let thread_stopped = Arc::clone(&stopped);
        let me = start.me.clone();
        // 8 MiB, not the default 2 MiB: 8 in-flight 32 KiB SCTP chunks
        // overflow 2 MiB (4 MiB passes), and this thread runs the str0m
        // receive path that carries them. See [`SESSION_THREAD_STACK_BYTES`]
        // for the measurement and the credit-window bound.
        std::thread::Builder::new()
            .name("zr-media".into())
            .stack_size(SESSION_THREAD_STACK_BYTES)
            .spawn(move || {
                // The thread's last act, whichever way `run` returns: the signal
                // the exit paths wait on. It is set *after* `run`, so a `true`
                // from `wait_stopped` means the camera shutdown already ran.
                run(
                    start,
                    command_rx,
                    event_tx,
                    thread_frames,
                    thread_frame_gen,
                    thread_preview,
                    thread_camera_preview,
                    thread_mic_level,
                    thread_aec_enabled,
                    thread_ns_enabled,
                    thread_hw_policy,
                );
                thread_stopped.store(true, Ordering::Release);
            })
            .expect("the media thread could not be started");

        Self {
            commands: command_tx,
            events: Arc::new(Mutex::new(Some(event_rx))),
            frames,
            frame_gen,
            preview,
            camera_preview: camera_preview.slot,
            mic_level,
            aec_enabled,
            ns_enabled,
            hw_policy,
            stopped,
            me,
            #[cfg(test)]
            sent: Arc::new(Mutex::new(Vec::new())),
            id: NEXT.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// This client's own participant id as the thread was started with it
    /// (see the `me` field).
    pub fn me(&self) -> &str {
        &self.me
    }

    /// The shared newest-frame-per-slot buffer. The UI clones this, not the
    /// frames inside it.
    pub fn frames(&self) -> Frames {
        Arc::clone(&self.frames)
    }

    /// The shared monotonic picture-generation counter: bumped whenever a new
    /// picture is published into [`frames`](Self::frames), the buffer is
    /// cleared/purged, or a local preview slot changes. The UI's presentation
    /// key reads it so a still meeting compares equal with no per-slot work.
    pub fn frame_gen(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.frame_gen)
    }

    /// The local share's preview slot. The UI clones this, not the frame inside
    /// it; the capture thread is the only writer, and the screen runtime clears
    /// the slot on every stop, loss and refused claim, so a stopped share leaves
    /// no picture on the Stage.
    pub fn preview(&self) -> PreviewSlot {
        Arc::clone(&self.preview)
    }

    /// The local camera's self-view slot. The UI clones this, not the frame
    /// inside it; the encode thread is the only writer and the media loop clears
    /// it whenever the camera stops producing, so a released camera leaves no
    /// frozen picture on the grid.
    pub fn camera_preview(&self) -> CameraPreviewSlot {
        Arc::clone(&self.camera_preview)
    }

    /// The dock's meter slot. The UI clones this, not the level inside it; the
    /// send thread is the only writer (`LevelTap::read` and `send_pass`'s mute
    /// gate), and a reader takes no lock.
    pub fn mic_level(&self) -> MicLevel {
        Arc::clone(&self.mic_level)
    }

    /// The settings screen's AEC toggle flag. The UI clones this to read the
    /// live state; a flip stores through set_aec_enabled.
    pub fn aec_enabled(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.aec_enabled)
    }

    /// Flip the settings screen's AEC toggle. A relaxed store on the UI
    /// thread: the send thread's wrapper polls the flag per audio frame, so
    /// the flip takes effect on the next frame with no channel round trip.
    pub fn set_aec_enabled(&self, on: bool) {
        self.aec_enabled.store(on, Ordering::Relaxed);
    }

    /// The settings screen's NS toggle flag, shared like the AEC flag.
    pub fn ns_enabled(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.ns_enabled)
    }

    /// Flip the settings screen's NS toggle (see set_aec_enabled).
    pub fn set_ns_enabled(&self, on: bool) {
        self.ns_enabled.store(on, Ordering::Relaxed);
    }

    /// The screen encoder's hardware-policy code, shared with the screen
    /// send loop. The settings screen reads the live choice back out of it
    /// with the settings module's choice_from_atomic.
    pub fn hw_policy(&self) -> HwPolicyAtomic {
        Arc::clone(&self.hw_policy)
    }

    /// Set the screen encoder's hardware policy. The code for the choice
    /// comes from a throwaway atomic the settings module builds, so this
    /// file never restates the code mapping.
    pub fn set_hw_encode(&self, choice: HwEncodeChoice) {
        let code = crate::settings::hw_policy_atomic(choice).load(Ordering::Relaxed);
        self.hw_policy.store(code, Ordering::Relaxed);
    }

    /// Ask the media thread to re-enumerate the machine's devices and answer
    /// with [`Event::Devices`]. Sent when the device modal opens and on Refresh.
    pub fn refresh_devices(&self) {
        self.send(Command::RefreshDevices);
    }

    /// Switch the microphone (the send thread's capture) to `sel`.
    pub fn switch_mic(&self, sel: DeviceSelection) {
        self.send(Command::SwitchMic(sel));
    }

    /// Switch the speaker (this loop's output) to `sel`.
    pub fn switch_speaker(&self, sel: DeviceSelection) {
        self.send(Command::SwitchSpeaker(sel));
    }

    /// Switch the camera to `sel`. A no-op on a camera this build cannot switch
    /// (the media loop answers with a notice either way).
    pub fn switch_camera(&self, sel: DeviceSelection) {
        self.send(Command::SwitchCamera(sel));
    }

    pub fn send(&self, command: Command) {
        #[cfg(test)]
        if let Ok(mut sent) = self.sent.lock() {
            sent.push(command.clone());
        }
        // A closed channel means the thread has exited, which a leave does on
        // purpose; a command after that is not an error.
        let _ = self.commands.send(command);
    }

    /// Every command this handle dispatched, in order. Test-only, so a UI test
    /// can assert the exact command a control produced without a media thread
    /// that outlives the assertion.
    #[cfg(test)]
    pub fn sent_commands(&self) -> Vec<Command> {
        self.sent
            .lock()
            .map(|sent| sent.clone())
            .unwrap_or_default()
    }

    /// Wait up to `bound` for the media thread to finish. `true` if it did.
    ///
    /// The thread sets this only after its camera shutdown has run, so a `true`
    /// means the device is closed. Both exit paths use it (F8): a leave and a
    /// Ctrl-C want the device released, and both stay bounded — a thread stuck in
    /// a `frame()` pull is detached by the camera's own bounded shutdown, and
    /// this returns `false` at the bound rather than waiting forever.
    pub fn wait_stopped(&self, bound: Duration) -> bool {
        let deadline = Instant::now() + bound;
        while !self.stopped.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        true
    }

    /// Take the event stream once, without iced. Same single-consumer rule as
    /// [`crate::net::Handle::take_events`].
    ///
    /// Test-only compatibility: the e2e harness (outside this change's file
    /// scope) names the old unbounded receiver type, so the bounded coalescing
    /// inbox is forwarded into one by a tiny pump thread. Production iced
    /// builds consume the bounded [`EventInbox`] stream directly through
    /// [`subscription`].
    #[cfg(test)]
    pub(crate) fn take_events(
        &self,
    ) -> Option<iced::futures::channel::mpsc::UnboundedReceiver<Event>> {
        let mut inbox = self.events.lock().expect("event receiver lock").take()?;
        let (tx, rx) = fmpsc::unbounded::<Event>();
        let _ = std::thread::Builder::new()
            .name("zr-event-test-pump".into())
            .spawn(move || {
                loop {
                    while let Some(event) = inbox.try_recv() {
                        if tx.unbounded_send(event).is_err() {
                            return;
                        }
                    }
                    if tx.is_closed() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
        Some(rx)
    }
}

/// The subscription the app installs while a meeting is open.
pub fn subscription(handle: &Handle) -> iced::Subscription<Event> {
    iced::Subscription::run_with(handle.clone(), listen)
}

fn listen(handle: &Handle) -> impl Stream<Item = Event> + use<> {
    crate::stream_once::take_or_spent(handle.events.lock().expect("event receiver lock").take())
}

/// The signaller the media thread uses: `openroom-client-core`'s typed HTTP client.
///
/// It lives in the app rather than in `openroom-client-media` because it is the
/// app's token and the app's transport policy: the media crate learns the SDP
/// through the `Signaller` seam and never reads the credential itself for the
/// offer (the room socket reads it once, in `seat`), and the offer is a blocking
/// call the UI thread must not make — so the app owns the client and hands the
/// media thread only the seam.
struct Http {
    api: Api<TcpTransport>,
    room: String,
    token: Secret,
    /// Any address on the server, for the local-candidate route. The HTTP port
    /// is enough — only the route matters, not the port.
    server: Option<SocketAddr>,
    /// Whether this signaller posts the offer as a *publisher* or a
    /// *subscriber*. The server reads `OfferBody::kind` and will not accept a
    /// `sendonly` m-line as anything but `"pub"`: a publisher offer sent as
    /// `"sub"` is answered as a subscriber one and carries no media (or is
    /// refused outright). The two roles are otherwise the same client.
    kind: OfferKind,
}

impl Signaller for Http {
    fn offer(
        &self,
        sdp: serde_json::Value,
        wanted: &[String],
        video_kinds: &[VideoKind],
    ) -> Result<serde_json::Value, String> {
        self.api
            .offer(
                &self.room,
                self.kind,
                &sdp,
                Some(wanted),
                video_kinds,
                &self.token,
            )
            .map_err(|e| e.to_string())
    }

    fn server(&self) -> Option<SocketAddr> {
        self.server
    }
}

/// A fresh subscriber signaller from the retained room/credential/base. Used
/// wherever a subscriber offer is rebuilt (Tier-1/Tier-2 rebuild, roster
/// change rebuild): the token is copied into a new `Secret` for the leg.
fn subscriber_signaller(token_plain: &str, base: &str, room: &str) -> Result<Http, String> {
    let transport = TcpTransport::parse(base).map_err(|e| e.to_string())?;
    Ok(Http {
        api: Api::new(transport),
        room: room.to_string(),
        token: Secret::new(token_plain.to_string()),
        server: route(base),
        kind: OfferKind::Sub,
    })
}

/// Minimum spacing between coalesced UI presentation nudges: 33 334 µs is a
/// true 30 Hz ceiling (33 000 µs would be 30.30 Hz).
const VIDEO_NUDGE_INTERVAL: Duration = Duration::from_micros(33_334);

/// Trailing 30 Hz coalescer for the hot picture sites (local preview
/// generation poll and decoded frame publish). A request is cheap and emits
/// nothing; `due` emits at most once per [`VIDEO_NUDGE_INTERVAL`] and keeps a
/// request pending until it is emitted, so the final frame of a burst is never
/// dropped and an idle loop never wakes the UI.
#[derive(Default)]
struct VideoNudge {
    pending: bool,
    last: Option<Instant>,
}

impl VideoNudge {
    /// Record that a frame/picture changed (cheap; no event emitted here).
    fn request(&mut self) {
        self.pending = true;
    }

    /// Whether a nudge is due now. Clears `pending` and advances `last` only
    /// when it returns true (and `pending` was set and the interval since the
    /// previous emit has elapsed, or none was emitted yet).
    fn due(&mut self, now: Instant) -> bool {
        if !self.pending {
            return false;
        }
        let ready = match self.last {
            Some(last) => now.saturating_duration_since(last) >= VIDEO_NUDGE_INTERVAL,
            None => true,
        };
        if !ready {
            return false;
        }
        self.pending = false;
        self.last = Some(now);
        true
    }

    /// Forget a pending request (used when an immediate nudge is emitted for
    /// a rare clear/purge event so it is not duplicated).
    fn clear_pending(&mut self) {
        self.pending = false;
    }
}

/// Bump the shared picture generation and wake the UI's presentation stream
/// (coalesced latest-wins): the UI wakes once per new picture and redraws
/// that picture, instead of keeping a per-vsync redraw pump armed.
fn note_video_frame(frame_gen: &AtomicU64, events: &EventSink) {
    let generation = frame_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    events.video_frame(generation);
}

/// The screen slot for `presenter`, if this client subscribes to them:
/// cameras are `0..publishers.len()` and the screen half follows in the same
/// order, so a presenter maps to `publishers.len() + index`. `None` when there
/// is no presenter or the presenter is not among the publishers.
fn resolve_stage_slot(publishers: &[String], presenter: Option<&str>) -> Option<usize> {
    let id = presenter?;
    publishers
        .iter()
        .position(|p| p.as_str() == id)
        .map(|i| publishers.len() + i)
}

/// Whether the published roster implies a different subscriber publisher list
/// than the one currently offered. Order is part of the subscriber offer's
/// contract (the SFU matches m-lines positionally), so any order change is a
/// difference too; name/speaking/chat changes that leave the id list alone do
/// not need a rebuild.
fn roster_differs(publishers: &[String], fresh: &[String]) -> bool {
    publishers != fresh
}

/// Whether a pending roster leaves no publisher to offer. A live subscriber
/// cannot be re-offered for an empty list (the SFU refuses it), so this is the
/// retire case, not a rebuild.
fn roster_rebuild_is_empty(pending: &Option<(Vec<String>, BTreeMap<String, String>)>) -> bool {
    pending.as_ref().is_some_and(|(pubs, _)| pubs.is_empty())
}

/// Whether this loop pass should run the pending roster rebuild: a receive
/// pipeline exists, a roster is pending, its debounce has elapsed, and any
/// failure backoff is over.
fn roster_rebuild_action(
    has_pipeline: bool,
    has_pending: bool,
    due: Option<Instant>,
    retry_after: Option<Instant>,
    now: Instant,
) -> bool {
    has_pipeline
        && has_pending
        && due.is_some_and(|due| now >= due)
        && retry_after.is_none_or(|after| now >= after)
}

/// The subscriber inputs a roster implies: everyone but this client, in roster
/// order, with the display names by participant id.
fn roster_publishers(roster: &[RosterEntry], me: &str) -> (Vec<String>, BTreeMap<String, String>) {
    let mut pubs = Vec::new();
    let mut names = BTreeMap::new();
    for member in roster.iter().filter(|m| m.participant_id != me) {
        pubs.push(member.participant_id.clone());
        names.insert(member.participant_id.clone(), member.name.clone());
    }
    (pubs, names)
}

/// Apply the Stage ranking to the pipeline's slots: cameras `Visible`, screens
/// `Hidden` except the presenter's, which is `Focused`. Called once at start and
/// whenever the presenter changes, so a decode squeeze demotes the cameras and
/// untouched screens before the Stage.
fn apply_priorities(
    pipeline: &mut Pipeline,
    cameras: usize,
    stage: Option<usize>,
    hidden: &[bool],
) {
    let slots = pipeline.slots().len();
    let mut prios = stage_priorities(cameras, slots.saturating_sub(cameras), stage);
    // The gallery page's demotion, overlaid last: a camera the page does not
    // show is Hidden whatever the Stage ranking said, so a presenter change
    // re-ranking the slots cannot bring an off-page camera back. The Stage is
    // a screen slot, past the cameras, so its Focused is untouched.
    for (slot, priority) in prios.iter_mut().enumerate() {
        if slot < cameras && hidden.get(slot).copied().unwrap_or(false) {
            *priority = Priority::Hidden;
        }
    }
    for (slot, priority) in prios.into_iter().enumerate() {
        pipeline.set_priority(slot, priority);
    }
}

/// Drop the screen half of the frame buffer, leaving the cameras alone. Called
/// when the presenter changes: the picture still in a screen slot is the last
/// decode of the share that just ended, and a re-share that has claimed the
/// Stage but not decoded yet would otherwise draw it again as if it were live.
/// Camera slots are `0..cameras`, screens `cameras..frames.len()`, the same
/// split the subscriber laid out.
fn purge_screen_slots(frames: &mut [Option<(u64, Arc<YuvFrame>)>], cameras: usize) -> bool {
    let mut purged = false;
    for cell in frames.iter_mut().skip(cameras) {
        if cell.is_some() {
            purged = true;
        }
        *cell = None;
    }
    purged
}

/// Drop the camera slot of every publisher the roster says has its camera off,
/// leaving the rest of the buffer (and this client's own slot) alone. Called on
/// every new presence snapshot: the picture still in a peer's camera slot is the
/// last decode before they switched, and a tile that keeps drawing it looks
/// live when it is not. Camera slots are `0..publishers.len()`, the same layout
/// the subscriber built.
fn purge_camera_slots(
    frames: &mut [Option<(u64, Arc<YuvFrame>)>],
    publishers: &[String],
    roster: &[RosterEntry],
    me: &str,
) -> bool {
    let mut purged = false;
    for (slot, publisher) in publishers.iter().enumerate() {
        // This client's own camera is reported through its own state, and its
        // self-view is not a decoded peer frame: never purge it here.
        if publisher == me {
            continue;
        }
        let off = roster
            .iter()
            .find(|entry| &entry.participant_id == publisher)
            .is_some_and(|entry| entry.camera_off);
        if off
            && let Some(cell) = frames.get_mut(slot)
            && cell.is_some()
        {
            *cell = None;
            purged = true;
        }
    }
    purged
}

/// An installed receive pipeline plus its transport-stats cache handle
/// (taken before the pipeline moves the subscriber, the FnF-4 shape). The
/// subscriber owns no data channels, so there is no channel inbox beside it.
type InstalledReceive = Result<(Pipeline, Arc<Mutex<TransportStats>>), (String, Http)>;

/// Build the receive half: connect the subscriber to `publishers` (in roster
/// order), wrap it in the pipeline and lay its slots out — rank the slots, size
/// the frame buffer to the slot layout, and tell the UI the layout.
///
/// The signaller is taken by value and handed back on error, so a deferred build
/// (see `run_inner`) can retry with the same token instead of losing it. Handing
/// the whole `Http` back in the error is the point — the retry reuses it — so the
/// error variant is deliberately not boxed.
#[allow(clippy::too_many_arguments, clippy::result_large_err)]
fn install_receive(
    signaller: Http,
    publishers: &[String],
    names: &std::collections::BTreeMap<String, String>,
    mix_rate: u32,
    mix_channels: u16,
    recorder: Option<openroom_client_media::record::Recorder>,
    events: &EventSink,
    frames: &Frames,
    frame_gen: &AtomicU64,
) -> InstalledReceive {
    let subscriber = match Subscriber::connect_with_screen(publishers, &signaller) {
        Ok(subscriber) => subscriber,
        Err(e) => return Err((e.to_string(), signaller)),
    };
    // The offer carries a `[Camera, Screen]` pair per publisher, so the slots
    // are twice the publishers: cameras first, then one screen each. The frame
    // buffer must match, or a screen's picture would land in a camera tile.
    // Captured before Pipeline::new moves the subscriber: the shared
    // transport-stats handle the media loop polls at the feeder (FnF-4).
    let transport_handle = subscriber.transport_stats_handle();
    let slot_count = subscriber.slots().len();
    let mut pipeline = match Pipeline::new(subscriber, mix_rate, mix_channels, budget_cores()) {
        Ok(pipeline) => pipeline,
        Err(e) => return Err((e.to_string(), signaller)),
    }
    .with_jitter(jitter_config())
    .with_recorder(recorder);
    if let Some(ms) = lead_override_ms() {
        tracing::warn!(
            lead_ms = ms,
            "device-side lead pinned by OPENROOM_AUDIO_LEAD_MS (measurement)"
        );
        pipeline = pipeline.with_lead_ms(ms);
    }
    if let Some(pressure) = governor_pin() {
        tracing::warn!(
            pressure,
            "governor pinned by OPENROOM_GOVERNOR_PIN (measurement)"
        );
        pipeline.pin_governor(pressure);
    }
    // The screen-share ranking: cameras are `Visible` and every screen is
    // `Hidden` until the seat names a presenter, which promotes that screen to
    // the Stage (`Focused`). Set before the first frame so a screen never decodes
    // at full cost on speculation.
    // No camera is page-hidden at install: the UI syncs its first page when
    // the Layout event below lands.
    apply_priorities(&mut pipeline, publishers.len(), None, &[]);
    // Tell the UI the slot layout once, so it can separate the camera grid from
    // the Stage and map a presenter id to its screen slot.
    events.send(Event::Layout(Layout {
        publishers: publishers.to_vec(),
        names: names.clone(),
    }));
    // One slot per m-line, in offer order: the cameras, then the screens.
    if let Ok(mut f) = frames.lock() {
        f.clear();
        f.resize(slot_count, None);
    } else {
        return Err(("the frame buffer was poisoned".to_string(), signaller));
    }
    // The buffer was just cleared: bump the shared generation and wake the UI
    // so it redraws placeholders for the new layout instead of old pictures.
    note_video_frame(frame_gen, events);
    Ok((pipeline, transport_handle))
}

/// One estimator sample from two snapshots (W2-L16): the decode gaps and
/// errors accrued since the previous snapshot, and the worst audio jitter
/// p95 across slots now. Pure, so the delta arithmetic is unit-testable
/// without a pipeline; the loop keeps the previous Stats and calls this
/// every second snapshot.
fn quality_sample(
    prev: &Stats,
    cur: &Stats,
    connected: bool,
    rtt_ms: Option<f32>,
    loss_pct: Option<f32>,
) -> NetSample {
    let jitter_p95_ms = cur
        .slots
        .iter()
        .filter_map(|slot| slot.audio.as_ref())
        .map(|audio| audio.jitter.jitter_p95_ms)
        .fold(0.0_f64, f64::max) as f32;
    NetSample {
        connected,
        gaps_delta: cur.report.gaps.saturating_sub(prev.report.gaps),
        errors_delta: (cur.report.video_errors() + cur.report.audio_errors())
            .saturating_sub(prev.report.video_errors() + prev.report.audio_errors()),
        jitter_p95_ms,
        rtt_ms,
        loss_pct,
    }
}

/// Combine the subscriber and publisher transport caches into the two
/// numbers the classifier and chip consume (FnF-4): the worst (max) RTT
/// and the worst windowed loss percent across whichever legs have data.
/// Fractions are converted here (x100) and sanitised: non-finite or
/// out-of-range fractions and negative/non-finite RTTs are unknown, never
/// evidence. Pure, so the combination policy is unit-testable.
fn combined_transport_metrics(
    subscriber: Option<&TransportStats>,
    publisher: Option<&TransportStats>,
) -> (Option<f32>, Option<f32>) {
    let mut rtt_ms: Option<f32> = None;
    let mut loss_pct: Option<f32> = None;
    for leg in [subscriber, publisher].into_iter().flatten() {
        if let Some(v) = leg.rtt_ms.filter(|v| v.is_finite() && *v >= 0.0) {
            rtt_ms = Some(rtt_ms.map_or(v, |cur| cur.max(v)));
        }
        for fraction in [leg.ingress_loss_fraction, leg.egress_loss_fraction] {
            if let Some(v) = fraction.filter(|v| v.is_finite()) {
                let pct = v.clamp(0.0, 1.0) * 100.0;
                loss_pct = Some(loss_pct.map_or(pct, |cur| cur.max(pct)));
            }
        }
    }
    (rtt_ms, loss_pct)
}

/// A small code for a reconnect state, for transition detection in the loop
/// (W2-L16): the loop compares codes rather than naming every arm inline.
fn reconnect_state_code(state: ReconnectState) -> u8 {
    match state {
        ReconnectState::Connected => 0,
        ReconnectState::IceRestarting { .. } => 1,
        ReconnectState::Reconnecting { .. } => 2,
        ReconnectState::Failed { .. } => 3,
        ReconnectState::Cancelled => 4,
    }
}

/// Tier1 subscriber rebuild (W2-L16): a fresh-offer subscriber from the
/// inputs retained before the first signaller was consumed (token copy,
/// publisher list, room and base), ranked with the Stage/gallery state the
/// loop currently holds. The publisher and seat are untouched.
#[allow(clippy::too_many_arguments)]
fn rebuild_subscriber(
    sub_rebuild: &(String, Vec<String>, String, String),
    names: &std::collections::BTreeMap<String, String>,
    mix_rate: u32,
    mix_channels: u16,
    recorder: Option<openroom_client_media::record::Recorder>,
    events: &EventSink,
    frames: &Frames,
    frame_gen: &AtomicU64,
    last_stage_slot: Option<usize>,
    hidden_cameras: &[bool],
) -> Result<(Pipeline, SharedTransportStats), String> {
    let (token_plain, publishers, room, base) = sub_rebuild;
    if publishers.is_empty() {
        return Err("no publishers to subscribe to".to_string());
    }
    let signaller = subscriber_signaller(token_plain, base, room)?;
    let (mut pipeline, transport_handle) = install_receive(
        signaller,
        publishers,
        names,
        mix_rate,
        mix_channels,
        recorder,
        events,
        frames,
        frame_gen,
    )
    .map_err(|(message, _signaller)| message)?;
    apply_priorities(
        &mut pipeline,
        publishers.len(),
        last_stage_slot,
        hidden_cameras,
    );
    if let Some(slot) = last_stage_slot {
        pipeline.request_keyframe(slot);
    }
    Ok((pipeline, transport_handle))
}

/// Why a Tier-2 seat reopen stopped, kept apart so the caller can tell a
/// removal (never retry) from a stale credential the gate forbids
/// refreshing and from an ordinary failure the reconnect budget may retry.
#[derive(Debug)]
pub(crate) enum ReopenError {
    /// The credential is unknown to the server and re-joining is disabled.
    StaleCredential401,
    /// The server states this credential was removed by the host.
    TerminalRemoved,
    /// The server refused in a way retrying the same attempt cannot fix.
    Terminal(String),
    /// Nothing was decided, or the server failed: the budget may retry.
    Retryable(String),
}

/// The server's sentence for a classified join refusal.
fn join_failure_sentence(failure: &JoinFailure) -> String {
    match failure {
        JoinFailure::WrongRoomOrPassword { server_says }
        | JoinFailure::Locked { server_says }
        | JoinFailure::Full { server_says }
        | JoinFailure::RateLimited { server_says }
        | JoinFailure::AtCapacity { server_says }
        | JoinFailure::InvalidInput { server_says }
        | JoinFailure::Refused { server_says } => server_says.clone(),
        JoinFailure::Server {
            status,
            server_says,
        } => format!("HTTP {status}: {server_says}"),
        JoinFailure::Ended => "the room has ended".to_string(),
        JoinFailure::Removed => "removed from this room by the host".to_string(),
        JoinFailure::Disconnected => {
            "the socket closed after the credential was redeemed".to_string()
        }
        JoinFailure::Network(sentence) => sentence.clone(),
    }
}

/// Reopen the seat, refreshing a stale credential by re-joining when the
/// server has forgotten the old one.
///
/// A plain reopen goes first, so a half-open socket whose seat survives
/// keeps its identity: the returned id is then `old_id`, the caller's own
/// word for it, because a `Seat` exposes no accessor for the `Joined` id
/// it learns asynchronously. Only the stale-credential refusal (HTTP 401
/// naming an unknown credential) may spend a re-join, presenting the old
/// token so a removal stays a removal instead of becoming a stranger. A
/// removal stated on the first socket or at the join is `TerminalRemoved`
/// and is never retried; every refusal on the fresh seat is terminal for
/// this attempt, and transport failures stay retryable. Neither the token
/// nor the passcode is ever logged here.
#[allow(clippy::too_many_arguments)] // one value per wire input, mirrors rebuild_subscriber
pub(crate) fn reopen_seat_with_rejoin(
    base: &str,
    room: &str,
    display_name: &str,
    passcode: &str,
    old_id: &str,
    old_token: &str,
    allow_rejoin: bool,
) -> Result<(String, String, Seat), ReopenError> {
    match Seat::open(base, room, &Secret::new(old_token.to_string())) {
        Ok(seat) => return Ok((old_id.to_string(), old_token.to_string(), seat)),
        Err(SeatError::Refused {
            status: 403,
            reason,
        }) if reason.contains("removed from this room by the host") => {
            return Err(ReopenError::TerminalRemoved);
        }
        Err(SeatError::Refused {
            status: 401,
            reason,
        }) if reason.contains("unknown participant credential") => {
            if !allow_rejoin {
                return Err(ReopenError::StaleCredential401);
            }
        }
        Err(SeatError::Refused { status, reason }) => {
            return Err(ReopenError::Terminal(format!("HTTP {status}: {reason}")));
        }
        Err(error) => return Err(ReopenError::Retryable(error.to_string())),
    }
    let transport = TcpTransport::parse(base).map_err(|e| ReopenError::Retryable(e.to_string()))?;
    let issued = Api::new(transport)
        .join(
            room,
            &JoinRoom {
                display_name: display_name.to_string(),
                passcode: passcode.to_string(),
                token: Some(old_token.to_string()),
                transition_token: None,
            },
        )
        .map_err(|error| match error {
            ApiError::Refused(JoinFailure::Removed) => ReopenError::TerminalRemoved,
            ApiError::Refused(failure) if failure.is_retryable() => {
                ReopenError::Retryable(join_failure_sentence(&failure))
            }
            ApiError::Refused(failure) => ReopenError::Terminal(join_failure_sentence(&failure)),
            other => ReopenError::Retryable(other.to_string()),
        })?;
    match Seat::open(base, room, &Secret::new(issued.token.clone())) {
        Ok(seat) => Ok((issued.participant_id.clone(), issued.token.clone(), seat)),
        Err(SeatError::Refused { status, reason }) => {
            Err(ReopenError::Terminal(format!("HTTP {status}: {reason}")))
        }
        Err(error) => Err(ReopenError::Retryable(error.to_string())),
    }
}

/// Run one breakout control-plane call on the media thread and surface a
/// refusal as a [`Event::BreakoutError`]. A success needs no event of its own:
/// the server's room-socket fan-out is the authoritative state, and the UI
/// already listens for it.
fn run_breakout_action(
    api: &Api<TcpTransport>,
    events: &EventSink,
    room: &str,
    token_plain: &str,
    action: BreakoutAction,
) {
    let token = Secret::new(token_plain.to_string());
    let result: Result<(), ApiError> = match action {
        BreakoutAction::Refresh => api.breakout_status(room, &token).map(|_| ()),
        BreakoutAction::Open(request) => api.breakout_open(room, &token, &request).map(|_| ()),
        BreakoutAction::Move {
            participant_id,
            room_index,
        } => api
            .breakout_move(
                room,
                &token,
                &openroom_proto::breakout::BreakoutMoveRequest {
                    participant_id,
                    room_index,
                },
            )
            .map(|_| ()),
        BreakoutAction::Join { room_index } => api
            .breakout_join(
                room,
                &token,
                &openroom_proto::breakout::BreakoutJoinRequest { room_index },
            )
            .map(|_| ()),
        BreakoutAction::Announce(text) => api.breakout_announce(room, &token, &text),
        BreakoutAction::Help => api.breakout_help(room, &token),
        BreakoutAction::Extend(added_secs) => {
            api.breakout_extend(room, &token, added_secs).map(|_| ())
        }
        BreakoutAction::Close { countdown_secs } => {
            api.breakout_close(room, &token, countdown_secs).map(|_| ())
        }
    };
    if let Err(error) = result {
        tracing::warn!(room, error = %error, "breakout action refused");
        events.send(Event::BreakoutError(error.to_string()));
    }
}

/// The self-view state the media loop threads through: the slot the UI reads
/// and the stop epoch the encode thread stamps its frames with. Kept as one
/// value so the loop's already-wide signatures stay one argument shorter.
#[derive(Clone)]
struct SelfView {
    slot: CameraPreviewSlot,
    epoch: Arc<AtomicU64>,
}

#[allow(clippy::too_many_arguments)] // thread-lifetime bundle, mirrors run_inner
fn run(
    start: Start,
    commands: Receiver<Command>,
    events: EventSink,
    frames: Frames,
    frame_gen: Arc<AtomicU64>,
    preview: PreviewSlot,
    camera_preview: SelfView,
    mic_level: MicLevel,
    aec_enabled: Arc<AtomicBool>,
    ns_enabled: Arc<AtomicBool>,
    hw_policy: HwPolicyAtomic,
) {
    let removed = match run_inner(
        start,
        &commands,
        &events,
        &frames,
        &frame_gen,
        &preview,
        &camera_preview,
        mic_level,
        aec_enabled,
        ns_enabled,
        hw_policy,
    ) {
        Ok(removed) => removed,
        Err(message) => {
            tracing::error!(error = %message, "the media thread could not start or continue");
            events.send(Event::Failed(message));
            false
        }
    };
    if removed {
        // A host removed this member, so the session ended as a removal, not a
        // plain end: the screen names the cause instead of the generic
        // "session ended" notice.
        events.send(Event::Removed);
    } else {
        events.send(Event::Ended);
    }
}

#[allow(clippy::too_many_arguments)] // thread-lifetime bundle, mirrors run
fn run_inner(
    start: Start,
    commands: &Receiver<Command>,
    events: &EventSink,
    frames: &Frames,
    frame_gen: &Arc<AtomicU64>,
    preview: &PreviewSlot,
    camera_preview: &SelfView,
    mic_level: MicLevel,
    aec_enabled: Arc<AtomicBool>,
    ns_enabled: Arc<AtomicBool>,
    hw_policy: HwPolicyAtomic,
) -> Result<bool, String> {
    // The token has exactly one owner: it moves into the signaller, which is the
    // only thing that puts it on the wire. A copy would be a second place to leak
    // from, which is why `Secret` is not `Clone`.
    let Start {
        base,
        room,
        mut me,
        token,
        display_name,
        passcode,
        cam,
        initial_mic_muted,
        mic_device,
        speaker_device,
        camera_device,
        camera_source_override,
        publish_override,
    } = start;

    // W2-L16 rebuild inputs, retained before anything consumes the token,
    // the room or the base: a Tier1/Tier2 rebuild re-derives the subscriber
    // signaller, the seat and the publisher from these copies (the token
    // copy follows the existing expose-and-rewrap pattern; Secret itself
    // still has exactly one wire owner at a time).
    let mut token_plain = token.expose().to_string();
    let base_retained = base.clone();
    let room_retained = room.clone();
    // Beside the token: a Tier-2 re-join after an eviction is built from
    // these, and like the token copy they are never logged.
    let display_name_retained = display_name;
    let passcode_retained = passcode;

    let transport = TcpTransport::parse(&base).map_err(|e| e.to_string())?;
    let api = Api::new(transport);

    // The room socket is the seat: `POST /join` only minted a ticket, and until
    // this socket attaches the roster and every offer are refused with 403.
    // Held for the life of the meeting; dropping it leaves the room.
    // Mutable (W2-L16): a Tier2 rebuild reopens a dead seat and swaps the
    // signal arcs below for the fresh session's.
    let mut seat = Seat::open(&base, &room, &token).map_err(|e| e.to_string())?;
    // The room's microphone rules, read off the seat's socket by its reader.
    // The send path follows them (host-mute compliance, both mute modes), so a
    // host mute reaches the capture, not only the server's gate.
    let mut mic_signals = seat.mic();
    // The room's screen-share state, for the Stage and its present/absent banner.
    let mut share_signals = seat.share();
    // The room's live presence (roster, chat, hand), polled below for the UI.
    let mut presence_signals = seat.presence();
    // The breakout frames (tree state, snapshot, move directives, host
    // announcements and help alerts), polled on the same cadence.
    let mut breakout_signals = seat.breakout();
    // The socket's write half, for reporting this client's own hand and chat.
    // Cloned into the send path below for the microphone reports, so this copy is
    // free to keep here and drive from the loop.
    let mut outbox = seat.outbox();

    let roster = api
        .roster(&room, &token)
        .map_err(|e| format!("cannot read the room's roster: {e}"))?;
    // Everyone but us, in roster order. The order is the contract: the SFU
    // answers a `[Camera, Screen]` pair of video m-lines per name, in this
    // order, and `slot` indexes the camera (and audio) half of it. The names
    // travel with them so the Stage bar can say who is sharing rather than
    // showing the participant id it keys the layouts by.
    let (mut publishers, mut names) = roster_publishers(&roster.members, &me);
    // An empty list is not an error: a host who has just created a room is the
    // only member, and a subscriber cannot offer a session with no publishers
    // (the SFU fixes a subscriber's routes at accept and this client does not
    // renegotiate). The receive half is built below, deferred by the loop until
    // the first guest appears.

    // "Record everything" (spec 2.3): off unless OPENROOM_RECORD is set. When it is, the
    // taps write the receive stages, the send path's pre-encode signal, the
    // received RTP payloads and an offline reference decode, under OPENROOM_RECORD_DIR
    // (a git-ignored openroom-ear/ path). Created before the publisher so the send path
    // can tap into the same recorder.
    let recorder = openroom_client_media::record::Recorder::from_env();
    if let Some(r) = &recorder {
        // The measurement exit path calls `process::exit`, which skips this
        // thread's tail; register the finalizer so the taps and the offline
        // reference are still written. A normal exit finalizes here anyway.
        openroom_client_media::record::install_exit_hook(r.clone());
        tracing::warn!(dir = %r.dir().display(), "record mode on (OPENROOM_RECORD)");
    }

    // The speaker, or the null sink. Opened *before* the publisher so the output
    // device's own reported buffer delay can be added to the capture delay when
    // the send path is aligned (F2) — and, as before, *before* the pipeline so
    // the mixer runs at the device's own rate and width instead of resampling
    // the sum downstream.
    // The lobby's speaker pick is honoured from the first block: a specific
    // device is opened on it (with the built-in fallback to the system default
    // and then a null sink), while the default pick keeps the untouched
    // `open_playback` path so no notice is raised for the common case.
    let (mut playback, speaker_effective, speaker_fallback) = if speaker_device.is_default() {
        (open_playback(), DeviceSelection::Default, None)
    } else {
        let switched = build_switched_playback(&speaker_device, false);
        (switched.device, switched.effective, switched.fallback)
    };
    if let Some(reason) = speaker_fallback {
        events.send(Event::DeviceNotice {
            kind: DeviceKind::Speaker,
            reason,
            selection: Some(speaker_effective.clone()),
        });
    }
    // Mutable: a live speaker switch reopens the device and retargets the mixer.
    let mut mix_rate = playback.sample_rate();
    let mut mix_channels = playback.channels();
    // The speaker pick in force, so a lost output device reopens the same one
    // (or the OS default) without a round-trip to the UI. It is the selection
    // that actually opened, not the one asked for: a pick that fell back to the
    // system default must not be remembered as if it had landed.
    let mut speaker_sel = speaker_effective;
    // The pick a speaker-loss reopen was last attempted for, so an unmixable
    // reopen is not retried every pass (see [`reopen_now`]).
    let mut speaker_reopen_for: Option<DeviceSelection> = None;
    // The speaker's own buffer delay is a live number the send thread needs and
    // cannot read; the loop publishes it here, and `send_pass` adds the capture
    // delay to it each pass. Reading it once at open is the bug that logged
    // `aec_dev_delay_ms=0.0`.
    let output_delay = Arc::new(AtomicU64::new(playback.output_delay_us()));

    // The screen source this meeting can offer, once: an explicit `OPENROOM_SCREEN`,
    // or the real Windows display on a `screen-wgc` build. `None` means the
    // build cannot capture, so no screen m-line is offered.
    let screen_source = crate::screen::source_from_env();

    // Whether this meeting publishes at all, the screen offer that goes with it
    // and the dock's first reply, decided together so they cannot drift: a
    // screen source makes an unset `OPENROOM_PUBLISH` select the product publisher,
    // which is what tags the Screen m-line the control then backs. The camera
    // and the video thread are only started when there is a session to send
    // into.
    // The Start seam replaces the environment only when a caller set it;
    // the app never does, so a shipped meeting reads it exactly as before.
    let env_publish = match publish_override {
        Some(mode) => Some(mode),
        None => publish_mode()?,
    };
    let (publish, screen_offer, first_screen_reply) = meeting_offer(env_publish, screen_source);
    // Whether the publisher leg carries media. A data-only publisher (the
    // always-up leg when there is nothing to send) has no capture cadence, so
    // the receive wait stays the long one and no video encoder is started.
    let media_publisher = publish
        .as_ref()
        .is_some_and(|mode| !matches!(mode, Publish::DataOnly));

    // The camera: one supervisor on its own thread, built with the meeting's
    // initial on/off state *before* its worker starts, so a meeting that begins
    // camera-off never opens the device. `None` when no source is configured —
    // the headless build's default — and then the dock shows no camera control,
    // the way a publisher without a microphone shows no mic control.
    let camera_source = camera_source_override.unwrap_or_else(crate::camera::source_from_env);
    let mut camera = Camera::start_selected(camera_source, cam, &camera_device);
    if let Some(c) = &camera {
        // The first reply, so the dock shows its control immediately rather than
        // only after the first transition.
        events.send(Event::Camera(camera_reply(c)));
        tracing::info!(
            source = ?camera_source,
            enabled = c.is_enabled(),
            state = ?c.state(),
            "camera supervisor started"
        );
    }

    // The room learns this client's camera state once, at the start: a meeting
    // joined with the camera already off sends no `SetCamEnabled`, so without
    // this the roster would keep `camera_off` false and remote viewers would
    // keep their last frame. A camera that never opened (no source configured)
    // is reported off for the same reason.
    //
    // The join report also carries a microphone flag, so seed the lobby's
    // answer — but only if the room has not stated ours yet: `Joined` is the
    // room's word and can carry a host mute, which a stale answer would spend.
    mic_signals.seed_local_mic_muted(initial_mic_muted);
    let camera_off_at_join = camera.as_ref().is_none_or(|c| !c.is_enabled());
    outbox.set_camera_off(camera_off_at_join);
    // What the room was told, so a supervisor transition only reports a change.
    let mut camera_reported_off = Some(camera_off_at_join);

    // A measurement run can also publish, through the same SFU and the same
    // audio path the product will use. The publisher's offer needs its own
    // signaller — the subscriber's consumes the token — so the token is copied
    // into a fresh `Secret` before it moves, exactly as `start_media` does.
    //
    // The video send path (Step 4) is a second thread beside the audio one: the
    // camera's frames are encoded here, the encoded access units cross a bounded
    // queue, and only the audio thread touches the RTP session. Declared before
    // the publisher so it is dropped *after* it: the publisher's stop joins the
    // audio thread and releases its slot clone first, and the receiver inside
    // the slot is dropped only when this local goes.
    let mut video_send: Option<VideoSend> = None;
    let mut video_rx_slot: Option<VideoRxSlot> = None;
    // The video send path exists only when the publisher can carry video: a
    // data-only publisher offers no media m-lines, so `media_publisher` is
    // false and the encoder thread never starts for it.
    let video_offer: Option<Arc<AtomicU64>> = match (&publish, &camera) {
        (Some(_), Some(c)) if media_publisher && video_enabled() => {
            // The keyframe mask is shared with the publisher *before* its offer,
            // so an incoming PLI can be folded in from the first packet.
            let pli = Arc::new(AtomicU64::new(0));
            let (tx, rx) = mpsc::sync_channel::<VideoPacket>(VIDEO_QUEUE_CAP);
            match VideoSend::start(VideoSetup {
                reader: c.reader(),
                pli: Arc::clone(&pli),
                honour_pli: pli_enabled(),
                governed: governor_enabled(),
                tx,
                camera_preview: Arc::clone(&camera_preview.slot),
                preview_epoch: Arc::clone(&camera_preview.epoch),
            }) {
                Ok(v) => {
                    tracing::info!(fps = VIDEO_FPS, "video send thread started");
                    video_send = Some(v);
                    video_rx_slot = Some(Arc::new(Mutex::new(Some(rx))));
                    Some(pli)
                }
                // Video is best-effort: an encoder that cannot be built on this
                // host leaves an audio-only publisher, never a failed meeting.
                Err(e) => {
                    tracing::warn!(error = %e, "video disabled for this meeting");
                    None
                }
            }
        }
        _ => None,
    };

    // W2-L16: the publisher rebuild inputs retained before the first start
    // consumes them. The mode clones cheaply; the screen offer's parts are
    // both Arcs (the PLI mask and the open factory), so a rebuild re-offers
    // the same screen m-line from fresh clones. The video packet receiver is
    // retained in the media-loop slot (video_rx_slot), so a rebuilt
    // publisher re-binds the same receiver from a fresh clone; it stays
    // single-consumer because the mutex serialises the bounded drain and a
    // generation is joined before the next attaches. The camera PLI mask is
    // retained the same way (video_offer cloned before it moves into the
    // first setup below), so a rebuild re-offers the identical camera m-line
    // with the mask the still-running encoder thread reads.
    let publish_retained = publish.clone();
    let video_offer_retained = video_offer.clone();
    let screen_offer_retained = screen_offer.as_ref().map(|offer| ScreenOffer {
        pli: Arc::clone(&offer.pli),
        open: Arc::clone(&offer.open),
    });

    // The audio send path on its own thread (Step 4 safety): the device and the
    // offer come up on that thread, and `start` waits for both so a failure is
    // still this meeting's to report. `publish` is always `Some` now (a
    // data-only publisher when there is nothing to send), so the `None` arm is
    // only the impossible empty case, kept for the type.
    // FnF-4 transport-stats caches: the publisher cache is created once
    // here and shared into every SendSetup (the initial start and any
    // Tier-2 restart reuse the same Arc); the subscriber handle is
    // captured at each install_receive. Both are polled by the feeder at
    // 1 Hz. Declared here, before the first publisher start and first
    // install, though the estimator itself is created further below.
    let pub_stats: Arc<Mutex<TransportStats>> = Arc::new(Mutex::new(TransportStats::default()));
    let mut sub_stats: Option<Arc<Mutex<TransportStats>>> = None;
    // Data-channel readiness of the publisher leg: the send thread reports
    // it (through its setup) and this loop emits the snapshot. The
    // subscriber leg has no data channels to report.
    let channel_ready: ChannelReadyState = Arc::new(Mutex::new([false; 3]));
    let mut publisher = match publish {
        None => None,
        Some(mode) => Some(AudioSend::start(
            mode,
            SendSetup {
                base: base.clone(),
                room: room.clone(),
                token: Secret::new(token_plain.clone()),
                output_delay: Arc::clone(&output_delay),
                recorder: recorder.clone(),
                events: events.clone(),
                mic_signals: Arc::clone(&mic_signals),
                outbox: outbox.clone(),
                video: video_offer,
                me: me.clone(),
                screen: screen_offer,
                preview: Arc::clone(preview),
                mic_level: Arc::clone(&mic_level),
                mic_sel: mic_device.clone(),
                initial_mic_muted,
                aec_enabled: Arc::clone(&aec_enabled),
                ns_enabled: Arc::clone(&ns_enabled),
                hw_policy: Arc::clone(&hw_policy),
                transport_stats: Arc::clone(&pub_stats),
                channel_ready: Arc::clone(&channel_ready),
            },
            video_rx_slot.clone(),
        )?),
    };
    // The dock's share control, from the first tick the way the camera's is.
    events.send(Event::Screen(first_screen_reply));

    // The receive half: the signaller, the subscriber and the pipeline. It is
    // built now when the roster already names a publisher, and deferred by the
    // loop when this client is alone — a client that has just created a room is
    // the only member, and an offer with no publishers is refused (`NoPublishers`,
    // or `NoChanges`). Holding the signaller keeps the token alive so the loop can
    // build the same session the moment a guest appears.
    // W2-L16: the subscriber rebuild inputs (token copy, publishers, room,
    // base), retained before install_receive consumes the signaller below
    // and kept in step whenever the publisher list is rebuilt (the deferred
    // build). Tier1/Tier2 rebuilds construct a fresh Http from these.
    let mut sub_rebuild: Option<(String, Vec<String>, String, String)> = Some((
        token_plain.clone(),
        publishers.clone(),
        room_retained.clone(),
        base_retained.clone(),
    ));
    let mut sub_pending: Option<Http> = Some(Http {
        api,
        room,
        token,
        server: route(&base),
        kind: OfferKind::Sub,
    });
    let mut pipeline: Option<Pipeline> = if publishers.is_empty() {
        tracing::info!(
            "only this client is in the room; the receive pipeline is deferred until a participant joins"
        );
        None
    } else {
        let signaller = sub_pending
            .take()
            .expect("the pending signaller is set just above");
        match install_receive(
            signaller,
            &publishers,
            &names,
            mix_rate,
            mix_channels,
            recorder.clone(),
            events,
            frames,
            frame_gen,
        ) {
            Ok((receive, handle)) => {
                sub_stats = Some(handle);
                Some(receive)
            }
            Err((message, _)) => return Err(message),
        }
    };
    // The roster a deferred receive build last failed with, and when to retry it,
    // so a transient failure is retried without waiting for another message.
    let mut sub_retry: Option<(
        Vec<String>,
        std::collections::BTreeMap<String, String>,
        Instant,
    )> = None;
    // A roster change while a subscriber pipeline is live (late join, rejoin
    // with a new id): the latest desired (publishers, names), its debounce
    // deadline and any failure retry deadline. Latest roster always wins.
    let mut pending_roster: Option<(Vec<String>, BTreeMap<String, String>)> = None;
    let mut roster_rebuild_due: Option<Instant> = None;
    let mut roster_retry_after: Option<Instant> = None;
    // The preview generations last seen by the loop's poll, so a local share
    // or self-view picture change bumps the shared frame generation and wakes
    // the UI without waiting for a decode.
    let mut last_preview_seen: (Option<u64>, Option<u64>) = (None, None);
    // The 30 Hz presentation-nudge coalescer: the preview poll and the decoded
    // frame publish only mark it pending; the loop emits at most one bump per
    // interval and always flushes the last pending picture on a later pass.
    let mut video_nudge = VideoNudge::default();

    let mut generation: u64 = 0;
    let mut last_snapshot = Instant::now();
    let mut last_load = Instant::now();
    let mut last_audio_log = Instant::now();
    let mut last_cpu = thread_ticks();
    // The measurement-only mic driver, and the last verb it applied, so a file
    // that keeps saying `unmute` is one action rather than one per poll.
    let mic_control = mic_control_path();
    let mut last_mic_poll = Instant::now();
    let mut mic_control_applied: Option<bool> = None;
    // The measurement-only camera driver, on the same reasoning.
    let camera_control = camera_control_path();
    let mut last_camera_poll = Instant::now();
    let mut camera_control_applied: Option<bool> = None;
    // The measurement-only screen driver, on the same reasoning.
    let screen_control = screen_control_path();
    let mut last_screen_poll = Instant::now();
    let mut screen_control_applied: Option<bool> = None;

    // The share state the UI was last told, the Stage slot the priorities were
    // last set for, and the poll clock. A presenter change re-ranks the slots and
    // re-announces the Stage without a message per tick.
    let mut last_share = ShareState::default();
    let mut share_seen = false;
    let mut last_stage_slot: Option<usize> = None;
    // The gallery page's hidden cameras, by camera slot: what the UI last
    // asked for via Command::Priority, kept in the loop so a presenter
    // re-rank overlays it instead of resurrecting off-page cameras. Rebuilt
    // wherever the publisher list is rebuilt.
    let mut hidden_cameras: Vec<bool> = vec![false; publishers.len()];
    let mut last_share_poll = Instant::now();
    // The current presenter episode's no-picture recovery state: when the
    // promoted slot was first seen empty, when its keyframe was last asked
    // for, and whether the ten-second warning already fired. All three reset
    // when the Stage slot changes and when a picture lands in the slot.
    let mut presenter_since: Option<Instant> = None;
    let mut last_presenter_keyframe_ask: Option<Instant> = None;
    let mut presenter_no_picture_warned = false;

    // The presence the UI was last told, the seat's version it was built from,
    // and the poll clock. A whole snapshot is cloned and sent only when the
    // version moved, so a quiet room costs nothing on the media thread.
    let mut last_room: Option<RoomState> = None;
    let mut last_room_version = 0u64;
    let mut last_presence_poll = Instant::now();
    let mut last_breakout_version = 0u64;
    let mut last_breakout_poll = Instant::now();
    // The active-speaker detector: this client's own microphone level, sampled
    // and smoothed, reported to the room only when the derived flag changes.
    let mut last_speaking_poll = Instant::now();
    let mut speaking = false;
    let mut speaking_until = Instant::now();
    // The user's own mute choice, mirrored from the command the loop already
    // applies to the publisher. The speaking detector needs it to drop the flag
    // the instant the mic is muted rather than ride out the hold.
    let mut self_muted = initial_mic_muted;
    // The microphone pick in force, mirrored from SwitchMic so a Tier2
    // publisher rebuild opens the device the participant last chose.
    let mut mic_sel_current = mic_device.clone();
    // The display the live share captures, mirrored from SetScreen so a
    // Tier2 rebuild can re-offer a share this client was presenting.
    let mut last_share_target = CaptureTarget::Primary;

    // W2-L16 reconnect state machine and network-quality estimator. The SM
    // is tick-driven from the loop (timestamp-based, never a sleep across a
    // backoff); the estimator is fed from the snapshot cadence below.
    let loop_start = Instant::now();
    let mut sm = ReconnectSm::new(
        ReconnectPolicy::default(),
        (publishers.len() as u64) ^ 0x9E37_79B9_7F4A_7C15,
    );
    let mut estimator = Estimator::new();
    let mut prev_stats: Option<Stats> = None;
    // FnF-6 decode telemetry: a baseline separate from the estimator's
    // prev_stats (updated on the >=10 s emit cadence, not per snapshot),
    // the last backend/mft logged per slot, the previous snapshot's dims
    // per slot, resolution-change counts in the current window, and the
    // window clock. Reset/rebuild detection is by counter regression
    // inside the snapshot gate, so no other site needs touching.
    let mut prev_decode_stats: Option<Stats> = None;
    let mut decode_last_backend: Vec<Option<(String, String)>> = Vec::new();
    let mut decode_prev_dims: Vec<Option<(u32, u32)>> = Vec::new();
    let mut decode_res_window: Vec<u64> = Vec::new();
    let mut last_decode_log = Instant::now();
    let mut snapshot_count: u64 = 0;
    let mut last_sent_quality: Option<NetQuality> = None;
    let mut last_state_code: u8 = reconnect_state_code(sm.state());
    let mut last_attempt_sent: u32 = sm.attempt();
    let mut reconnect_failed_emitted = false;
    let mut pending_tier2 = false;
    // Set when Tier-2 learns this credential was removed: the loop ends as a
    // removal instead of reporting a plain end.
    let mut removed_terminal = false;
    let mut tier1_now = false;
    let mut manual_retry_now = false;
    let mut seat_dead_seen = false;
    let mut prev_step_connected = false;
    let mut last_step_connected = false;

    loop {
        match commands.try_recv() {
            Ok(Command::Stop) | Err(mpsc::TryRecvError::Disconnected) => {
                // W2-L16: cancel the reconnect state machine before the
                // loop exits, so its state is pure for any later inspection
                // (and a pending backoff can never fire into a dead loop).
                sm.cancel();
                tracing::info!("reconnect_cancelled on stop");
                break;
            }
            Ok(Command::Priority { slot, priority }) => {
                if let Some(pipeline) = pipeline.as_mut() {
                    // A camera priority is the gallery page speaking:
                    // record the demotion, then re-apply the whole ranking
                    // with it overlaid, so the hidden set survives the next
                    // presenter re-rank. A slot past the cameras keeps the
                    // bare write it always had.
                    if slot < hidden_cameras.len() {
                        hidden_cameras[slot] = priority == Priority::Hidden;
                        apply_priorities(
                            pipeline,
                            publishers.len(),
                            last_stage_slot,
                            &hidden_cameras,
                        );
                    } else {
                        pipeline.set_priority(slot, priority);
                    }
                }
            }
            Ok(Command::Gain { slot, gain }) => {
                if let Some(pipeline) = pipeline.as_mut() {
                    pipeline.set_gain(slot, gain);
                }
            }
            Ok(Command::SetMicMuted(muted)) => {
                self_muted = muted;
                if let Some(p) = &publisher {
                    // The send thread applies it to the policy, tells the room
                    // (so the server's own state, and under allow its SFU audio
                    // gate, follows the participant) and reports the reply. What
                    // it reports is the policy's `self_muted`, not the requested
                    // flag: a strict room's host mute is not lifted by this
                    // message, and does not need to be.
                    p.self_muted(muted);
                }
            }
            Ok(Command::SetHand(raised)) => outbox.set_hand(raised),
            Ok(Command::SendChat(text)) => outbox.send_chat(text),
            Ok(Command::SendReaction(kind)) => {
                if let Some(p) = &publisher {
                    p.send_reaction(kind);
                } else {
                    // Defensive only: every meeting opens a publisher leg
                    // (data-only at worst), so there is normally a channel
                    // to write on. Without one there is nothing to send on:
                    // the subscriber owns no data channels.
                    tracing::debug!(kind = ?kind, "reaction dropped: no publisher");
                }
            }
            Ok(Command::SendCanvas { kind, bytes }) => {
                if let Some(p) = &publisher {
                    p.send_canvas(kind, bytes);
                } else {
                    tracing::debug!("canvas dropped: no publisher");
                }
            }
            Ok(Command::SendFileControl(bytes)) => {
                if let Some(p) = &publisher {
                    p.send_file_control(bytes);
                } else {
                    tracing::debug!("file control dropped: no publisher");
                }
            }
            Ok(Command::SendFileChunk(bytes)) => {
                if let Some(p) = &publisher {
                    p.send_file_chunk(bytes);
                } else {
                    tracing::debug!("file chunk dropped: no publisher");
                }
            }
            Ok(Command::Breakout { room, action }) => {
                // The startup `Api` moved into the deferred subscriber offer;
                // breakout calls are rare, so a fresh transport from the
                // retained base is cheaper than keeping a second one alive.
                match TcpTransport::parse(&base_retained) {
                    Ok(transport) => run_breakout_action(
                        &Api::new(transport),
                        events,
                        &room,
                        &token_plain,
                        action,
                    ),
                    Err(error) => {
                        events.send(Event::BreakoutError(error.to_string()));
                    }
                }
            }
            Ok(Command::SetCamEnabled(on)) => {
                // Tell the room too: the publisher is the only authority on its
                // own camera, and the roster's `camera_off` is what stops a
                // remote viewer drawing the last frame and what gates the SFU's
                // keyframe requests.
                apply_camera_control(
                    camera.as_ref(),
                    on,
                    &outbox,
                    camera_preview,
                    &mut camera_reported_off,
                );
            }
            Ok(Command::SetScreen { on, target }) => {
                if on {
                    last_share_target = target.clone();
                }
                if let Some(p) = &publisher {
                    p.set_screen(on, target);
                }
            }
            Ok(Command::SetShareAudio(on)) => {
                if let Some(p) = &publisher {
                    p.set_share_audio(on);
                }
            }
            Ok(Command::RefreshDevices) => {
                // Enumeration opens every device (a `/dev/videoN`, a fresh MF
                // session), which must not stall the thread that also mixes
                // audio and reads the socket: it runs on a short-lived thread
                // and answers with an event.
                let events: EventSink = events.clone();
                let _ = thread::spawn(move || {
                    events.send(Event::Devices(enumerate_devices()));
                });
            }
            Ok(Command::SwitchMic(sel)) => {
                mic_sel_current = sel.clone();
                // The send thread owns the capture device (cpal streams are
                // `!Send`), so the switch is a message to it, not a call here.
                if let Some(p) = &publisher {
                    p.switch_mic(sel);
                } else {
                    // A meeting with no publisher has no microphone to switch;
                    // say so rather than let the picker's tick imply it landed.
                    // There is no selection to commit (no capture is open).
                    events.send(Event::DeviceNotice {
                        kind: DeviceKind::Mic,
                        reason: FallbackReason::NoDevices,
                        selection: None,
                    });
                }
            }
            Ok(Command::SwitchSpeaker(sel)) => {
                let switched = build_switched_playback(&sel, false);
                let new_playback = switched.device;
                let new_rate = new_playback.sample_rate();
                let new_channels = new_playback.channels();
                // With no receive half yet there is no mixer to retarget, so the
                // switch is accepted outright; the pipeline, when it is built,
                // opens at this rate.
                let accepted = match pipeline.as_mut() {
                    Some(pipeline) => pipeline.retarget_output(new_rate, new_channels).is_ok(),
                    None => true,
                };
                if accepted {
                    playback = new_playback;
                    mix_rate = new_rate;
                    mix_channels = new_channels;
                    // The pick in force is the one that actually opened: a
                    // fallback to the system default is what is committed.
                    speaker_sel = switched.effective.clone();
                    output_delay.store(playback.output_delay_us(), Ordering::Relaxed);
                    tracing::info!(
                        rate = new_rate,
                        channels = new_channels,
                        selection = ?switched.effective,
                        "audio speaker switched"
                    );
                    if let Some(reason) = switched.fallback {
                        events.send(Event::DeviceNotice {
                            kind: DeviceKind::Speaker,
                            reason,
                            selection: Some(switched.effective),
                        });
                    }
                } else {
                    tracing::warn!(
                        rate = new_rate,
                        channels = new_channels,
                        "the mixer refused the new speaker's format; keeping the current device"
                    );
                    // The old speaker is still the one open; report it, not the
                    // pick the mixer refused, so the modal's tick is truthful.
                    events.send(Event::DeviceNotice {
                        kind: DeviceKind::Speaker,
                        reason: FallbackReason::OpenFailed,
                        selection: Some(speaker_sel.clone()),
                    });
                }
            }
            Ok(Command::RetryReconnect) => {
                // Acted on at the rebuild point at the end of this
                // iteration: manual_retry on the SM, then its action now.
                manual_retry_now = true;
            }
            Ok(Command::SwitchCamera(sel)) => {
                if let Some(c) = &camera {
                    if c.switch(&sel) {
                        // The old device's last frame must not freeze on the tile
                        // while the new one opens.
                        retire_camera_preview(&camera_preview.slot, &camera_preview.epoch);
                    } else {
                        events.send(Event::DeviceNotice {
                            kind: DeviceKind::Camera,
                            reason: FallbackReason::OpenFailed,
                            selection: None,
                        });
                    }
                } else {
                    // No camera in this meeting (it started with none), so the
                    // pick has nothing to land on: say so, not a silent no-op.
                    events.send(Event::DeviceNotice {
                        kind: DeviceKind::Camera,
                        reason: FallbackReason::NoDevices,
                        selection: None,
                    });
                }
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }

        // A speaker the backend reported gone (an unplug, or its route moved)
        // must not be written forever: reopen the current pick — which falls
        // back to the OS default — retarget the mixer, and tell the UI. The
        // attempt is latched (see [`reopen_now`]) so a format the mixer refuses
        // is not retried every pass; the latch clears once the device is back.
        let speaker_lost = playback.device_lost();
        if reopen_now(speaker_lost, speaker_reopen_for.as_ref(), &speaker_sel) {
            let switched = build_switched_playback(&speaker_sel, true);
            let new_playback = switched.device;
            let new_rate = new_playback.sample_rate();
            let new_channels = new_playback.channels();
            let accepted = match pipeline.as_mut() {
                Some(pipeline) => pipeline.retarget_output(new_rate, new_channels).is_ok(),
                None => true,
            };
            if accepted {
                playback = new_playback;
                mix_rate = new_rate;
                mix_channels = new_channels;
                // A reopen that fell back to the system default commits that,
                // so the next pass does not retry the lost pick forever.
                speaker_sel = switched.effective.clone();
                output_delay.store(playback.output_delay_us(), Ordering::Relaxed);
                tracing::warn!(
                    rate = new_rate,
                    channels = new_channels,
                    selection = ?switched.effective,
                    "speaker lost; reopened on the current selection"
                );
                if let Some(reason) = switched.fallback {
                    events.send(Event::DeviceNotice {
                        kind: DeviceKind::Speaker,
                        reason,
                        selection: Some(switched.effective),
                    });
                }
            } else {
                // The mixer refused the reopened format, so the still-lost
                // device stays; tell the UI rather than looping silently.
                tracing::warn!(
                    rate = new_rate,
                    channels = new_channels,
                    "the mixer refused the reopened speaker's format; keeping the current device"
                );
                events.send(Event::DeviceNotice {
                    kind: DeviceKind::Speaker,
                    reason: switched.fallback.unwrap_or(FallbackReason::OpenFailed),
                    selection: None,
                });
            }
            // Latch the attempt for the pick now in force, so a fallback is not
            // re-attempted every pass (see [`reopen_now`]).
            speaker_reopen_for = Some(speaker_sel.clone());
        } else if !speaker_lost {
            speaker_reopen_for = None;
        }

        // The camera runs on its own thread; polling it is an atomic load, so a
        // device stuck in a pull cannot stall this loop or the audio below. A
        // state change is surfaced to the dock and logged once as a transition —
        // never a line per tick, or a running camera would log sixty a second.
        //
        // The measurement driver is applied just before the transition is read,
        // so the `off`/`on` it asks for is reported on this pass like any other
        // camera change.
        if let Some(path) = &camera_control
            && last_camera_poll.elapsed() >= CAMERA_CONTROL_POLL
        {
            last_camera_poll = Instant::now();
            if let Some(on) = read_camera_control(path)
                && Some(on) != camera_control_applied
            {
                camera_control_applied = Some(on);
                tracing::warn!(
                    on,
                    "camera toggled by OPENROOM_CAMERA_CONTROL (measurement)"
                );
                apply_camera_control(
                    camera.as_ref(),
                    on,
                    &outbox,
                    camera_preview,
                    &mut camera_reported_off,
                );
            }
        }
        if let Some(c) = &mut camera
            && let Some(state) = c.take_state_change()
        {
            let reply = camera_reply(c);
            // The reason is `Some` while the device is failing (`Lost`,
            // `Retrying`) and `None` once frames flow, so the transition line
            // names the HRESULT or the loss instead of only the state.
            let reason = c.last_error();
            tracing::info!(
                state = ?state,
                opens = reply.counters.opens,
                drops = reply.counters.drops,
                lost = reply.counters.lost,
                retries = reply.counters.retries,
                frames = reply.counters.frames,
                reason = reason.as_deref().unwrap_or(""),
                "camera state changed"
            );
            // Off, Paused, Lost and Retrying produce no picture: drop the last
            // self-view frame so a stopped camera shows the placeholder rather
            // than a frozen face.
            if !matches!(reply.state, CameraState::Running) {
                retire_camera_preview(&camera_preview.slot, &camera_preview.epoch);
            }
            // The device path is a report path too: a camera lost mid-meeting
            // (or one that came back on its own retry) is a change the room
            // must hear, or a remote viewer keeps the frozen frame the purge
            // keys off the roster cannot clear.
            report_camera_state(&outbox, &mut camera_reported_off, state);
            events.send(Event::Camera(reply));
        }

        // A send thread whose RTP session ended has closed its device and
        // stopped. Forget it so the dock stops offering a microphone and the
        // socket wait below returns to the long subscribe-only length.
        if let Some(p) = &publisher
            && !p.is_alive()
        {
            tracing::warn!("the audio send thread ended; scheduling a rebuild");
            publisher = None;
            // FnF-4: a dead publisher leg has no live figures to show.
            if let Ok(mut cache) = pub_stats.lock() {
                *cache = TransportStats::default();
            }
            // W2-L16: a dead publisher is a rebuild-all trigger (the seat
            // trigger's semantics: reopen what is dead, rebuild the
            // subscriber, restart the publisher), scheduled through the SM
            // rather than forgotten.
            match sm.on_seat_dead(loop_start.elapsed().as_millis() as u64) {
                ReconnectAction::RebuildAll => pending_tier2 = true,
                ReconnectAction::IceRestart => tier1_now = true,
                _ => {}
            }
        }

        // A video thread that has stopped (its encoder could not be built, or
        // the session's queue closed) must not keep the meeting thinking video
        // is flowing. Dropping it joins it; `video_send` is then `None` for the
        // rest of the meeting.
        if let Some(v) = &video_send
            && !v.is_alive()
        {
            tracing::warn!("the video send thread ended; no more video is sent");
            video_send = None;
            retire_camera_preview(&camera_preview.slot, &camera_preview.epoch);
        }

        // The seat is the membership. If the server closed the room socket —
        // the meeting ended, or a host removed this member — there is nobody
        // left to receive from and every later call would be refused, so the
        // meeting is over; the caller names the cause it was told (a removal
        // or a plain end).
        if !seat.is_alive() {
            // A host removal still ends the session at once (the caller
            // names it from the presence flag); any other seat death is a
            // Tier2 rebuild trigger now instead of a terminal break.
            if presence_signals.removed() {
                break;
            }
            if !seat_dead_seen {
                seat_dead_seen = true;
                match sm.on_seat_dead(loop_start.elapsed().as_millis() as u64) {
                    ReconnectAction::RebuildAll => pending_tier2 = true,
                    ReconnectAction::IceRestart => tier1_now = true,
                    _ => {}
                }
            }
        }

        // The audio send path runs on its own thread now: the loop's job here is
        // only what the send path cannot see — the far-end reference below and
        // the participant's mute choice above. Capture, encode and RTP send no
        // longer wait on `step`'s socket read or its video decodes, which is the
        // point of the split.

        // The clock every poll below shares: taken before the receive step so the
        // microphone and screen measurement drivers, and the presence poll, run
        // even when this client has no receive half yet.
        let now = Instant::now();

        // Local preview pictures are written by the capture thread and the
        // video encode thread, not this loop: poll their generations each pass
        // and mark the coalescer pending when either changes, so the UI wakes
        // for a local share or self-view frame exactly as it does for a
        // decoded remote picture, at the coalesced cadence below.
        {
            let camera_preview_gen = camera_preview
                .slot
                .lock()
                .ok()
                .and_then(|slot| slot.as_ref().map(|frame| frame.generation));
            let preview_gen = preview
                .lock()
                .ok()
                .and_then(|slot| slot.as_ref().map(|frame| frame.generation));
            if (camera_preview_gen, preview_gen) != last_preview_seen {
                last_preview_seen = (camera_preview_gen, preview_gen);
                video_nudge.request();
            }
        }

        // The measurement-only mic driver: apply the file's verb as the
        // participant's own choice. The product never reads it.
        if let Some(path) = &mic_control
            && now.duration_since(last_mic_poll) >= MIC_CONTROL_POLL
        {
            last_mic_poll = now;
            if let Some(muted) = read_mic_control(path)
                && Some(muted) != mic_control_applied
            {
                mic_control_applied = Some(muted);
                if let Some(p) = &publisher {
                    p.self_muted(muted);
                }
            }
        }

        // The measurement-only screen driver: apply the file's verb as the
        // participant's own share choice, through the same command the dock's
        // control sends. The product never reads it.
        if let Some(path) = &screen_control
            && now.duration_since(last_screen_poll) >= SCREEN_CONTROL_POLL
        {
            last_screen_poll = now;
            if let Some(on) = read_screen_control(path)
                && Some(on) != screen_control_applied
            {
                screen_control_applied = Some(on);
                if let Some(p) = &publisher {
                    tracing::warn!(
                        on,
                        "screen share toggled by OPENROOM_SCREEN_CONTROL (measurement)"
                    );
                    // The measurement driver names no display; the default
                    // primary is what a gate run has always captured.
                    p.set_screen(on, CaptureTarget::Primary);
                }
            }
        }

        // The receive half, when it exists. A client alone in a room it just
        // created has no subscriber session yet (the build is deferred until a
        // publisher appears, below), and every part that needs the pipeline is
        // here; the seat, camera, microphone, presence and every dock command run
        // with or without it.
        let mut pipeline_died = false;
        if let Some(pipeline) = pipeline.as_mut() {
            // While publishing media, park in the socket for less than a frame
            // period: a 20 ms frame boundary can pass inside a 5 ms wait, and the
            // tail of the capture delay (`dev_delay_p95`) is spent waiting for
            // the receive step to return. A shorter wait costs a few more empty
            // polls per second and lets the send path drain capture sooner.
            // A data-only publisher has no capture cadence, so it keeps the
            // long wait like a subscribe-only meeting.
            let pump_wait = if media_publisher {
                Duration::from_millis(2)
            } else {
                PUMP_WAIT
            };
            let step = pipeline.step(pump_wait);

            // W2-L16: ICE connect/disconnect edges feed the SM's debounce;
            // the last step's connected flag is the tick's media input.
            last_step_connected = step.connected;
            if step.connected && !prev_step_connected {
                sm.on_ice_connected(loop_start.elapsed().as_millis() as u64);
            } else if !step.connected && prev_step_connected {
                sm.on_ice_disconnected(loop_start.elapsed().as_millis() as u64);
            }
            prev_step_connected = step.connected;

            let mut published = false;
            if !step.frames.is_empty()
                && let Ok(mut f) = frames.lock()
            {
                for (slot, frame) in step.frames {
                    generation += 1;
                    if let Some(cell) = f.get_mut(slot) {
                        *cell = Some((generation, frame));
                        published = true;
                    }
                }
            }
            if published {
                // A decoded picture landed: mark the coalescer pending; the
                // loop bumps the shared generation and wakes the UI at most
                // once per interval below (coalesced latest-wins).
                video_nudge.request();
            }

            // The audio clock. Producing a device block per loop pass is the M2
            // defect: a loop that decodes on every datagram runs several times
            // faster than real time, and everything it produces is delay. The
            // pacer answers "how many blocks are due", with the speaker's own
            // backlog as its ceiling; one `mix_block` pulls one block out of
            // every participant's jitter buffer, so the jitter buffer is the only
            // place audio waits and it waits a bounded time.
            let due = pipeline.audio_due(now, playback.queued_frames());
            // The speaker's own buffer delay, from its callbacks, for the send
            // thread's `aec_dev_delay_ms` (capture delay + this). Cheap atomic
            // store.
            output_delay.store(playback.output_delay_us(), Ordering::Relaxed);
            // The speaker's own health, alongside its backlog: device xruns (a
            // callback that starved), backend recoveries, and ring frames the
            // producer could not fit. Cheap atomic reads, so they are current for
            // the per-minute line rather than only at the snapshot.
            pipeline.observe_device(
                playback.underruns(),
                playback.errors(),
                playback.recovered_xruns(),
                playback.backend_stalls(),
                playback.dropped_frames(),
            );
            for _ in 0..due {
                // The device tap fires at the submission point: `rec` is a cheap
                // clone so it does not borrow the pipeline across `mix_block`.
                let rec = pipeline.recorder();
                match pipeline.mix_block() {
                    Ok(block) => {
                        // The same block goes to the speaker and back to the send
                        // path as the far-end reference, so the echo canceller and
                        // the delay estimator see exactly what was played. A copy
                        // crosses the thread boundary; a full queue drops the block
                        // rather than delaying this loop.
                        if let Some(p) = &publisher {
                            p.reference(block, mix_rate, mix_channels);
                        }
                        playback.write(block);
                        if let Some(r) = &rec {
                            r.tap_device(block, playback.sample_rate(), playback.channels());
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "the mixer rejected a block"),
                }
            }

            if !step.alive {
                // W2-L16: a dead pipeline is an ICE failure for the SM,
                // handled below once the borrow ends (Tier1 now, or a
                // scheduled Tier2) instead of breaking the loop.
                pipeline_died = true;
            }

            if !pipeline_died && now.duration_since(last_audio_log) >= AUDIO_LOG_EVERY {
                last_audio_log = now;
                log_audio(pipeline);
            }
        } else {
            // No receive half yet: `pipeline.step` is what parks this loop in the
            // socket, so without it the loop would spin a core while a host waits
            // alone. A poll-sized sleep keeps the solo case cheap and still picks
            // a command up within a frame or two.
            std::thread::sleep(Duration::from_millis(2));
        }
        // The 30 Hz presentation cap, outside the pipeline branch so it also
        // flushes for publisher-only / no-pipeline passes: the generation is
        // bumped and the UI woken only when a coalesced nudge is actually due,
        // never per suppressed picture (which would re-arm the 60 Hz pump).
        if video_nudge.due(Instant::now()) {
            note_video_frame(frame_gen, events);
        }
        if pipeline_died {
            pipeline = None;
            last_step_connected = false;
            prev_step_connected = false;
            // No live subscriber: any pending roster rebuild is superseded by
            // the deferred build, which re-reads the roster itself.
            pending_roster = None;
            roster_rebuild_due = None;
            roster_retry_after = None;
            match sm.on_ice_failed(loop_start.elapsed().as_millis() as u64) {
                ReconnectAction::IceRestart => tier1_now = true,
                ReconnectAction::RebuildAll => pending_tier2 = true,
                _ => {}
            }
        }

        // The governor: this thread's own CPU, averaged over the interval, in
        // cores. Not the process's: the policy's budget is the *decode* budget
        // (ADR-0027), and on a host without a GPU the process's CPU is mostly
        // the rasteriser, which no decode decision can reduce. Feeding it the
        // process total made it throttle every tile to protect a cost it could
        // not touch (measured: 79 % of the window in llvmpipe, 14 % here).
        if now.duration_since(last_load) >= LOAD_INTERVAL {
            if let Some(ticks) = thread_ticks()
                && let Some(previous) = last_cpu
            {
                let dt = now.duration_since(last_load);
                if dt.as_secs_f32() > 0.0 {
                    // USER_HZ is 100 on every Linux this runs on; the constant is
                    // stated rather than read with a libc call this crate avoids.
                    let cores = (ticks.saturating_sub(previous)) as f32 / 100.0 / dt.as_secs_f32();
                    if let Some(pipeline) = pipeline.as_mut() {
                        pipeline.observe_load(cores, dt);
                    }
                }
            }
            last_cpu = thread_ticks();
            last_load = now;
        }

        // The room's share state, read off the seat's reader once a poll: the
        // presenter (if any) and the policy. A change re-ranks the slots — the
        // presenter's screen becomes the Stage — and tells the UI.
        if now.duration_since(last_share_poll) >= SHARE_POLL {
            last_share_poll = now;
            let (presenter, policy) = share_signals.snapshot();
            let state = ShareState { presenter, policy };
            let stage_slot = resolve_stage_slot(&publishers, state.presenter.as_deref());
            // The presenter is not among the publishers the live subscriber
            // was offered (a late join/rejoin changed the roster): bring the
            // pending roster rebuild forward instead of waiting out its
            // debounce. The retry backoff still gates the actual attempt.
            if stage_slot.is_none()
                && state.presenter.is_some()
                && pending_roster.is_some()
                && roster_rebuild_due.is_none_or(|due| due > now)
            {
                roster_rebuild_due = Some(now);
            }
            if !share_seen || state != last_share {
                tracing::info!(presenter = ?state.presenter, policy = ?state.policy, "share state");
                if stage_slot != last_stage_slot {
                    last_stage_slot = stage_slot;
                    presenter_since = None;
                    last_presenter_keyframe_ask = None;
                    presenter_no_picture_warned = false;
                    if let Some(pipeline) = pipeline.as_mut() {
                        apply_priorities(pipeline, publishers.len(), stage_slot, &hidden_cameras);
                        // A screen route the SFU is holding behind its
                        // first-keyframe gate sends no frames and no sequence
                        // hole, so the decode path never notices and never asks.
                        // Ask once when the Stage resolves — which is also the
                        // late-join case, where the presenter is already set when
                        // this client connects.
                        if let Some(slot) = stage_slot {
                            pipeline.request_keyframe(slot);
                            last_presenter_keyframe_ask = Some(now);
                        }
                    }
                }
                last_share = state.clone();
                share_seen = true;
                // Purge the old share's screen picture before the UI is told
                // who presents now: the new presenter has not decoded yet, so
                // the stale screen would otherwise be drawn again as if live.
                let purged = match frames.lock() {
                    Ok(mut f) => purge_screen_slots(&mut f, publishers.len()),
                    Err(_) => false,
                };
                if purged {
                    note_video_frame(frame_gen, events);
                    video_nudge.clear_pending();
                }
                events.send(Event::Share(state));
            }
            // Presenter no-picture recovery: the promotion ask above is
            // once per Stage change, so a screen the SFU gate keeps held
            // would stay black. While the promoted slot is still empty,
            // re-ask about once a second and warn once after ten seconds.
            // The expected slot resolves the presenter directly as well as
            // through `last_stage_slot`, so a presenter already in the
            // publisher list is recovered even if promotion has not landed
            // in `last_stage_slot` yet.
            let retry_slot = last_stage_slot.or(stage_slot);
            let no_picture_slot = match retry_slot {
                Some(slot) => match frames.lock() {
                    Ok(f) if f.get(slot).is_some_and(|cell| cell.is_none()) => Some(slot),
                    _ => None,
                },
                None => None,
            };
            match no_picture_slot {
                Some(slot) => {
                    let since = *presenter_since.get_or_insert(now);
                    let due = last_presenter_keyframe_ask
                        .is_none_or(|last| now.duration_since(last) >= PRESENTER_KEYFRAME_RETRY);
                    if due && let Some(pipeline) = pipeline.as_mut() {
                        pipeline.request_keyframe(slot);
                        last_presenter_keyframe_ask = Some(now);
                    }
                    if !presenter_no_picture_warned
                        && now.duration_since(since) > PRESENTER_NO_PICTURE_WARN
                    {
                        tracing::warn!(
                            presenter = ?last_share.presenter,
                            slot,
                            "presenter screen still has no decoded picture after promotion"
                        );
                        presenter_no_picture_warned = true;
                    }
                }
                None => {
                    presenter_since = None;
                    last_presenter_keyframe_ask = None;
                    presenter_no_picture_warned = false;
                }
            }
        }

        // The room's live presence, read off the seat's reader on its own poll.
        // The version is checked first so an unchanged room costs no clone; when
        // it moved, one whole snapshot goes to the UI.
        if now.duration_since(last_presence_poll) >= PRESENCE_POLL {
            last_presence_poll = now;
            let version = presence_signals.version();
            let version_changed = version != last_room_version;
            let snapshot = if version_changed {
                last_room_version = version;
                Some(presence_signals.snapshot())
            } else {
                None
            };
            // The deferred receive half: while this client is alone there is no
            // subscriber to offer (an offer with no publishers is refused), so it
            // is built the first tick a second participant appears, and retried on
            // a short timer if that build fails. A roster change uses the live
            // roster; a timer retry reuses the roster the failed attempt offered,
            // because nothing has changed since.
            if pipeline.is_none()
                && let Some(signaller) = sub_pending.take()
            {
                let fresh = snapshot.as_ref().map(|s| roster_publishers(&s.roster, &me));
                match deferred_decision(fresh, sub_retry.as_ref(), now) {
                    Deferred::Build { pubs, names } => {
                        match install_receive(
                            signaller,
                            &pubs,
                            &names,
                            mix_rate,
                            mix_channels,
                            recorder.clone(),
                            events,
                            frames,
                            frame_gen,
                        ) {
                            Ok((receive, handle)) => {
                                tracing::info!(
                                    publishers = pubs.len(),
                                    "a participant joined; the receive pipeline is up"
                                );
                                publishers = pubs;
                                hidden_cameras = vec![false; publishers.len()];
                                sub_rebuild = Some((
                                    token_plain.clone(),
                                    publishers.clone(),
                                    room_retained.clone(),
                                    base_retained.clone(),
                                ));
                                pipeline = Some(receive);
                                // FnF-4: fresh subscriber leg; restart the
                                // estimator baselines alongside the handle.
                                sub_stats = Some(handle);
                                prev_stats = None;
                                estimator.reset();
                                last_sent_quality = None;
                                // The Stage ranking and the share state are both
                                // re-derived on the next share poll against the
                                // new publisher list: that poll runs earlier in
                                // the loop than this build, so a presenter who was
                                // already sharing when the guest appeared would
                                // otherwise stay behind the hidden-screen priority.
                                last_stage_slot = None;
                                share_seen = false;
                                sub_retry = None;
                                pending_roster = None;
                                roster_rebuild_due = None;
                                roster_retry_after = None;
                            }
                            Err((message, signaller)) => {
                                tracing::warn!(
                                    error = %message,
                                    "could not build the receive pipeline; retrying on a timer"
                                );
                                sub_pending = Some(signaller);
                                // Keep the roster that failed so the retry needs
                                // no other message: a transient failure must not
                                // strand a host with a guest it can see but cannot
                                // hear.
                                sub_retry = Some((pubs, names, now + RECEIVE_RETRY));
                            }
                        }
                    }
                    // Still alone, or the timer is not due: hold the signaller.
                    Deferred::Hold { drop_retry } => {
                        if drop_retry {
                            sub_retry = None;
                        }
                        sub_pending = Some(signaller);
                    }
                }
            }
            if let Some(snapshot) = snapshot {
                // A live subscriber's publisher list is fixed at accept: when
                // the roster's ids change (a late Web join, a reload/rejoin
                // with a new participant id) a fresh subscriber offer is
                // needed. Debounce so a burst coalesces and the latest roster
                // wins; the rebuild arm just below runs the offer.
                if pipeline.is_some() {
                    let (fresh_pubs, fresh_names) = roster_publishers(&snapshot.roster, &me);
                    if roster_differs(&publishers, &fresh_pubs) {
                        match &mut pending_roster {
                            Some((pubs, names))
                                if !roster_differs(pubs.as_slice(), &fresh_pubs) =>
                            {
                                // Same pending ids, newer names: refresh names
                                // without restarting the debounce.
                                *names = fresh_names;
                            }
                            _ => {
                                pending_roster = Some((fresh_pubs, fresh_names));
                                roster_rebuild_due = Some(now + ROSTER_REBUILD_DEBOUNCE);
                            }
                        }
                    } else {
                        // The roster matches what the live subscriber was
                        // offered (a pending change reverted, or only names /
                        // speaking / chat changed): no rebuild is due.
                        pending_roster = None;
                        roster_rebuild_due = None;
                        roster_retry_after = None;
                        if names != fresh_names {
                            names = fresh_names;
                        }
                    }
                }
                // A peer whose camera just went off must stop showing its last
                // decoded frame: the roster says so, and the picture in its
                // camera slot predates the switch. Taken before the snapshot is
                // moved into the room state below.
                let purged = match frames.lock() {
                    Ok(mut buffers) => {
                        purge_camera_slots(&mut buffers, &publishers, &snapshot.roster, &me)
                    }
                    Err(_) => false,
                };
                if purged {
                    note_video_frame(frame_gen, events);
                    video_nudge.clear_pending();
                }
                let state = RoomState {
                    me: me.clone(),
                    roster: snapshot.roster,
                    chat: snapshot.chat,
                    my_hand: snapshot.my_hand,
                    locked: snapshot.locked,
                };
                if last_room.as_ref() != Some(&state) {
                    last_room = Some(state.clone());
                    events.send(Event::Room(state));
                }
            }
        }

        // The roster subscriber rebuild: a live subscriber's routes are fixed
        // at accept, so when the roster's publisher ids changed (a late Web
        // join, a reload/rejoin with a new participant id) the subscriber is
        // re-offered with the latest roster. Runs right after the presence
        // poll and before the next pass's polls, debounced by
        // `ROSTER_REBUILD_DEBOUNCE` with a retry backoff on failure; the
        // current pipeline keeps running until a replacement is accepted.
        // An empty publisher list cannot be offered (`Subscriber::connect`
        // refuses it with NoPublishers), so when the last other participant
        // leaves the receive pipeline is retired rather than rebuilt-and-
        // retried forever; a fresh signaller waits for the next join.
        if pipeline.is_some() && roster_rebuild_is_empty(&pending_roster) {
            pending_roster = None;
            roster_rebuild_due = None;
            roster_retry_after = None;
            pipeline = None;
            sub_stats = None;
            prev_stats = None;
            estimator.reset();
            last_sent_quality = None;
            snapshot_count = 0;
            publishers.clear();
            names.clear();
            hidden_cameras.clear();
            sub_rebuild = Some((
                token_plain.clone(),
                publishers.clone(),
                room_retained.clone(),
                base_retained.clone(),
            ));
            last_stage_slot = None;
            share_seen = false;
            presenter_since = None;
            last_presenter_keyframe_ask = None;
            presenter_no_picture_warned = false;
            if let Ok(mut f) = frames.lock() {
                f.clear();
            }
            note_video_frame(frame_gen, events);
            video_nudge.clear_pending();
            events.send(Event::Layout(Layout {
                publishers: Vec::new(),
                names: BTreeMap::new(),
            }));
            sub_pending = subscriber_signaller(&token_plain, &base_retained, &room_retained).ok();
            sub_retry = None;
            last_share_poll = now.checked_sub(SHARE_POLL).unwrap_or(now);
            tracing::info!("no other publishers remain; receive pipeline retired");
        } else if roster_rebuild_action(
            pipeline.is_some(),
            pending_roster.is_some(),
            roster_rebuild_due,
            roster_retry_after,
            now,
        ) && let Some((pubs, fresh_names)) = pending_roster.take()
        {
            let built = subscriber_signaller(&token_plain, &base_retained, &room_retained)
                .and_then(|signaller| {
                    install_receive(
                        signaller,
                        &pubs,
                        &fresh_names,
                        mix_rate,
                        mix_channels,
                        recorder.clone(),
                        events,
                        frames,
                        frame_gen,
                    )
                    .map_err(|(message, _signaller)| message)
                });
            match built {
                Ok((new_pipeline, handle)) => {
                    pipeline = Some(new_pipeline);
                    sub_stats = Some(handle);
                    prev_stats = None;
                    estimator.reset();
                    last_sent_quality = None;
                    snapshot_count = 0;
                    publishers = pubs;
                    names = fresh_names;
                    hidden_cameras.resize(publishers.len(), false);
                    // The fresh pipeline starts with every camera Visible and
                    // every screen Hidden. Re-apply the loop's gallery page
                    // (`hidden_cameras`) and the current presenter now: the
                    // share poll below only re-applies when the Stage slot
                    // changes, so with no presenter it would otherwise leave
                    // off-page cameras decoding again.
                    let stage_now =
                        resolve_stage_slot(&publishers, last_share.presenter.as_deref());
                    if let Some(p) = pipeline.as_mut() {
                        apply_priorities(p, publishers.len(), stage_now, &hidden_cameras);
                        if let Some(slot) = stage_now {
                            p.request_keyframe(slot);
                        }
                    }
                    sub_rebuild = Some((
                        token_plain.clone(),
                        publishers.clone(),
                        room_retained.clone(),
                        base_retained.clone(),
                    ));
                    // The new slot layout invalidates the Stage ranking and
                    // the no-picture episode: the forced share poll below
                    // re-resolves the presenter against the new publishers
                    // (apply_priorities + request_keyframe).
                    last_stage_slot = None;
                    share_seen = false;
                    presenter_since = None;
                    last_presenter_keyframe_ask = None;
                    presenter_no_picture_warned = false;
                    // Force the share poll to run on the next pass (it already
                    // ran this pass, before the rebuild) so the Stage slot
                    // resolves and its keyframe is requested promptly.
                    last_share_poll = now.checked_sub(SHARE_POLL).unwrap_or(now);
                    pending_roster = None;
                    roster_rebuild_due = None;
                    roster_retry_after = None;
                    tracing::info!(
                        publishers = publishers.len(),
                        "roster changed; receive pipeline rebuilt"
                    );
                }
                Err(message) => {
                    // Keep the current pipeline and the latest desired roster;
                    // retry after the backoff while the debounce holds off a
                    // tight loop.
                    pending_roster = Some((pubs, fresh_names));
                    roster_rebuild_due = Some(now + ROSTER_REBUILD_DEBOUNCE);
                    roster_retry_after = Some(now + ROSTER_REBUILD_RETRY);
                    tracing::warn!(
                        error = %message,
                        "roster subscriber rebuild failed; keeping the current pipeline and retrying"
                    );
                }
            }
        }

        // The breakout frames, read off the same seat reader on their own poll.
        // Version-gated like presence: an unchanged tree costs no clone, and a
        // whole drain goes to the UI when it moved.
        if now.duration_since(last_breakout_poll) >= PRESENCE_POLL {
            last_breakout_poll = now;
            let version = breakout_signals.version();
            if version != last_breakout_version {
                last_breakout_version = version;
                let update = breakout_signals.drain();
                if let Some(snapshot) = update.snapshot {
                    events.send(Event::BreakoutSnapshot(snapshot));
                }
                if let Some(tree) = update.tree {
                    events.send(Event::BreakoutTree(tree));
                }
                for directive in update.moves {
                    events.send(Event::BreakoutMove(directive));
                }
                for a in update.announcements {
                    events.send(Event::BreakoutAnnouncement {
                        session_id: a.session_id,
                        seq: a.seq,
                        sender_id: a.sender_id,
                        text: a.text,
                    });
                }
                for h in update.help {
                    events.send(Event::BreakoutHelp {
                        session_id: h.session_id,
                        room_index: h.room_index,
                        requester_id: h.requester_id,
                        requester_name: h.requester_name,
                    });
                }
            }
        }

        // The active-speaker signal: this client's own microphone level, sampled
        // and held. Only a publishing client can be speaking (a subscribe-only
        // meeting has no microphone), and only a transition reaches the wire, so
        // a room of quiet people is silent. The server folds the flag into the
        // roster it fans back out, so this client and everyone else see the same
        // answer.
        if now.duration_since(last_speaking_poll) >= SPEAKING_POLL {
            last_speaking_poll = now;
            // A muted microphone is silent to the room whatever the meter
            // holds, and the hold must not ride past the mute: the step drops
            // it at once.
            let muted = mic_signals.host_muted() || self_muted;
            let loud =
                publisher.is_some() && !muted && read_mic_level(&mic_level) >= SPEAKING_ONSET;
            let (next, until) = speaking_step(speaking, loud, muted, now, speaking_until);
            speaking_until = until;
            if next != speaking {
                speaking = next;
                outbox.set_speaking(next);
            }
        }
        if let Some(pipeline) = pipeline.as_mut()
            && now.duration_since(last_snapshot) >= SNAPSHOT_EVERY
        {
            last_snapshot = now;
            let stats = pipeline.stats();
            // W2-L16 estimator feed: every second snapshot, the deltas
            // against the previous one (plain counters only) drive the
            // quality word. FnF-4: real transport metrics (publisher-leg
            // RTT, windowed loss fractions) ride along every sample so
            // the chip can show live numbers; the transition log fires
            // only when the quality word changes.
            snapshot_count += 1;
            if snapshot_count.is_multiple_of(2)
                && let Some(prev) = &prev_stats
            {
                let (rtt_ms, loss_pct) = if net_stats_enabled() {
                    let sub_snap = sub_stats.as_ref().and_then(|h| h.lock().ok().map(|g| *g));
                    let pub_snap = pub_stats.lock().ok().map(|g| *g);
                    combined_transport_metrics(sub_snap.as_ref(), pub_snap.as_ref())
                } else {
                    (None, None)
                };
                let sample = quality_sample(prev, &stats, last_step_connected, rtt_ms, loss_pct);
                let reconnecting = !matches!(sm.state(), ReconnectState::Connected);
                let quality = estimator.sample(sample, reconnecting);
                events.send(Event::NetQuality {
                    quality,
                    // FnF-4b: the chip shows the smoothed display RTT, not the
                    // raw 1 Hz sample (which still drives the tier and the
                    // change log below).
                    rtt_ms: estimator.display_rtt_ms(),
                    loss_pct,
                });
                if last_sent_quality != Some(quality) {
                    last_sent_quality = Some(quality);
                    tracing::info!(
                        quality = ?quality,
                        rtt_ms = %rtt_ms.map_or_else(|| "none".to_string(), |v| v.to_string()),
                        loss_pct = %loss_pct.map_or_else(|| "none".to_string(), |v| v.to_string()),
                        "network_quality_changed"
                    );
                }
            }
            prev_stats = Some(stats.clone());
            // One lock pass reads both what the debug `media snapshot` line
            // reports and, for the decode telemetry, the dimensions each
            // slot actually holds. The string form is only built when DEBUG
            // logging is enabled: it is log text, not needed for telemetry.
            // A poisoned lock is reported as `absent` rather than panicking
            // the media thread over a log line.
            let debug_dims = tracing::enabled!(tracing::Level::DEBUG);
            let (dims, dims_now) = {
                let nslots = stats.slots.len();
                match frames.lock() {
                    Ok(f) => {
                        let mut dims_now: Vec<Option<(u32, u32)>> = vec![None; nslots];
                        for (slot, cell) in f.iter().enumerate() {
                            if slot < nslots
                                && let Some((_, fr)) = cell.as_ref()
                            {
                                dims_now[slot] = Some((fr.width, fr.height));
                            }
                        }
                        let dims = if debug_dims {
                            f.iter()
                                .enumerate()
                                .filter_map(|(slot, cell)| {
                                    cell.as_ref()
                                        .map(|(_, fr)| format!("{slot}:{}x{}", fr.width, fr.height))
                                })
                                .collect::<Vec<_>>()
                                .join(",")
                        } else {
                            String::new()
                        };
                        (dims, dims_now)
                    }
                    Err(_) => (
                        if debug_dims {
                            "absent".to_string()
                        } else {
                            String::new()
                        },
                        vec![None; nslots],
                    ),
                }
            };
            let hidden_slots = stats
                .slots
                .iter()
                .filter(|slot| slot.priority == Priority::Hidden)
                .count();
            let hidden_decode_skipped: u64 = stats
                .slots
                .iter()
                .map(|slot| slot.hidden_decode_skipped)
                .sum();
            if debug_dims {
                tracing::debug!(report = %stats.report, pressure = stats.pressure, dims = %dims, hidden_slots = hidden_slots, hidden_decode_skipped = hidden_decode_skipped, "media snapshot");
            }
            // FnF-6 decode telemetry (additive): backend-selected once per
            // slot on change, then a >=10 s line per slot with fresh
            // pictures. Slot kind comes from the subscriber layout:
            // cameras are 0..publishers.len() and screens follow (the same
            // mapping Layout::screen_slot_for uses, media.rs publishers).
            {
                let nslots = stats.slots.len();
                decode_last_backend.resize(nslots, None);
                decode_res_window.resize(nslots, 0);
                decode_prev_dims.resize(nslots, None);
                // Pipeline rebuild detection: counters only ever grow within
                // one pipeline, so any regression against the baseline (or a
                // slot-count change) means a rebuilt pipeline re-baselined.
                let mut decode_reset = false;
                if let Some(base) = &prev_decode_stats
                    && (base.slots.len() != nslots
                        || stats.slots.iter().zip(&base.slots).any(|(c, p)| {
                            c.pictures < p.pictures || c.offered < p.offered || c.errors < p.errors
                        }))
                {
                    decode_reset = true;
                }
                if decode_reset {
                    prev_decode_stats = Some(stats.clone());
                    last_decode_log = now;
                    decode_res_window.fill(0);
                    decode_last_backend.fill(None);
                } else {
                    for i in 0..nslots {
                        if let (Some(prev), Some(cur)) = (decode_prev_dims[i], dims_now[i])
                            && prev != cur
                        {
                            decode_res_window[i] += 1;
                        }
                    }
                }
                for (i, slot) in stats.slots.iter().enumerate() {
                    if slot.offered == 0 || slot.backend == "none" {
                        continue;
                    }
                    let mft = slot.mft_name.as_deref().unwrap_or("-");
                    let key = (slot.backend.to_string(), mft.to_string());
                    if decode_last_backend[i].as_ref() != Some(&key) {
                        tracing::info!(
                            "video decode backend selected stream={} slot={} backend={} mft={}",
                            if i < publishers.len() {
                                "video"
                            } else {
                                "screen"
                            },
                            i,
                            slot.backend,
                            mft
                        );
                        decode_last_backend[i] = Some(key);
                    }
                }
                if prev_decode_stats.is_none() {
                    prev_decode_stats = Some(stats.clone());
                    last_decode_log = now;
                } else if !decode_reset
                    && now.duration_since(last_decode_log) >= Duration::from_secs(10)
                {
                    if let Some(base) = &prev_decode_stats {
                        for (i, slot) in stats.slots.iter().enumerate() {
                            let Some(prev_slot) = base.slots.get(i) else {
                                continue;
                            };
                            let frames_delta = slot.pictures.saturating_sub(prev_slot.pictures);
                            if frames_delta == 0 {
                                continue;
                            }
                            let (w, h) = dims_now[i].unwrap_or((0, 0));
                            tracing::info!(
                                "decode receive stream={} slot={} backend={} frames={} dropped={} decode_ms_avg={:.2} decode_ms_max={:.2} errors={} res_changes={} backlog={} w={} h={} pre_idr_dropped={} convert_ms_avg={:.2}",
                                if i < publishers.len() {
                                    "video"
                                } else {
                                    "screen"
                                },
                                i,
                                slot.backend,
                                frames_delta,
                                slot.skipped.saturating_sub(prev_slot.skipped),
                                slot.decode_ms_avg,
                                slot.decode_ms_max,
                                slot.errors.saturating_sub(prev_slot.errors),
                                decode_res_window[i],
                                slot.backlog,
                                w,
                                h,
                                slot.pre_idr_dropped
                                    .saturating_sub(prev_slot.pre_idr_dropped),
                                slot.convert_ms_avg
                            );
                        }
                    }
                    prev_decode_stats = Some(stats.clone());
                    last_decode_log = now;
                    decode_res_window.fill(0);
                }
                decode_prev_dims = dims_now;
            }
            events.send(Event::Snapshot(Box::new(stats)));
        }
        // W2-L16 reconnect tick and rebuild point (end of iteration, so a
        // failure detected anywhere above this pass is acted on here):
        // the SM is ticked with cheap timestamp inputs, a manual retry is
        // spent at once, and the tier the returned action calls for runs.
        // Tier1 replaces only the subscriber pipeline; Tier2 reopens a dead
        // seat, rebuilds the subscriber, restarts the publisher and
        // re-offers a share this client was presenting. A GiveUp leaves the
        // loop alive with its pipes down (the detector below emits the
        // terminal event once) so the meeting screen can offer Retry.
        {
            let now_ms = loop_start.elapsed().as_millis() as u64;
            let media_connected = pipeline.is_some() && last_step_connected;
            let tick_action = sm.tick(now_ms, media_connected, seat.is_alive());
            let mut run_tier1 = tier1_now;
            tier1_now = false;
            let mut run_tier2 = false;
            if manual_retry_now {
                manual_retry_now = false;
                match sm.manual_retry(now_ms) {
                    ReconnectAction::IceRestart => run_tier1 = true,
                    ReconnectAction::RebuildAll => run_tier2 = true,
                    _ => {}
                }
            }
            match tick_action {
                ReconnectAction::IceRestart => run_tier1 = true,
                ReconnectAction::RebuildAll => {
                    if pending_tier2 {
                        tracing::info!("reconnect_scheduled tier2 rebuild due");
                    }
                    pending_tier2 = false;
                    run_tier2 = true;
                }
                _ => {}
            }
            if run_tier2 {
                let mut tier2_error: Option<String> = None;
                // The presenter this client was before any identity change
                // below, so step (4) can re-offer its share after `me` moves.
                let mut was_self_presenter: Option<bool> = None;
                // (1) Reopen the seat if it is dead; a live seat and its
                // signal arcs are kept. A credential the server has
                // forgotten is refreshed by re-joining with the old token
                // presented, so a removal stays a removal; a gated-off
                // stale credential and every other refusal keep the
                // ordinary failure path below.
                if tier2_error.is_none() && !seat.is_alive() {
                    match reopen_seat_with_rejoin(
                        &base_retained,
                        &room_retained,
                        &display_name_retained,
                        &passcode_retained,
                        &me,
                        &token_plain,
                        stale_rejoin_enabled(),
                    ) {
                        Ok((new_id, new_token, new_seat)) if new_id != me => {
                            // Read the roster before committing anything: a
                            // failed read leaves the old state untouched (the
                            // fresh seat is dropped with this arm) and the
                            // failure path retries the whole reopen.
                            let roster = TcpTransport::parse(&base_retained)
                                .map_err(|e| e.to_string())
                                .and_then(|transport| {
                                    Api::new(transport)
                                        .roster(&room_retained, &Secret::new(new_token.clone()))
                                        .map_err(|e| e.to_string())
                                });
                            match roster {
                                Err(error) => {
                                    tier2_error = Some(format!(
                                        "cannot read the room roster after reseating: {error}"
                                    ));
                                }
                                Ok(roster) => {
                                    let was_pres =
                                        last_share.presenter.as_deref() == Some(me.as_str());
                                    let old_id = me.clone();
                                    // The deferred signaller, built before the
                                    // commit for the same reason as the roster.
                                    let pending = if sub_pending.is_some() {
                                        match TcpTransport::parse(&base_retained) {
                                            Ok(transport) => Some(Http {
                                                api: Api::new(transport),
                                                room: room_retained.clone(),
                                                token: Secret::new(new_token.clone()),
                                                server: route(&base_retained),
                                                kind: OfferKind::Sub,
                                            }),
                                            Err(error) => {
                                                tier2_error = Some(error.to_string());
                                                None
                                            }
                                        }
                                    } else {
                                        None
                                    };
                                    if tier2_error.is_none() {
                                        was_self_presenter = Some(was_pres);
                                        seat = new_seat;
                                        mic_signals = seat.mic();
                                        share_signals = seat.share();
                                        presence_signals = seat.presence();
                                        breakout_signals = seat.breakout();
                                        outbox = seat.outbox();
                                        mic_signals.seed_local_mic_muted(self_muted);
                                        if let Some(off) = camera_reported_off {
                                            outbox.set_camera_off(off);
                                        }
                                        seat_dead_seen = false;
                                        share_seen = false;
                                        last_room = None;
                                        last_room_version = 0;
                                        last_breakout_version = 0;
                                        me = new_id.clone();
                                        token_plain = new_token.clone();
                                        let (fresh_pubs, fresh_names) =
                                            roster_publishers(&roster.members, &me);
                                        publishers = fresh_pubs;
                                        names = fresh_names;
                                        hidden_cameras.resize(publishers.len(), false);
                                        last_stage_slot = None;
                                        pending_roster = None;
                                        roster_rebuild_due = None;
                                        roster_retry_after = None;
                                        sub_rebuild = Some((
                                            new_token.clone(),
                                            publishers.clone(),
                                            room_retained.clone(),
                                            base_retained.clone(),
                                        ));
                                        if sub_pending.is_some() {
                                            sub_pending = pending;
                                        }
                                        tracing::info!(
                                            "tier2 reconnect minted fresh credential after HTTP 401 old_id={} new_id={}",
                                            old_id,
                                            new_id
                                        );
                                        events.send(Event::Reseated {
                                            participant_id: new_id,
                                            token: new_token,
                                        });
                                    }
                                }
                            }
                        }
                        Ok((_same_id, _same_token, new_seat)) => {
                            seat = new_seat;
                            mic_signals = seat.mic();
                            share_signals = seat.share();
                            presence_signals = seat.presence();
                            breakout_signals = seat.breakout();
                            outbox = seat.outbox();
                            mic_signals.seed_local_mic_muted(self_muted);
                            if let Some(off) = camera_reported_off {
                                outbox.set_camera_off(off);
                            }
                            seat_dead_seen = false;
                            share_seen = false;
                            last_room = None;
                            last_room_version = 0;
                            last_breakout_version = 0;
                            // The reopened seat's presence frame may not carry
                            // a roster change (last_room_version was reset),
                            // so re-read the roster now and refresh the
                            // retained subscriber inputs; on a read error keep
                            // the current publishers and let the presence poll
                            // diff recover without failing the flow.
                            let roster = TcpTransport::parse(&base_retained)
                                .map_err(|e| e.to_string())
                                .and_then(|transport| {
                                    Api::new(transport)
                                        .roster(&room_retained, &Secret::new(token_plain.clone()))
                                        .map_err(|e| e.to_string())
                                });
                            match roster {
                                Ok(roster) => {
                                    let (fresh_pubs, fresh_names) =
                                        roster_publishers(&roster.members, &me);
                                    if fresh_pubs.is_empty() {
                                        // Everyone else is gone: an offer with
                                        // no publishers is refused, so retire
                                        // the stale subscriber and wait for the
                                        // next join to rebuild from the
                                        // deferred signaller.
                                        publishers.clear();
                                        names.clear();
                                        hidden_cameras.clear();
                                        if pipeline.take().is_some() {
                                            sub_stats = None;
                                            prev_stats = None;
                                            estimator.reset();
                                            last_sent_quality = None;
                                            snapshot_count = 0;
                                            if let Ok(mut f) = frames.lock() {
                                                f.clear();
                                            }
                                            note_video_frame(frame_gen, events);
                                            video_nudge.clear_pending();
                                            events.send(Event::Layout(Layout {
                                                publishers: Vec::new(),
                                                names: BTreeMap::new(),
                                            }));
                                            sub_pending = subscriber_signaller(
                                                &token_plain,
                                                &base_retained,
                                                &room_retained,
                                            )
                                            .ok();
                                        }
                                    } else {
                                        publishers = fresh_pubs;
                                        names = fresh_names;
                                        hidden_cameras.resize(publishers.len(), false);
                                    }
                                    last_stage_slot = None;
                                    sub_rebuild = Some((
                                        token_plain.clone(),
                                        publishers.clone(),
                                        room_retained.clone(),
                                        base_retained.clone(),
                                    ));
                                    pending_roster = None;
                                    roster_rebuild_due = None;
                                    roster_retry_after = None;
                                }
                                Err(error) => {
                                    tracing::warn!(
                                        error = %error,
                                        "could not read the roster after the tier2 seat reopen; the presence poll will catch up"
                                    );
                                }
                            }
                        }
                        Err(ReopenError::TerminalRemoved) => {
                            removed_terminal = true;
                            break;
                        }
                        Err(ReopenError::StaleCredential401) => {
                            tier2_error = Some(
                                "the room refused the seat (HTTP 401): unknown participant credential and stale rejoin is disabled"
                                    .to_string(),
                            );
                        }
                        Err(ReopenError::Terminal(sentence)) => tier2_error = Some(sentence),
                        Err(ReopenError::Retryable(sentence)) => tier2_error = Some(sentence),
                    }
                }
                // (2) Rebuild the subscriber from the retained inputs. A
                // solo host (no publishers yet) has nothing to offer; the
                // deferred build above owns that case.
                if tier2_error.is_none()
                    && sub_rebuild.as_ref().is_some_and(|sub| !sub.1.is_empty())
                {
                    let sub = sub_rebuild.as_ref().expect("checked above");
                    match rebuild_subscriber(
                        sub,
                        &names,
                        mix_rate,
                        mix_channels,
                        recorder.clone(),
                        events,
                        frames,
                        frame_gen,
                        last_stage_slot,
                        &hidden_cameras,
                    ) {
                        Ok((rebuilt, handle)) => {
                            pipeline = Some(rebuilt);
                            // FnF-4 (additive): fresh subscriber leg.
                            sub_stats = Some(handle);
                            prev_stats = None;
                            estimator.reset();
                            last_sent_quality = None;
                        }
                        Err(e) => tier2_error = Some(e),
                    }
                }
                // (3) Restart the publisher from the retained setup parts:
                // the mode, the requested mic selection and the current
                // mute choice, the fresh seat's signals, and the shared
                // atomics. The video receiver lives in the retained
                // media-loop slot and the camera PLI mask in
                // video_offer_retained, so the rebuilt publisher re-binds
                // both — even when the camera is off right now, because the
                // m-line must persist for a later toggle-on (off itself is
                // preserved by the supervisor and encoder threads).
                if tier2_error.is_none()
                    && let Some(mode) = publish_retained.clone()
                {
                    publisher = None;
                    let setup = SendSetup {
                        base: base_retained.clone(),
                        room: room_retained.clone(),
                        token: Secret::new(token_plain.clone()),
                        output_delay: Arc::clone(&output_delay),
                        recorder: recorder.clone(),
                        events: events.clone(),
                        mic_signals: Arc::clone(&mic_signals),
                        outbox: outbox.clone(),
                        video: video_offer_retained.clone(),
                        me: me.clone(),
                        screen: screen_offer_retained.as_ref().map(|offer| ScreenOffer {
                            pli: Arc::clone(&offer.pli),
                            open: Arc::clone(&offer.open),
                        }),
                        preview: Arc::clone(preview),
                        mic_level: Arc::clone(&mic_level),
                        mic_sel: mic_sel_current.clone(),
                        initial_mic_muted: self_muted,
                        aec_enabled: Arc::clone(&aec_enabled),
                        ns_enabled: Arc::clone(&ns_enabled),
                        hw_policy: Arc::clone(&hw_policy),
                        transport_stats: Arc::clone(&pub_stats),
                        channel_ready: Arc::clone(&channel_ready),
                    };
                    match AudioSend::start(mode, setup, video_rx_slot.clone()) {
                        Ok(p) => {
                            publisher = Some(p);
                            if video_rx_slot.is_some() {
                                let cam_on = camera.as_ref().is_some_and(|c| c.is_enabled());
                                if cam_on && let Some(pli) = &video_offer_retained {
                                    let bits = openroom_client_media::simulcast::Layer::Q.bit()
                                        | openroom_client_media::simulcast::Layer::H.bit();
                                    pli.fetch_or(bits, Ordering::AcqRel);
                                }
                                tracing::info!(
                                    "tier2 reconnect camera publisher reattached enabled={}",
                                    cam_on
                                );
                            }
                        }
                        Err(e) => tier2_error = Some(e),
                    }
                }
                // (4) Re-offer a share this client was presenting: the
                // restarted publisher's screen runtime is fresh, so the
                // SetScreen path re-claims and re-captures it.
                let was_self_presenter_now = was_self_presenter
                    .unwrap_or_else(|| last_share.presenter.as_deref() == Some(me.as_str()));
                if tier2_error.is_none()
                    && was_self_presenter_now
                    && screen_offer_retained.is_some()
                    && let Some(p) = &publisher
                {
                    p.set_screen(true, last_share_target.clone());
                }
                match tier2_error {
                    None => {
                        // A same-iteration recovery (state entered and left
                        // reconnecting within this pass) never reached the
                        // detector below, so announce it here; a recovery
                        // spanning passes is emitted by the detector.
                        if last_state_code == 0 && reconnect_state_code(sm.state()) != 0 {
                            tracing::info!("reconnect_succeeded");
                            events.send(Event::Reconnected);
                        }
                        sm.on_connected(now_ms);
                        prev_stats = None;
                        snapshot_count = 0;
                        // The fresh pipeline starts disconnected until its
                        // Connected event: reset the ICE edge detector with
                        // the stats baselines or the first connected=false
                        // stamp reads as a new disconnect (see the
                        // pipeline-death path, which resets both flags).
                        prev_step_connected = false;
                        last_step_connected = false;
                    }
                    Some(error) => {
                        tracing::warn!(error = %error, "tier2 rebuild failed");
                        match sm.on_rebuild_failed(now_ms) {
                            ReconnectAction::IceRestart => run_tier1 = true,
                            ReconnectAction::RebuildAll => pending_tier2 = true,
                            _ => {}
                        }
                    }
                }
            }
            if run_tier1 {
                tracing::info!("ice_restart_triggered tier1 subscriber rebuild");
                // Bounded: the SM itself escalates IceRestart to
                // RebuildAll (or GiveUp) after its ICE attempt budget, so
                // this loop cannot spin on a dead subscriber leg.
                for _ in 0..3 {
                    let result = match &sub_rebuild {
                        Some(sub) if !sub.1.is_empty() => rebuild_subscriber(
                            sub,
                            &names,
                            mix_rate,
                            mix_channels,
                            recorder.clone(),
                            events,
                            frames,
                            frame_gen,
                            last_stage_slot,
                            &hidden_cameras,
                        ),
                        _ => Err("no retained subscriber inputs".to_string()),
                    };
                    match result {
                        Ok((rebuilt, handle)) => {
                            pipeline = Some(rebuilt);
                            // FnF-4 (additive): fresh subscriber leg;
                            // prev_stats is already reset just below.
                            sub_stats = Some(handle);
                            estimator.reset();
                            last_sent_quality = None;
                            if last_state_code == 0 && reconnect_state_code(sm.state()) != 0 {
                                tracing::info!("reconnect_succeeded");
                                events.send(Event::Reconnected);
                            }
                            sm.on_connected(now_ms);
                            prev_stats = None;
                            snapshot_count = 0;
                            prev_step_connected = false;
                            last_step_connected = false;
                            break;
                        }
                        Err(error) => {
                            tracing::warn!(error = %error, "tier1 subscriber rebuild failed");
                            match sm.on_rebuild_failed(now_ms) {
                                ReconnectAction::IceRestart => continue,
                                ReconnectAction::RebuildAll => {
                                    pending_tier2 = true;
                                    break;
                                }
                                _ => break,
                            }
                        }
                    }
                }
            }
            // Transition events, once per state/attempt change: the final
            // state this iteration is compared with what the UI was last
            // told. A terminal failure is emitted exactly once (the latch
            // re-arms when the state leaves Failed, e.g. on a manual retry).
            let code = reconnect_state_code(sm.state());
            let attempt = sm.attempt();
            let entered = code != last_state_code;
            if code != 3 {
                reconnect_failed_emitted = false;
            }
            if entered {
                match code {
                    0 => {
                        if last_state_code != 0 {
                            tracing::info!(attempt, "reconnect_succeeded");
                            events.send(Event::Reconnected);
                        }
                    }
                    1 => tracing::info!(attempt, "reconnect_started"),
                    2 => tracing::info!(attempt, "reconnect_started"),
                    3 => {
                        tracing::warn!(attempts = attempt, "reconnect_failed");
                        if !reconnect_failed_emitted {
                            reconnect_failed_emitted = true;
                            events.send(Event::ReconnectFailed { attempts: attempt });
                        }
                    }
                    4 => tracing::info!(attempt, "reconnect_cancelled"),
                    _ => {}
                }
                last_state_code = code;
            }
            if (code == 1 || code == 2) && (entered || attempt != last_attempt_sent) {
                if !entered {
                    tracing::info!(attempt, "reconnect_attempt_scheduled");
                }
                events.send(Event::Reconnecting { attempt });
            }
            last_attempt_sent = attempt;
        }
    }

    // The camera's bounded shutdown (F8). Reached on every exit from the loop —
    // a leave, a dead seat, a session that ended — so a meeting never leaves a
    // device open. A healthy camera closes within a poll or two; a `frame()` pull
    // that never returns is detached and reported as `TimedOut`, never waited on
    // past the bound, so leaving cannot freeze on a stalled camera.
    //
    // The encoder is stopped first: it reads the camera through a `FrameReader`,
    // so it must be gone before the device is.
    if let Some(mut v) = video_send.take() {
        let s = v.stats();
        tracing::info!(
            frames = s.frames,
            q_encode_ms_avg = s.q_encode_ms_avg,
            h_encode_ms_avg = s.h_encode_ms_avg,
            demotions = s.demotions,
            promotions = s.promotions,
            governor_skips = s.governor_skips,
            encode_errors = s.encode_errors,
            queue_dropped = s.queue_dropped,
            pli_requests = s.pli_requests,
            pli_keyframes = s.pli_keyframes,
            pli_to_keyframe_ms_max = s.pli_to_keyframe_ms_max,
            "video send finished"
        );
        v.stop();
    }
    if let Some(c) = &mut camera {
        let t0 = Instant::now();
        let outcome = c.shutdown(SHUTDOWN_BOUND);
        tracing::info!(
            outcome = ?outcome,
            elapsed_ms = t0.elapsed().as_millis() as u64,
            opens = c.counters().opens,
            drops = c.counters().drops,
            "camera supervisor stopped"
        );
    }

    if let Some(r) = &recorder {
        let s = r.finish();
        let dropped: u64 = s.stages.iter().map(|st| st.dropped_blocks).sum();
        let capped: u64 = s.stages.iter().map(|st| st.capped_blocks).sum();
        tracing::warn!(
            dir = %s.dir.display(),
            rtp_packets = s.rtp_packets,
            rtp_dropped = s.rtp_dropped,
            reference_samples = s.reference_samples,
            dropped_blocks = dropped,
            capped_blocks = capped,
            "record mode finished: taps and the offline reference are on disk"
        );
    }
    // Whether the session ended *as a removal* rather than a plain end, so the
    // caller can report the cause it was told.
    Ok(removed_terminal || presence_signals.removed())
}

/// Write the record-mode taps and the offline reference before the measurement
/// path calls `process::exit`. A no-op unless `OPENROOM_RECORD` was on.
pub fn finish_record_on_exit() {
    openroom_client_media::record::finish_on_exit();
}

/// Read the camera's state and counters into the one value the UI and the log
/// use, so neither reads the supervisor twice and disagrees.
fn camera_reply(camera: &Camera) -> CameraReply {
    CameraReply {
        state: camera.state(),
        counters: camera.counters(),
        last_error: camera.last_error(),
    }
}

/// One line per minute of the audio path: every queue between the wire and the
/// speaker, the PLC rate, the drift ratio, the resyncs and the mouth-to-ear
/// estimate.
///
/// The stages no buffer of ours owns are named rather than faked: the network
/// shows as `arrival_delay_ms` (growth of `arrival - media`, which is what an
/// upstream queue produces), while the depacketiser and the decoder output hold
/// nothing — str0m hands up one whole unit per packet and the decode goes
/// straight into the jitter buffer.
///
/// Logged at `info`, through the process subscriber [`crate::logging::init`]
/// installs: stderr, and the rotating file beside it, so a defect that takes
/// minutes of real traffic to appear is readable after the meeting. It used to
/// be an `eprintln!` because the desktop app had no subscriber; now that it has
/// one, the line belongs on the same path as every other log line (and gets the
/// redaction pass for free).
fn log_audio(pipeline: &Pipeline) {
    let stats = pipeline.stats();
    let rate = f64::from(pipeline.sample_rate());
    tracing::info!(
        "audio device ring device_ms={:.1} blocks={} catchups={} resyncs={} capped={} \
dropped_frames={} xruns={} errors={} recovered={} stalls={} ring_dropped={}",
        f64::from(stats.device_queued_frames) / rate * 1000.0,
        stats.pacer.blocks,
        stats.pacer.catchups,
        stats.pacer.resyncs,
        stats.pacer.capped,
        stats.mix.dropped_frames,
        stats.device_underruns,
        stats.device_errors,
        stats.device_recoveries,
        stats.device_stalls,
        stats.device_dropped_frames,
    );
    for slot in &stats.slots {
        // Per-slot video accounting: access units offered, withheld by the step
        // budget or the governor, and pictures the decoder produced. The screen
        // has its own slot, so this row is the receive-side half of the
        // publish→forward→decode chain.
        if slot.offered > 0 {
            tracing::debug!(
                "video slot participant={} offered={} pictures={} skipped={} gops={} frozen={}",
                slot.label,
                slot.offered,
                slot.pictures,
                slot.skipped,
                slot.skipped_gops,
                slot.frozen_frames,
            );
        }
        let Some(a) = &slot.audio else {
            continue;
        };
        let jitter_rate = f64::from(openroom_client_media::jitter::RATE);
        tracing::info!(
            "audio path participant={} packets={} arrival_delay_ms={:.1} peak_arrival_ms={:.1} \
jitter_mean_ms={:.1} jitter_p50_ms={:.1} jitter_p95_ms={:.1} jitter_p99_ms={:.1} \
jitter_depth_ms={:.1} target_ms={:.1} mixer_ms={:.1} plc_frames={} plc_bursts={} \
concealed_frames={} forced_skip_frames={} talkspurts={} ratio={:.6} ratio_clamped={} \
resyncs={} path_underruns={} mouth_to_ear_ms={:.1}",
            slot.label,
            a.packets,
            a.jitter.arrival_delay_ms,
            a.jitter.peak_arrival_delay_ms,
            a.jitter.jitter_mean_ms,
            a.jitter.jitter_p50_ms,
            a.jitter.jitter_p95_ms,
            a.jitter.jitter_p99_ms,
            a.jitter_frames as f64 / jitter_rate * 1000.0,
            a.target_frames as f64 / jitter_rate * 1000.0,
            a.mixer_frames as f64 / rate * 1000.0,
            a.plc_frames,
            a.plc_bursts,
            a.jitter.concealed_frames,
            a.jitter.forced_skip_frames,
            a.talkspurts,
            a.jitter.ratio,
            a.jitter.ratio_clamped,
            a.jitter.resyncs,
            a.jitter.underruns,
            a.mouth_to_ear_ms,
        );
    }
}

/// Whether a publisher reports a microphone reply to the dock.
///
/// Only a publisher that carries a microphone reports one, and only once the
/// room's rules have arrived. A subscribe-only meeting has no publisher here at
/// all, so its dock draws no control.
fn reports_mic(mode: &Publish, rules_arrived: bool) -> bool {
    rules_arrived && mode.carries_microphone()
}

/// The microphone state the UI shows, read from the send path's one policy.
fn mic_reply(path: &SendPath) -> MicReply {
    let mic = path.mic();
    MicReply {
        sending: mic.sending(),
        control_enabled: mic.control_enabled(),
    }
}

/// One line per minute of the send path: whether the session is up, how many
/// packets reached the wire and how many were dropped (written before ICE/DTLS,
/// or refused by str0m), and what the capture-to-RTP path framed, encoded,
/// muted and sent. Symmetric with [`log_audio`] so a defect names its side.
fn log_send(path: &SendPath, sender: &AudioSender, output_delay: &AtomicU64) {
    let p = path.stats();
    let s = sender.stats();
    let (rate, channels) = path.capture_format();
    let block_frames = path.capture_block_frames();
    let period_ms = if rate > 0 {
        f64::from(block_frames) / f64::from(rate) * 1000.0
    } else {
        0.0
    };
    let queue_avg = if p.capture_drains > 0 {
        p.capture_queue_ms_sum as f64 / p.capture_drains as f64
    } else {
        0.0
    };
    let (frame_avg, encode_avg) = if p.encoded > 0 {
        (
            p.frame_age_us_sum as f64 / p.encoded as f64 / 1000.0,
            p.encode_us_sum as f64 / p.encoded as f64,
        )
    } else {
        (0.0, 0.0)
    };
    let frame_max = p.frame_age_us_max as f64 / 1000.0;
    // The Opus framing this run sends (20 ms default, 10 ms opt-in): a report
    // wants it beside the frame age it explains.
    let frame_samples = path.frame_samples();
    let frame_ms = frame_samples as f64 / f64::from(OPUS_RATE) * 1000.0;
    let dev_delay_ms = path.capture_delay_us_avg() as f64 / 1000.0;
    let dev_delay_p50_ms = path.capture_delay_us_pct(0.50) as f64 / 1000.0;
    let dev_delay_p95_ms = path.capture_delay_us_pct(0.95) as f64 / 1000.0;
    // Whether `dev_delay_ms` above is the backend's own measurement (`true`) or
    // a period-based floor the source derived because the backend reports no
    // capture instant (`false`). WASAPI populates none, so on Windows the number
    // is a device period and the line must not read as measured.
    let dev_delay_measured = path.capture_delay_is_backend();
    // F2: the device-layer delay as refreshed by `send_pass` on every tick
    // (capture callback gap + speaker buffer), beside the live estimate.
    // A silent far end is "none", not a stale number dressed as fresh.
    let aec_dev_delay_ms = path.device_delay_ms();
    // The two halves, so the sum is explainable rather than a mystery number:
    // on WSLg the speaker half is the RDP sink's own buffer (`pactl` measured
    // 578 ms of sink latency beside 27 ms of client buffer,
    // docs/perf/raw/step4-defect3-sink-latency-2026-11-25.txt), which no client
    // setting can shrink. The estimator searches 0–200 ms (`DelayEstimator`),
    // deliberately excluding that leg, so an estimate below a large device
    // delay is a window artefact, not a contradiction.
    let aec_cap_delay_ms = dev_delay_ms;
    let aec_out_delay_ms = output_delay.load(Ordering::Relaxed) as f64 / 1000.0;
    let aec_est_delay_ms = match path.estimated_delay_ms() {
        Some(ms) => format!("{ms:.1}"),
        None => "none".to_string(),
    };
    tracing::info!(
        "audio send capture_hz={} capture_ch={} period_frames={} period_ms={:.1} \
frame_samples={} frame_ms={:.1} dev_delay_ms={:.1} \
dev_delay_p50_ms={:.1} dev_delay_p95_ms={:.1} dev_delay_measured={} \
connected={} rtp_packets={} rtp_bytes={} rtp_dropped={} rtp_dropped_preconnect={} frames={} muted={} encoded={} sent={} \
encode_errors={} capture_overrun={} dev_dropped={} capture_queue_ms_avg={:.1} capture_queue_ms_max={} \
capture_queue_ms_max_connected={} \
frame_age_ms_avg={:.1} frame_age_ms_max={:.1} encode_us_avg={:.1} \
aec_dev_delay_ms={:.1} aec_cap_delay_ms={:.1} aec_out_delay_ms={:.1} \
aec_est_delay_ms={} aec_us_avg={:.1} aec_est_window_ms=200 canceller={} \
video_packets={} video_bytes={} video_dropped={} video_dropped_preconnect={} video_keyframe_requests={} \
ns={} ns_us_avg={:.1} fadein_done={} fadein_remaining_ms={}",
        rate,
        channels,
        block_frames,
        period_ms,
        frame_samples,
        frame_ms,
        dev_delay_ms,
        dev_delay_p50_ms,
        dev_delay_p95_ms,
        dev_delay_measured,
        sender.is_connected(),
        s.audio_packets,
        s.audio_bytes,
        s.audio_dropped,
        s.audio_dropped_preconnect,
        p.frames,
        p.muted,
        p.encoded,
        p.sent,
        p.encode_errors,
        p.capture_overrun,
        p.device_dropped,
        queue_avg,
        p.capture_queue_ms_max,
        p.capture_queue_ms_max_connected,
        frame_avg,
        frame_max,
        encode_avg,
        aec_dev_delay_ms,
        aec_cap_delay_ms,
        aec_out_delay_ms,
        aec_est_delay_ms,
        path.aec_us_avg(),
        path.canceller_name(),
        s.video_packets,
        s.video_bytes,
        s.video_dropped,
        s.video_dropped_preconnect,
        s.video_keyframe_requests,
        path.suppressor_name(),
        path.ns_us_avg(),
        path.fadein_done(),
        path.fadein_remaining_ms(),
    );
}

/// Enumerate the machine's microphones, speakers and cameras into one inventory,
/// off the UI thread. Called when the device modal opens and on its Refresh.
pub(crate) fn enumerate_devices() -> DeviceInventory {
    DeviceInventory {
        mics: device_select::sanitize_devices(enumerate_input()),
        speakers: device_select::sanitize_devices(enumerate_output()),
        cameras: device_select::sanitize_devices(crate::camera::enumerate()),
    }
}

#[cfg(feature = "audio-device")]
fn enumerate_input() -> Vec<(String, String, bool)> {
    openroom_client_media::device::enumerate_input()
}

#[cfg(not(feature = "audio-device"))]
fn enumerate_input() -> Vec<(String, String, bool)> {
    Vec::new()
}

#[cfg(feature = "audio-device")]
fn enumerate_output() -> Vec<(String, String, bool)> {
    openroom_client_media::device::enumerate_output()
}

#[cfg(not(feature = "audio-device"))]
fn enumerate_output() -> Vec<(String, String, bool)> {
    Vec::new()
}

/// Open the microphone `sel` names, or the OS default for
/// [`DeviceSelection::Default`]. Split from [`open_microphone`] so a mid-meeting
/// switch can name a device while the publisher path keeps its own error string.
#[cfg(feature = "audio-device")]
pub(crate) fn open_microphone_selected(
    sel: &DeviceSelection,
) -> Result<Box<dyn AudioCapture>, String> {
    let mic = openroom_client_media::device::open_input(sel)
        .map_err(|e| format!("cannot open the microphone: {e}"))?;
    tracing::info!(
        rate = mic.sample_rate(),
        channels = mic.channels(),
        selection = ?sel,
        "microphone opened"
    );
    Ok(Box::new(mic))
}

#[cfg(not(feature = "audio-device"))]
pub(crate) fn open_microphone_selected(
    _sel: &DeviceSelection,
) -> Result<Box<dyn AudioCapture>, String> {
    Err("this build has no audio device (no `audio-device` feature)".to_string())
}

#[cfg(feature = "audio-device")]
fn open_playback_selected(sel: &DeviceSelection) -> Result<Box<dyn Playback>, String> {
    let dev = openroom_client_media::device::open_output(sel)
        .map_err(|e| format!("cannot open the speaker: {e}"))?;
    tracing::info!(
        rate = dev.sample_rate(),
        channels = dev.channels(),
        selection = ?sel,
        "audio output device opened"
    );
    Ok(Box::new(dev))
}

#[cfg(not(feature = "audio-device"))]
fn open_playback_selected(_sel: &DeviceSelection) -> Result<Box<dyn Playback>, String> {
    Err("this build has no audio device (no `audio-device` feature)".to_string())
}

/// Applied on the media loop: reopen the speaker on `sel`, falling back to the
/// system default and then to a null sink, so a bad pick never kills the meeting.
fn build_switched_playback(sel: &DeviceSelection, on_loss: bool) -> Switched<Box<dyn Playback>> {
    switch_with("speaker", sel, on_loss, open_playback_selected, || {
        Box::new(NullDevice::new(MIX_RATE, MIX_CHANNELS))
    })
}

/// The speaker this meeting plays through.
///
/// With the `audio-device` feature the machine's real output device is opened
/// and its own rate and width become the mixer's — so the mix is converted once,
/// on the way in, and the speaker gets the buffer it asked for. If the device
/// cannot be opened (no card, no sound server, a permission) the null sink takes
/// over and the meeting is silent rather than broken: the mixer still runs under
/// real timing and its counters still mean something, which is what a machine
/// that cannot make a sound needs. Without the feature the null sink is the
/// build's only option, and nothing about the default build changes.
fn open_playback() -> Box<dyn Playback> {
    #[cfg(feature = "audio-device")]
    match openroom_client_media::device::CpalPlayback::open() {
        Ok(device) => {
            tracing::info!(
                rate = device.sample_rate(),
                channels = device.channels(),
                "audio output device opened"
            );
            return Box::new(device);
        }
        Err(e) => {
            tracing::warn!(error = %e, "no audio output device; mixing to a null sink");
        }
    }
    Box::new(NullDevice::new(MIX_RATE, MIX_CHANNELS))
}

/// Play a short test tone on the speaker the lobby picked, so the user hears
/// which device the meeting will use before joining.
///
/// The picked device is opened as picked — the test exists to prove *that*
/// device makes a sound, so a pick that will not open is a named error the lobby
/// turns into a notice rather than a silent fallback that would hide it. The
/// default pick follows the OS default, with the same null-sink fallback the
/// meeting uses on a machine with no output at all. A quarter-second 440 Hz tone
/// at the device's own rate and width is written, then drained with a bound so a
/// device that never reports progress cannot hang the lobby thread.
/// One tone at a time across the whole process: rapid Test-Speaker presses
/// (lobby or in-meeting Settings) must not stack overlapping chimes.
static TEST_TONE_PLAYING: AtomicBool = AtomicBool::new(false);

struct TestToneGuard;

impl Drop for TestToneGuard {
    fn drop(&mut self) {
        TEST_TONE_PLAYING.store(false, Ordering::Release);
    }
}

pub(crate) fn play_test_tone(sel: &DeviceSelection) -> Result<(), String> {
    // Debounce: a press while a tone is already playing is a silent no-op
    // success (the user already hears it), never a stacked second chime.
    if TEST_TONE_PLAYING.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    let _guard = TestToneGuard;
    let device = sel.id().unwrap_or("default");
    tracing::info!("speaker test started device={}", device);
    let mut playback: Box<dyn Playback> = if sel.is_default() {
        open_playback()
    } else {
        open_playback_selected(sel)?
    };
    let rate = playback.sample_rate().max(1);
    let channels = playback.channels().max(1) as usize;
    let frames = (rate / 4).max(1) as usize;
    let fade = (rate / 200).max(1) as f32;
    let mut buffer = Vec::with_capacity(frames * channels);
    for n in 0..frames {
        let t = n as f32 / rate as f32;
        let envelope = (n as f32).min((frames - n) as f32) / fade;
        let sample = (t * 440.0 * std::f32::consts::TAU).sin() * 0.2 * envelope.min(1.0);
        for _ in 0..channels {
            buffer.push(sample);
        }
    }
    playback.write(&buffer);
    let deadline = Instant::now() + Duration::from_millis(500);
    while playback.queued_frames() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    tracing::info!("speaker test finished device={}", device);
    Ok(())
}

/// The machine's microphone, for `OPENROOM_PUBLISH=mic`.
///
/// This is the WSLg input path the ear round uses: the device fills its own ring
/// in real time (it paces itself, so no [`Paced`] wrapper), and the send path
/// pulls from it each tick exactly as it pulls from the synthetic tone. Without
/// the `audio-device` feature there is no cpal, so this is a named error the
/// operator can act on rather than a silent no-mic run.
fn open_microphone() -> Result<Box<dyn AudioCapture>, String> {
    #[cfg(feature = "audio-device")]
    {
        let mic = openroom_client_media::device::CpalCapture::open()
            .map_err(|e| format!("cannot open the microphone: {e}"))?;
        tracing::info!(
            rate = mic.sample_rate(),
            channels = mic.channels(),
            "microphone opened (OPENROOM_PUBLISH=mic)"
        );
        Ok(Box::new(mic))
    }
    #[cfg(not(feature = "audio-device"))]
    {
        Err(
            "OPENROOM_PUBLISH=mic needs a client built with --features audio-device \
             (the default build has no cpal and so no microphone)"
                .to_string(),
        )
    }
}

/// This thread's own CPU: `utime + stime` from `/proc/thread-self/stat`.
///
/// `thread-self` is the kernel's symlink to the calling thread's `/proc` entry,
/// so the number is the pipeline's cost — session pump, decoders, mixer — and
/// not the process's. That is what the governor's budget is in cores of, per
/// ADR-0027; see [`crate::procstat`] for the file format and the tick rate.
///
/// `None` on a host without `/proc` (Windows), where the governor has no
/// measurement and therefore does nothing — the honest behaviour.
fn thread_ticks() -> Option<u64> {
    crate::procstat::ticks("/proc/thread-self/stat")
}

/// The server's address, from the base URL. Only the route is used, so the HTTP
/// port is a fine stand-in for the SFU's UDP one.
///
/// IPv4 is preferred over IPv6 when a name resolves to both, for the same
/// reason the HTTP transport now tries every address: this product's dev server
/// binds the IPv4 loopback, and `localhost` on Windows offers `[::1]` first. An
/// IPv6-only host still gets its IPv6 address.
fn route(base: &str) -> Option<SocketAddr> {
    let rest = base.strip_prefix("http://")?;
    let authority = rest.split('/').next()?;
    let hostport = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:80")
    };
    let addrs: Vec<SocketAddr> = hostport.to_socket_addrs().ok()?.collect();
    addrs
        .iter()
        .copied()
        .find(SocketAddr::is_ipv4)
        .or_else(|| addrs.first().copied())
}

/// The texture id a live tile uses, so it cannot collide with the synthetic
/// grid's ids (which count from one).
pub fn live_id(slot: usize) -> u64 {
    LIVE_ID_BASE + slot as u64
}

/// What one presence tick should do about the deferred receive half.
#[derive(Debug, PartialEq)]
enum Deferred {
    /// Build the subscriber now with this roster.
    Build {
        pubs: Vec<String>,
        names: std::collections::BTreeMap<String, String>,
    },
    /// Hold the signaller and try again later. `drop_retry` is set when a roster
    /// change left nothing to offer, so a retry for a participant who has gone
    /// does not survive.
    Hold { drop_retry: bool },
}

/// Decide what the deferred receive half does on this presence tick.
///
/// `fresh` is the roster read this tick, present only when the presence version
/// moved. A roster that differs from the one that last failed supersedes it and
/// is built at once; otherwise only the stored retry's timer may fire, so
/// presence churn (a speaking or chat update bumps the version) cannot spin a
/// fresh offer every poll. An empty fresh roster means this client is alone
/// again and drops any stale retry.
fn deferred_decision(
    fresh: Option<(Vec<String>, std::collections::BTreeMap<String, String>)>,
    retry: Option<&(
        Vec<String>,
        std::collections::BTreeMap<String, String>,
        Instant,
    )>,
    now: Instant,
) -> Deferred {
    match fresh {
        Some((pubs, names)) if retry.map(|(r, rn, _)| (r, rn)) != Some((&pubs, &names)) => {
            if pubs.is_empty() {
                Deferred::Hold { drop_retry: true }
            } else {
                Deferred::Build { pubs, names }
            }
        }
        _ => match retry {
            Some((pubs, names, at)) if now >= *at => Deferred::Build {
                pubs: pubs.clone(),
                names: names.clone(),
            },
            _ => Deferred::Hold { drop_retry: false },
        },
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use openroom_client_media::device_select::DeviceId;

    /// A roster entry for the pure roster tests: only the fields the
    /// subscriber publisher list reads are varied.
    fn roster_entry(id: &str, name: &str) -> RosterEntry {
        RosterEntry {
            participant_id: id.to_string(),
            name: name.to_string(),
            role: "guest".to_string(),
            mic_muted: false,
            camera_off: false,
            host_muted: false,
            hand_raised: false,
            speaking: false,
        }
    }

    #[test]
    fn resolve_stage_slot_maps_a_presenter_to_the_screen_half() {
        let publishers = vec!["bob".to_string(), "carol".to_string()];
        assert_eq!(
            resolve_stage_slot(&publishers, Some("bob")),
            Some(2),
            "bob's screen is the first screen slot after the two cameras"
        );
        assert_eq!(resolve_stage_slot(&publishers, Some("carol")), Some(3));
        assert_eq!(
            resolve_stage_slot(&publishers, Some("dave")),
            None,
            "a presenter who is not a publisher has no slot"
        );
        assert_eq!(resolve_stage_slot(&publishers, None), None);
        assert_eq!(resolve_stage_slot(&[], Some("bob")), None);
    }

    #[test]
    fn roster_rebuild_action_respects_pending_debounce_pipeline_and_retry() {
        let now = Instant::now();
        let due = now + Duration::from_millis(400);
        let retry = now + Duration::from_secs(1);
        assert!(
            !roster_rebuild_action(true, false, Some(due), None, now + Duration::from_secs(2)),
            "no pending roster must not rebuild"
        );
        assert!(
            !roster_rebuild_action(false, true, Some(due), None, now + Duration::from_secs(2)),
            "no pipeline must not rebuild"
        );
        assert!(
            !roster_rebuild_action(true, true, Some(due), None, due - Duration::from_millis(1)),
            "a pending roster rebuilt before its debounce"
        );
        assert!(
            roster_rebuild_action(true, true, Some(due), None, due),
            "at the debounce deadline the rebuild must run"
        );
        assert!(
            roster_rebuild_action(true, true, Some(due), None, due + Duration::from_millis(1)),
            "after the debounce deadline the rebuild must run"
        );
        assert!(
            !roster_rebuild_action(
                true,
                true,
                Some(due),
                Some(retry),
                retry - Duration::from_millis(1)
            ),
            "a failed rebuild retried before its backoff"
        );
        assert!(
            roster_rebuild_action(true, true, Some(due), Some(retry), retry),
            "at the retry deadline the rebuild must run again"
        );
        assert!(
            !roster_rebuild_action(true, true, None, None, due),
            "a pending roster with no deadline must not rebuild"
        );
    }

    #[test]
    fn roster_differs_reads_late_joins_rejoins_and_ignores_name_only_changes() {
        let me = "me";
        let roster = |members: &[(&str, &str)]| -> Vec<RosterEntry> {
            members
                .iter()
                .map(|(id, name)| roster_entry(id, name))
                .collect()
        };
        // Initial: bob publishes, the subscriber was offered [bob].
        let (pubs, names) = roster_publishers(&roster(&[("me", "Me"), ("bob", "Bob")]), me);
        assert_eq!(pubs, vec!["bob".to_string()]);
        assert_eq!(names.get("bob").map(String::as_str), Some("Bob"));
        assert!(!roster_differs(&pubs, &["bob".to_string()]));

        // Test A: a late Web join adds an id -> the offered list differs.
        let (late, _) = roster_publishers(
            &roster(&[("me", "Me"), ("bob", "Bob"), ("carol", "Carol")]),
            me,
        );
        assert_eq!(late, vec!["bob".to_string(), "carol".to_string()]);
        assert!(roster_differs(&pubs, &late));

        // Test B: a reload/rejoin replaces bob with a new id -> differs, and
        // applying the new roster resolves the new presenter to a Stage slot.
        let (rejoined, _) = roster_publishers(
            &roster(&[("me", "Me"), ("bob2", "Bob"), ("carol", "Carol")]),
            me,
        );
        assert_eq!(rejoined, vec!["bob2".to_string(), "carol".to_string()]);
        assert!(roster_differs(&late, &rejoined));
        assert_eq!(
            resolve_stage_slot(&late, Some("bob2")),
            None,
            "the new presenter is not in the old publisher list"
        );
        assert_eq!(
            resolve_stage_slot(&rejoined, Some("bob2")),
            Some(2),
            "after applying the new roster the new presenter resolves"
        );

        // The same id list with a renamed participant (or speaking/chat
        // changes) leaves the list equal: no rebuild.
        let (same_ids, renamed) = roster_publishers(
            &roster(&[("me", "Me"), ("bob2", "Bobby"), ("carol", "Carol")]),
            me,
        );
        assert!(!roster_differs(&rejoined, &same_ids));
        assert_eq!(renamed.get("bob2").map(String::as_str), Some("Bobby"));

        // A removed publisher differs; order is part of the contract.
        let (removed, _) = roster_publishers(&roster(&[("me", "Me"), ("carol", "Carol")]), me);
        assert!(roster_differs(&late, &removed));
        assert!(roster_differs(
            &late,
            &["carol".to_string(), "bob".to_string()]
        ));
    }

    #[test]
    fn an_empty_roster_retires_instead_of_rebuilding() {
        // The last other participant leaves: the roster implies no publishers,
        // which cannot be offered; the pipeline must retire, not rebuild-retry.
        let solo = vec![roster_entry("me", "Me")];
        let (pubs, names) = roster_publishers(&solo, "me");
        assert!(pubs.is_empty(), "only this client remains");
        let pending = Some((pubs, names));
        assert!(
            roster_rebuild_is_empty(&pending),
            "an empty pending roster must take the retire path"
        );
        let pending = Some((vec!["bob".to_string()], BTreeMap::new()));
        assert!(
            !roster_rebuild_is_empty(&pending),
            "a non-empty roster is the rebuild path"
        );
        assert!(!roster_rebuild_is_empty(&None));
    }

    #[test]
    fn periodic_events_are_latest_wins_and_control_events_stay_ordered_under_the_cap() {
        let (sink, mut inbox) = event_channel();
        // Push A then B before draining: only B is observed, and the
        // superseded A is counted as coalesced.
        sink.send(Event::NetQuality {
            quality: NetQuality::Good,
            rtt_ms: Some(1.0),
            loss_pct: None,
        });
        sink.send(Event::NetQuality {
            quality: NetQuality::Poor,
            rtt_ms: Some(42.0),
            loss_pct: Some(5.0),
        });
        match inbox.try_recv() {
            Some(Event::NetQuality {
                quality,
                rtt_ms,
                loss_pct,
            }) => {
                assert_eq!(quality, NetQuality::Poor);
                assert_eq!(rtt_ms, Some(42.0));
                assert_eq!(loss_pct, Some(5.0));
            }
            other => panic!("expected the latest NetQuality, got {other:?}"),
        }
        assert!(
            inbox.try_recv().is_none(),
            "the coalesced event arrived twice"
        );
        assert_eq!(sink.coalesced(), 1, "the superseded event was not counted");

        // Video nudges coalesce the same way.
        sink.video_frame(1);
        sink.video_frame(7);
        match inbox.try_recv() {
            Some(Event::VideoFrame { generation }) => assert_eq!(generation, 7),
            other => panic!("expected the latest VideoFrame nudge, got {other:?}"),
        }
        assert!(inbox.try_recv().is_none());

        // Control events stay in order up to the bounded capacity; while the
        // queue is full one more overflows and the newest is dropped without
        // panicking, counted, never growing the queue.
        for attempt in 0..(EVENT_CONTROL_CAP as u32) {
            sink.send(Event::Reconnecting { attempt });
        }
        assert_eq!(
            sink.dropped_control(),
            0,
            "an event within the cap was counted as dropped"
        );
        sink.send(Event::Reconnecting { attempt: 9_999 });
        assert_eq!(sink.dropped_control(), 1, "the overflow was not counted");
        for attempt in 0..(EVENT_CONTROL_CAP as u32) {
            match inbox.try_recv() {
                Some(Event::Reconnecting { attempt: got }) => assert_eq!(got, attempt),
                other => panic!("control event {attempt} out of order: {other:?}"),
            }
        }
        assert!(
            inbox.try_recv().is_none(),
            "the dropped overflow event was delivered"
        );
        assert_eq!(inbox.dropped_control(), 1);
        // Once the UI drains, the bounded queue accepts control events again.
        sink.send(Event::Reconnecting { attempt: 4_242 });
        match inbox.try_recv() {
            Some(Event::Reconnecting { attempt }) => assert_eq!(attempt, 4_242),
            other => panic!("the queue did not recover after draining: {other:?}"),
        }
        assert_eq!(sink.coalesced(), 2);
    }

    #[test]
    fn video_nudge_is_idle_with_no_requests() {
        let start = Instant::now();
        let mut nudge = VideoNudge::default();
        for ms in 0..1_000u64 {
            let now = start + Duration::from_millis(ms * 7);
            assert!(!nudge.due(now), "an idle coalescer emitted at {ms} ms");
        }
    }

    #[test]
    fn video_nudge_first_request_emits_immediately() {
        let t0 = Instant::now();
        let mut nudge = VideoNudge::default();
        assert!(!nudge.due(t0), "an empty coalescer emitted");
        nudge.request();
        assert!(
            nudge.due(t0),
            "the first pending picture was held back by an interval"
        );
        assert!(!nudge.due(t0), "one request emitted twice");
        // Inside the interval a new request waits, and more requests coalesce
        // into the single trailing emit.
        nudge.request();
        assert!(!nudge.due(t0 + Duration::from_millis(10)));
        nudge.request();
        assert!(nudge.due(t0 + VIDEO_NUDGE_INTERVAL));
        assert!(!nudge.due(t0 + Duration::from_secs(5)));
        // An immediate rare-event nudge forgets the pending request.
        nudge.request();
        nudge.clear_pending();
        assert!(!nudge.due(t0 + Duration::from_secs(10)));
    }

    #[test]
    fn video_nudge_caps_a_burst_at_30hz_and_keeps_the_final_frame() {
        let start = Instant::now();
        let mut nudge = VideoNudge::default();
        let mut emits: Vec<Instant> = Vec::new();
        let mut requests = 0u32;
        let mut last_request: Option<Instant> = None;
        for ms in 0..=1_200u64 {
            let now = start + Duration::from_millis(ms);
            // 60 pictures over the first second, one every 16 ms.
            if ms <= 944 && ms % 16 == 0 {
                nudge.request();
                requests += 1;
                last_request = Some(now);
            }
            if nudge.due(now) {
                emits.push(now);
            }
        }
        assert_eq!(requests, 60, "the burst was not 60 pictures");
        let last_request = last_request.expect("the burst issued requests");
        let in_first_second = emits
            .iter()
            .filter(|t| **t <= start + Duration::from_secs(1))
            .count();
        assert!(
            (1..=30).contains(&in_first_second),
            "the burst emitted {in_first_second} nudges in one second"
        );
        assert_eq!(emits[0], start, "the first picture was not emitted at once");
        for pair in emits.windows(2) {
            assert!(
                pair[1].saturating_duration_since(pair[0]) >= VIDEO_NUDGE_INTERVAL,
                "nudges {:?} and {:?} were closer than the 30 Hz interval",
                pair[0],
                pair[1]
            );
        }
        let trailing = emits.iter().filter(|t| **t > last_request).count();
        assert_eq!(
            trailing, 1,
            "the burst did not flush exactly one trailing nudge for its final picture"
        );
        // Nothing is pending afterwards: no further wakeups without pictures.
        assert!(!nudge.due(start + Duration::from_secs(30)));
    }

    // The deferred receive build waits for a roster change or its retry timer;
    // these pin the decision so a revert of either half fails a test.

    /// Records the camera reports a state machine sends, standing in for the
    /// room socket the real outbox writes to.
    #[derive(Default)]
    struct ReportLog(std::sync::Mutex<Vec<bool>>);

    impl CameraReports for ReportLog {
        fn set_camera_off(&self, off: bool) {
            self.0.lock().expect("report log").push(off);
        }
    }

    impl ReportLog {
        fn reports(&self) -> Vec<bool> {
            self.0.lock().expect("report log").clone()
        }
    }

    fn a_self_view() -> SelfView {
        SelfView {
            slot: Arc::new(std::sync::Mutex::new(Some(crate::screen::PreviewFrame {
                generation: 3,
                frame: Arc::new(YuvFrame::black(64, 36)),
            }))),
            epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    #[test]
    fn a_camera_toggle_reports_the_flag_and_retires_the_self_view() {
        // The dock's control and the measurement driver both reach the room
        // through `apply_camera_control`; without its report a camera-off peer
        // keeps its frozen tile and the SFU keeps asking it for keyframes.
        let camera = Camera::start_selected(
            crate::camera::Source::Synthetic,
            false,
            &DeviceSelection::Default,
        )
        .expect("a synthetic camera");
        let log = ReportLog::default();
        let view = a_self_view();
        let mut reported = None;
        apply_camera_control(Some(&camera), false, &log, &view, &mut reported);
        assert_eq!(
            log.reports(),
            vec![true],
            "a release was not reported to the room"
        );
        assert_eq!(reported, Some(true));
        assert_eq!(
            view.epoch.load(Ordering::Acquire),
            1,
            "the stop did not bump the self-view epoch"
        );
        assert!(
            view.slot.lock().expect("the slot lock").is_none(),
            "the pressed frame outlived the release"
        );

        apply_camera_control(Some(&camera), true, &log, &view, &mut reported);
        assert_eq!(
            log.reports(),
            vec![true, false],
            "the resume was not reported to the room"
        );
        assert_eq!(reported, Some(false));
        assert_eq!(
            view.epoch.load(Ordering::Acquire),
            1,
            "a resume must not retire the self-view"
        );

        // A build with no camera (the measurement driver's device-less case)
        // has nothing to turn on: `on` must still report `off`, never a phantom
        // camera the room would draw as video that cannot arrive.
        let log = ReportLog::default();
        apply_camera_control(None, true, &log, &view, &mut reported);
        assert_eq!(
            log.reports(),
            vec![true],
            "a device-less request reported a camera this client does not have"
        );
        assert_eq!(reported, Some(true));
        assert_eq!(
            view.epoch.load(Ordering::Acquire),
            1,
            "a device-less request retired the self-view"
        );
    }

    #[test]
    fn a_device_loss_and_recovery_reach_the_room_once_each() {
        // The supervisor owns the device: an unplugged camera (Lost, Retrying,
        // Paused) produces nothing, so the room must be told off, and only a
        // change is news. `Opening` is a device coming up, not a statement
        // about what the room should draw.
        let log = ReportLog::default();
        let mut reported = Some(false);
        for state in [
            CameraState::Opening,
            CameraState::Running,
            CameraState::Lost,
            CameraState::Retrying,
            CameraState::Lost,
            CameraState::Opening,
            CameraState::Running,
            CameraState::Off,
            CameraState::Stopped,
        ] {
            report_camera_state(&log, &mut reported, state);
        }
        assert_eq!(
            log.reports(),
            vec![true, false, true],
            "a transition reported the wrong number of times"
        );
        assert_eq!(reported, Some(true));
    }

    fn roster(ids: &[&str]) -> (Vec<String>, std::collections::BTreeMap<String, String>) {
        let pubs = ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let names = ids
            .iter()
            .map(|s| (s.to_string(), s.to_string()))
            .collect::<std::collections::BTreeMap<_, _>>();
        (pubs, names)
    }

    #[test]
    fn a_changed_roster_supersedes_the_retry_timer() {
        let now = Instant::now();
        let (a, an) = roster(&["a"]);
        let failed = (a, an, now + Duration::from_secs(60));
        assert_eq!(
            deferred_decision(Some(roster(&["b"])), Some(&failed), now),
            Deferred::Build {
                pubs: vec!["b".to_string()],
                names: roster(&["b"]).1,
            },
            "a changed roster must not wait for the retry timer"
        );
    }

    #[test]
    fn presence_churn_alone_does_not_spin_the_offer() {
        let now = Instant::now();
        let (a, an) = roster(&["a"]);
        let failed = (a, an, now + Duration::from_secs(60));
        // A fresh read of the identical roster - a speaking or chat frame bumped
        // the version - must honour the timer, not re-offer every poll.
        assert_eq!(
            deferred_decision(Some(roster(&["a"])), Some(&failed), now),
            Deferred::Hold { drop_retry: false },
            "an unchanged roster must honour the retry timer"
        );
    }

    #[test]
    fn the_retry_timer_builds_once_it_is_due() {
        let now = Instant::now();
        let (a, an) = roster(&["a"]);
        let failed = (a.clone(), an.clone(), now - Duration::from_secs(1));
        assert_eq!(
            deferred_decision(None, Some(&failed), now),
            Deferred::Build { pubs: a, names: an },
            "a due retry must rebuild without a new roster"
        );
    }

    #[test]
    fn an_empty_new_roster_drops_the_retry() {
        let now = Instant::now();
        let (a, an) = roster(&["a"]);
        let failed = (a, an, now + Duration::from_secs(60));
        // The last other participant left: the stored retry is for a gone id and
        // must not survive to be offered.
        assert_eq!(
            deferred_decision(Some(roster(&[])), Some(&failed), now),
            Deferred::Hold { drop_retry: true },
            "a roster that emptied must drop the retry"
        );
    }

    #[test]
    fn alone_with_no_retry_holds_the_signaller() {
        let now = Instant::now();
        assert_eq!(
            deferred_decision(Some(roster(&[])), None, now),
            Deferred::Hold { drop_retry: true }
        );
        assert_eq!(
            deferred_decision(None, None, now),
            Deferred::Hold { drop_retry: false }
        );
    }

    #[test]
    fn a_stopped_camera_leaves_no_self_view_frame() {
        // Off, Lost, Retrying: the media loop empties the slot. A frozen face
        // must not outlive the camera's last frame.
        let slot: CameraPreviewSlot = Arc::new(Mutex::new(Some(crate::screen::PreviewFrame {
            generation: 1,
            frame: Arc::new(YuvFrame::black(320, 180)),
        })));
        crate::video::clear_camera_preview(&slot);
        assert!(
            slot.lock().expect("the slot lock").is_none(),
            "clearing a stopped camera left its last frame behind"
        );
    }

    #[test]
    fn clearing_survives_a_poisoned_self_view_slot() {
        // A UI thread that panicked while cloning the frame poisons the lock.
        // The face must still come off the screen.
        let slot: CameraPreviewSlot = Arc::new(Mutex::new(Some(crate::screen::PreviewFrame {
            generation: 1,
            frame: Arc::new(YuvFrame::black(2, 2)),
        })));
        let poison = Arc::clone(&slot);
        let _ = std::thread::spawn(move || {
            let _guard = poison.lock().expect("the slot lock");
            panic!("poison the slot");
        })
        .join();
        crate::video::clear_camera_preview(&slot);
        let cleared = match slot.lock() {
            Ok(held) => held.is_none(),
            Err(poisoned) => poisoned.into_inner().is_none(),
        };
        assert!(cleared, "a poisoned slot kept a stale self-view frame");
    }

    #[test]
    fn the_route_comes_from_the_base_url_not_a_guess() {
        assert_eq!(
            route("http://127.0.0.1:8080"),
            Some("127.0.0.1:8080".parse().unwrap())
        );
        // A base with a path prefix still routes by authority.
        assert_eq!(
            route("http://127.0.0.1:9000/zr"),
            Some("127.0.0.1:9000".parse().unwrap())
        );
        // https is not a base this client speaks; no route, no candidate.
        assert_eq!(route("https://meet.example"), None);
    }

    #[test]
    fn live_and_synthetic_tile_ids_cannot_collide() {
        // The synthetic grid allocates ids from one, incrementing; the live base
        // is far above any count of grids that could ever run.
        assert!(live_id(0) > 1_000_000);
        assert_ne!(live_id(0), live_id(1));
    }

    #[test]
    fn the_screen_control_file_reads_only_start_and_stop() {
        // The measurement-only share driver: an unknown verb, an empty file and
        // a missing file must all be "no change", or a stale verb would re-fire
        // the claim on every poll.
        let path = std::env::temp_dir().join(format!(
            "zr-screen-ctl-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("the clock is after 1970")
                .as_nanos()
        ));
        std::fs::write(&path, "start\n").expect("write the control file");
        assert_eq!(
            read_screen_control(&path),
            Some(true),
            "start arms the share"
        );
        std::fs::write(&path, "stop").expect("write the control file");
        assert_eq!(read_screen_control(&path), Some(false), "stop releases it");
        std::fs::write(&path, "pause").expect("write the control file");
        assert_eq!(
            read_screen_control(&path),
            None,
            "an unknown verb is no change"
        );
        std::fs::write(&path, "").expect("write the control file");
        assert_eq!(
            read_screen_control(&path),
            None,
            "an empty file is no change"
        );
        std::fs::remove_file(&path).expect("remove the control file");
        assert_eq!(
            read_screen_control(&path),
            None,
            "a missing file is no change"
        );
    }

    #[test]
    fn a_chosen_display_reaches_the_share_command() {
        // The dock picks a display; the send path must forward that exact
        // target, or the picker would silently capture the primary and the row
        // the user chose would be a lie.
        let (tx, rx) = mpsc::channel::<SendCmd>();
        let send = AudioSend {
            commands: Some(tx),
            reference: None,
            worker: None,
        };
        send.set_screen(true, CaptureTarget::Monitor(1));
        match rx.try_recv() {
            Ok(SendCmd::Share { on, target }) => {
                assert!(on, "a start must carry on = true");
                assert_eq!(target, CaptureTarget::Monitor(1));
            }
            _ => panic!("set_screen did not forward a Share command"),
        }
    }

    #[test]
    fn a_dispatched_start_reports_claiming_before_the_floor_answers() {
        // `apply_share` sends the in-flight reply itself, before it hands the
        // start to the runtime, so the dock shows "Starting..." for the whole
        // claim round trip. Deleting that send must fail here: the first reply
        // would then be the runtime's own notice, not the claiming one.
        struct StubFloor;
        impl Floor for StubFloor {
            fn claim(&self) -> Result<(), String> {
                Ok(())
            }
            fn release(&self) -> Result<(), String> {
                Ok(())
            }
        }
        let open: crate::screen::OpenSource =
            Arc::new(|_: CaptureTarget| Err("no capture in this test".to_string()));
        // `allow` is false on purpose: the runtime refuses the start at once,
        // so the only reply the dock can get before that refusal is the
        // claiming one, and the assertion isolates it.
        let mut runtime = ScreenRuntime::new(
            StubFloor,
            Arc::new(AtomicU64::new(0)),
            true,
            false,
            open,
            Arc::new(Mutex::new(None)),
            crate::settings::hw_policy_atomic(crate::settings::HwEncodeChoice::Software),
        );
        let (tx, mut rx) = event_channel();
        apply_share(Some(&mut runtime), true, CaptureTarget::Primary, &tx);
        let mut replies = Vec::new();
        while let Some(event) = rx.try_recv() {
            if let Event::Screen(reply) = event {
                replies.push(reply);
            }
        }
        assert_eq!(
            replies.first(),
            Some(&share_claiming()),
            "a dispatched start must report the in-flight state first"
        );
    }

    #[test]
    fn a_meeting_starts_with_the_share_control_its_offer_can_back() {
        // Backed: a screen m-line was offered, so the control starts pressable.
        assert_eq!(
            initial_screen_reply(true),
            ScreenReply {
                sharing: false,
                claiming: false,
                control: true,
                error: None,
                target_closed: false,
                tab_paused: false,
                tab_closed: false,
            }
        );
        // No screen source (a build that cannot capture, or no publisher):
        // drawn but disabled, never omitted. This is the operator's defect - a
        // normal join showed no Share button.
        assert_eq!(
            initial_screen_reply(false),
            ScreenReply {
                sharing: false,
                claiming: false,
                control: false,
                error: None,
                target_closed: false,
                tab_paused: false,
                tab_closed: false,
            }
        );
    }

    #[test]
    fn a_meeting_offer_pairs_the_publisher_the_screen_and_the_reply() {
        // The decision `run_inner` delegates to: a screen source with no
        // `OPENROOM_PUBLISH` selects the product publisher, offers a Screen m-line
        // and starts the control pressable. A call-site revert (ignoring the
        // source) is caught by `-D warnings`: `screen_source` becomes unused,
        // and `source_from_env` left with no caller.
        let open: OpenSource =
            Arc::new(openroom_client_media::screen_source::ScreenSource::from_target);
        let (publish, offer, reply) = meeting_offer(None, Some(Arc::clone(&open)));
        assert!(
            matches!(publish, Some(Publish::Product)),
            "a source with no OPENROOM_PUBLISH must open the product publisher"
        );
        assert!(
            offer.is_some(),
            "a publisher with a source must offer a Screen m-line"
        );
        assert!(reply.control, "an offered share must start pressable");

        // A named measurement source still wins and still offers the screen.
        let (publish, offer, reply) = meeting_offer(Some(Publish::Tone), Some(open));
        assert!(matches!(publish, Some(Publish::Tone)));
        assert!(offer.is_some());
        assert!(reply.control);

        // No source: a data-only publisher (the data channels still want a
        // leg), no screen offer, and the dock draws the control disabled
        // rather than omitting it.
        let (publish, offer, reply) = meeting_offer(None, None);
        assert!(matches!(publish, Some(Publish::DataOnly)));
        assert!(offer.is_none());
        assert!(!reply.control, "no offer means a disabled control");
    }

    #[test]
    fn a_meeting_always_opens_a_publisher_and_a_screen_selects_the_product_one() {
        // The selection that makes the reported fix work: with `OPENROOM_PUBLISH`
        // unset a meeting that can capture opens the product publisher (and so
        // offers a screen m-line), and one that cannot still opens the
        // data-only publisher so the room's channels exist. A named
        // measurement source always wins.
        assert!(matches!(publish_for(None, true), Some(Publish::Product)));
        assert!(matches!(publish_for(None, false), Some(Publish::DataOnly)));
        assert!(matches!(
            publish_for(Some(Publish::Tone), true),
            Some(Publish::Tone)
        ));
        assert!(matches!(
            publish_for(Some(Publish::Tone), false),
            Some(Publish::Tone)
        ));
    }

    #[test]
    fn every_media_publisher_carries_a_microphone() {
        // The product's interactive meeting opens the machine's microphone, so
        // its publisher carries one too and the dock draws a Mute control over
        // it. The measurement sources all carry audio a mute acts on; the
        // exhaustive match in `carries_microphone` makes a new variant a compile
        // error here rather than a silent "no control". The data-only publisher
        // is the exception: it offers no audio m-line.
        assert!(Publish::Product.carries_microphone());
        assert!(Publish::Mic.carries_microphone());
        assert!(Publish::Tone.carries_microphone());
        assert!(Publish::Speech("speech.wav".into()).carries_microphone());
        assert!(!Publish::DataOnly.carries_microphone());
    }

    #[test]
    fn a_microphone_publisher_reports_its_first_reply_once_the_rules_arrive() {
        // The first reply draws the dock's Mute control. Every publisher carries
        // a microphone now, but none reports one before the room's rules have
        // arrived.
        assert!(reports_mic(&Publish::Mic, true));
        assert!(reports_mic(&Publish::Tone, true));
        assert!(reports_mic(&Publish::Product, true));
        assert!(!reports_mic(&Publish::Mic, false));
        // The data-only publisher has no microphone to report.
        assert!(!reports_mic(&Publish::DataOnly, true));
    }

    #[test]
    fn a_rule_change_is_reported_by_a_publisher_that_has_a_microphone() {
        // A publisher whose capture carries a microphone must report a detected
        // room-rule change so the dock's control follows the policy. This drives
        // the send loop's exact rule-change arm; the suppression case (no
        // microphone) is the data-only publisher, whose leg has no audio m-line.
        for mode in [&Publish::Product, &Publish::Mic] {
            let report_mic = mode.carries_microphone();
            let (_cmd_tx, cmd_rx) = mpsc::channel::<SendCmd>();
            let (_ref_tx, ref_rx) = mpsc::sync_channel::<Reference>(REFERENCE_QUEUE_CAP);
            let (ev_tx, mut ev_rx) = event_channel();
            // The signals stay at their pre-join defaults (`mode()` is `None`,
            // `host_muted()` is false), while the state says the last pass saw a
            // host mute under an `allow` room. This pass detects a host unmute and
            // reports it.
            let mic = openroom_client_media::seat::MicSignals::default();
            let output_delay = AtomicU64::new(0);
            let mic_level: MicLevel = Arc::new(AtomicU32::new(0));
            let mut path = SendPath::new(
                silent_capture(),
                Box::new(
                    OpusPureEncoder::new(OPUS_RATE, 1, encode_config()).expect("an Opus encoder"),
                ),
                Box::new(NoCanceller),
                MicPolicy::new(),
            )
            .expect("a send path over the silent capture");
            let mut session = CountingSession {
                sent: Arc::new(AtomicU64::new(0)),
                stop: Arc::new(AtomicBool::new(false)),
                served: 0,
            };
            let mut state = SendState::new();
            state.applied_mode = Some(MicMode::Allow);
            state.applied_host_muted = Some(true);
            let mut tell = |_muted: bool| {};
            let _ = send_pass(
                &mut path,
                &mut session,
                &cmd_rx,
                &ref_rx,
                None,
                None,
                &output_delay,
                &mic,
                report_mic,
                &mic_level,
                &ev_tx,
                &mut tell,
                &mut state,
            );
            let mut mics = 0;
            while let Some(event) = ev_rx.try_recv() {
                if matches!(event, Event::Mic(_)) {
                    mics += 1;
                }
            }
            assert_eq!(
                mics, 1,
                "{mode:?}: a detected rule change must be reported by its microphone publisher"
            );
        }
    }

    #[test]
    fn the_meter_scale_is_bounded_nan_free_and_perceptual() {
        // Silence and a non-finite block read as silent; full scale is 1.0; the
        // mapping is monotone and in range across the span.
        assert_eq!(level_from_rms(0.0), 0.0);
        assert_eq!(level_from_rms(-0.5), 0.0);
        assert_eq!(level_from_rms(f32::NAN), 0.0);
        assert_eq!(level_from_rms(f32::INFINITY), 0.0);
        assert!(
            (level_from_rms(1.0) - 1.0).abs() < 1e-6,
            "0 dBFS is full scale"
        );
        // The floor is -60 dBFS: a 0.001 RMS block is effectively silent.
        assert!(level_from_rms(0.001) < 0.02, "the floor is near silence");
        let mid = level_from_rms(0.1); // -20 dBFS
        assert!(mid > 0.6 && mid < 0.7, "-20 dBFS sits two thirds up: {mid}");
        let quiet = level_from_rms(0.01); // -40 dBFS
        assert!(mid > quiet, "a louder block must read higher");
    }

    #[test]
    fn the_meter_slot_round_trips_and_clamps() {
        let slot: MicLevel = Arc::new(AtomicU32::new(0));
        assert_eq!(read_mic_level(&slot), 0.0);
        store_mic_level(&slot, 0.75);
        assert!((read_mic_level(&slot) - 0.75).abs() < 1e-6);
        // Out-of-range and non-finite inputs are clamped, never stored raw.
        store_mic_level(&slot, 3.0);
        assert_eq!(read_mic_level(&slot), 1.0);
        store_mic_level(&slot, -1.0);
        assert_eq!(read_mic_level(&slot), 0.0);
        store_mic_level(&slot, f32::NAN);
        assert_eq!(read_mic_level(&slot), 0.0);
    }

    #[test]
    fn the_speaker_flag_starts_on_speech_holds_and_drops_on_silence_or_mute() {
        // Onset: a loud sample starts speaking and arms the hold.
        let t0 = Instant::now();
        let (on, held) = speaking_step(false, true, false, t0, t0);
        assert!(on, "speech above the onset did not start the flag");
        assert_eq!(held, t0 + SPEAKING_HOLD, "the hold was not armed on onset");

        // Hold: a quiet sample inside the window keeps the flag up and does not
        // restart the window (the deadline is unchanged).
        let within = t0 + SPEAKING_HOLD / 2;
        let (still, held2) = speaking_step(true, false, false, within, held);
        assert!(still, "the hold dropped a speaking flag early");
        assert_eq!(held2, held, "a quiet sample restarted the hold window");

        // Expiry: past the deadline with no loud sample, the flag drops.
        let past = t0 + SPEAKING_HOLD + Duration::from_millis(1);
        let (off, _) = speaking_step(true, false, false, past, held);
        assert!(!off, "the flag outlived the hold");

        // Mute: even a loud sample with the mic muted is not speaking, and a
        // running hold is dropped at once rather than ridden out.
        let (muted_loud, _) = speaking_step(false, true, true, t0, t0);
        assert!(!muted_loud, "a muted microphone was reported speaking");
        let (muted_hold, _) = speaking_step(true, false, true, within, held);
        assert!(
            !muted_hold,
            "a mute rode out the hold instead of dropping at once"
        );
    }

    #[test]
    fn the_capture_tap_attacks_fast_and_decays_slowly() {
        let slot: MicLevel = Arc::new(AtomicU32::new(0));
        // A 440 Hz full-scale tone: RMS ~0.707, so the block raises the meter.
        let mut tap = LevelTap::new(
            Box::new(ToneCapture::new(OPUS_RATE, 1, 440.0, 1.0)),
            Arc::clone(&slot),
        );
        let mut buf = vec![0.0f32; 480]; // 10 ms at 48 kHz
        tap.read(&mut buf);
        let attacked = read_mic_level(&slot);
        assert!(
            attacked > 0.5,
            "a full-scale block raises the meter: {attacked}"
        );
        // Swap to silence: the level eases down rather than snapping to zero.
        tap.inner = Box::new(ToneCapture::new(OPUS_RATE, 1, 440.0, 0.0));
        tap.read(&mut buf);
        let decayed = read_mic_level(&slot);
        assert!(decayed < attacked, "a silent block lowers the meter");
        assert!(
            decayed > 0.0,
            "the decay eases off rather than snapping: {decayed}"
        );
        const {
            assert!(
                METER_ATTACK > METER_DECAY,
                "the attack must be faster than the decay"
            )
        };
    }

    #[test]
    fn the_capture_tap_forwards_the_raw_level_not_the_meter_value() {
        // `AudioCapture::level` is the block's raw RMS, not the perceptually
        // mapped, enveloped value the meter draws. A decorator returning the
        // latter would mislead any generic consumer, so this pins the
        // forwarding rather than the meter's number.
        let slot: MicLevel = Arc::new(AtomicU32::new(0));
        let mut tap = LevelTap::new(
            Box::new(ToneCapture::new(OPUS_RATE, 1, 440.0, 1.0)),
            Arc::clone(&slot),
        );
        let mut buf = vec![0.0f32; 480];
        tap.read(&mut buf);
        let rms = tap.level();
        assert!(
            (rms - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.02,
            "the tap did not forward the block RMS: {rms}"
        );
        assert!(
            rms > read_mic_level(&slot) + 0.1,
            "the tap forwarded the meter's enveloped value, not the RMS: \
             rms={rms} meter={}",
            read_mic_level(&slot)
        );
    }

    #[test]
    fn a_muting_pass_zeroes_the_meter() {
        // The send loop's gate, made a value: on a pass where the capture is not
        // sending (a self-mute), the meter is published as 0.0 however loud the
        // capture was, so the dock cannot show a live voice over a muted track.
        // Reverting the gate in `send_pass` fails this test.
        let (_cmd_tx, cmd_rx) = mpsc::channel::<SendCmd>();
        let (_ref_tx, ref_rx) = mpsc::sync_channel::<Reference>(REFERENCE_QUEUE_CAP);
        let (ev_tx, _ev_rx) = event_channel();
        let mic = openroom_client_media::seat::MicSignals::default();
        let output_delay = AtomicU64::new(0);
        // Pre-set the slot loud, so a zero after the pass can only be the gate.
        let mic_level: MicLevel = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let mut path = SendPath::new(
            Box::new(ToneCapture::new(OPUS_RATE, 1, 440.0, 1.0)),
            Box::new(OpusPureEncoder::new(OPUS_RATE, 1, encode_config()).expect("an Opus encoder")),
            Box::new(NoCanceller),
            MicPolicy::new(),
        )
        .expect("a send path over a full-scale capture");
        path.mic_mut().set_self_muted(true);
        let mut session = CountingSession {
            sent: Arc::new(AtomicU64::new(0)),
            stop: Arc::new(AtomicBool::new(false)),
            served: 0,
        };
        let mut state = SendState::new();
        let mut tell = |_muted: bool| {};
        let _ = send_pass(
            &mut path,
            &mut session,
            &cmd_rx,
            &ref_rx,
            None,
            None,
            &output_delay,
            &mic,
            true,
            &mic_level,
            &ev_tx,
            &mut tell,
            &mut state,
        );
        assert_eq!(
            read_mic_level(&mic_level),
            0.0,
            "a muting pass must zero the meter"
        );
    }

    #[test]
    fn share_notices_map_to_the_docks_states() {
        let (tx, mut rx) = event_channel();
        report_screen(&ShareNotice::Started, &tx);
        report_screen(&ShareNotice::Stopped, &tx);
        report_screen(&ShareNotice::Failed("the floor refused".to_string()), &tx);
        report_screen(&ShareNotice::TargetClosed, &tx);
        report_screen(&ShareNotice::TabPaused, &tx);
        report_screen(&ShareNotice::TabResumed, &tx);
        report_screen(&ShareNotice::TabClosed, &tx);
        let mut states = Vec::new();
        while let Some(event) = rx.try_recv() {
            if let Event::Screen(reply) = event {
                states.push(reply);
            }
        }
        assert_eq!(states.len(), 7, "one reply per notice");
        assert!(
            states[0].sharing && !states[0].claiming && states[0].error.is_none(),
            "Started is sharing, not claiming, with no error"
        );
        assert!(
            !states[1].sharing && !states[1].claiming && states[1].error.is_none(),
            "Stopped is idle, with no error"
        );
        assert!(
            !states[2].sharing
                && !states[2].claiming
                && states[2].error.as_deref() == Some("the floor refused"),
            "Failed carries the reason and is not left claiming"
        );
        // A closed window is its own end: not sharing, not claiming, no error,
        // and the dock's one flag for naming it.
        assert!(
            !states[3].sharing
                && !states[3].claiming
                && states[3].error.is_none()
                && states[3].target_closed
                && !states[3].tab_paused
                && !states[3].tab_closed,
            "TargetClosed must say so without an error"
        );
        // A paused tab is still a live share, paused and offering its tab back.
        assert!(
            states[4].sharing
                && !states[4].claiming
                && states[4].control
                && states[4].error.is_none()
                && !states[4].target_closed
                && states[4].tab_paused
                && !states[4].tab_closed,
            "TabPaused must stay sharing with tab_paused set: {:?}",
            states[4]
        );
        assert!(
            states[5].sharing
                && !states[5].tab_paused
                && !states[5].tab_closed
                && states[5].error.is_none(),
            "TabResumed must resume the live share: {:?}",
            states[5]
        );
        assert!(
            !states[6].sharing
                && !states[6].claiming
                && states[6].error.is_none()
                && !states[6].target_closed
                && !states[6].tab_paused
                && states[6].tab_closed,
            "TabClosed must say so without an error: {:?}",
            states[6]
        );
    }

    #[test]
    fn a_share_change_purges_only_the_screen_slots() {
        // The iter-9 defect: a stopped share's last decoded picture survived in
        // its screen slot, so a re-share that claimed the Stage but sent no
        // frames drew it again. The purge drops every screen cell and leaves the
        // cameras untouched — only the screen's owner changed.
        let mut frames: Vec<Option<(u64, Arc<YuvFrame>)>> = vec![
            Some((1, Arc::new(YuvFrame::black(640, 360)))),
            Some((2, Arc::new(YuvFrame::black(320, 180)))),
            Some((3, Arc::new(YuvFrame::black(1280, 720)))),
            Some((4, Arc::new(YuvFrame::black(170, 106)))),
        ];
        purge_screen_slots(&mut frames, 2);
        assert!(frames[0].is_some(), "camera 0 must be untouched");
        assert!(frames[1].is_some(), "camera 1 must be untouched");
        assert!(frames[2].is_none(), "screen 0 must be purged");
        assert!(frames[3].is_none(), "screen 1 must be purged");
    }

    #[test]
    fn the_purge_divides_camera_and_screen_slots_at_the_publisher_count() {
        // The split is the publisher count: cameras are `0..2`, screens `2..6`.
        // A camera next to a screen still keeps its frame.
        let mut frames: Vec<Option<(u64, Arc<YuvFrame>)>> = (0..6)
            .map(|i| Some((i as u64, Arc::new(YuvFrame::black(64, 64)))))
            .collect();
        purge_screen_slots(&mut frames, 2);
        assert!(frames[0].is_some() && frames[1].is_some());
        for (slot, cell) in frames.iter().enumerate().skip(2) {
            assert!(cell.is_none(), "slot {slot} must be cleared");
        }
    }

    #[test]
    fn the_camera_purge_drops_only_a_peer_the_roster_reports_off() {
        // The camera analogue of the screen purge: a peer that switched its
        // camera off sends nothing more, but its last decoded frame is still in
        // the slot, and a tile that keeps drawing it looks live. The roster's
        // camera_off is the room's word and it clears the picture. This client's
        // own slot is never purged (the self-view is not a decoded peer frame),
        // a peer the roster does not mention is not treated as off, and the
        // screen slots are left alone.
        let peer = |id: &str, off: bool| RosterEntry {
            participant_id: id.to_string(),
            name: id.to_string(),
            role: "guest".to_string(),
            mic_muted: false,
            camera_off: off,
            host_muted: false,
            hand_raised: false,
            speaking: false,
        };
        let publishers = vec!["off".to_string(), "me".to_string()];
        let mut frames: Vec<Option<(u64, Arc<YuvFrame>)>> = vec![
            Some((1, Arc::new(YuvFrame::black(320, 180)))),
            Some((2, Arc::new(YuvFrame::black(320, 180)))),
            Some((3, Arc::new(YuvFrame::black(1280, 720)))),
            Some((4, Arc::new(YuvFrame::black(1280, 720)))),
        ];
        purge_camera_slots(
            &mut frames,
            &publishers,
            &[peer("off", true), peer("me", true)],
            "me",
        );
        assert!(
            frames[0].is_none(),
            "a camera-off peer's last decoded frame must be dropped"
        );
        assert!(
            frames[1].is_some(),
            "this client's own camera slot must never be purged"
        );
        assert!(
            frames[2].is_some() && frames[3].is_some(),
            "screen slots must be left alone"
        );

        // The flag is the gate, not the peer: with the camera on the frame stays.
        let mut frames: Vec<Option<(u64, Arc<YuvFrame>)>> = vec![
            Some((1, Arc::new(YuvFrame::black(320, 180)))),
            Some((2, Arc::new(YuvFrame::black(320, 180)))),
        ];
        purge_camera_slots(
            &mut frames,
            &publishers,
            &[peer("off", false), peer("me", false)],
            "me",
        );
        assert!(
            frames[0].is_some(),
            "a peer whose camera is on must keep its frame"
        );

        // A publisher the roster no longer names is not assumed off.
        let mut frames: Vec<Option<(u64, Arc<YuvFrame>)>> =
            vec![Some((1, Arc::new(YuvFrame::black(320, 180))))];
        purge_camera_slots(&mut frames, &["gone".to_string()], &[], "me");
        assert!(
            frames[0].is_some(),
            "an unrostered publisher must not be purged"
        );
    }

    #[test]
    fn the_apps_default_canceller_is_aec3_and_off_is_the_opt_out() {
        // Track 1B acceptance (2026-11-27): with `OPENROOM_AEC` unset the meeting
        // wires the pure-Rust AEC3, aligned to the device delay it was handed.
        assert_eq!(canceller_for(None, 960).name(), "aec3");
        assert_eq!(canceller_for(None, 960).delay_frames(), 960);
        // The explicit opt-out is the un-cancelled headset-only path.
        assert_eq!(canceller_for(Some("off"), 960).name(), "headset-only");
        assert_eq!(
            canceller_for(Some("headset-only"), 960).name(),
            "headset-only"
        );
        // `nlms` is unchanged, and `aec3` is explicit.
        assert_eq!(canceller_for(Some("nlms"), 960).name(), "nlms");
        assert_eq!(canceller_for(Some("nlms"), 960).delay_frames(), 960);
        assert_eq!(canceller_for(Some("aec3"), 960).name(), "aec3");
        assert_eq!(canceller_for(Some("aec3"), 960).delay_frames(), 960);
    }

    #[test]
    fn aec_choice_defaults_to_aec3_and_keeps_the_explicit_opt_out() {
        // Unset is the shipped AEC3 default; `off`/`headset-only` opt out;
        // `nlms` is unchanged. An unrecognised value keeps the shipped default
        // rather than silently switching the audio path off AEC3.
        assert_eq!(aec_choice(None), AecChoice::Aec3);
        assert_eq!(aec_choice(Some("aec3")), AecChoice::Aec3);
        assert_eq!(aec_choice(Some("nlms")), AecChoice::Nlms);
        assert_eq!(aec_choice(Some("off")), AecChoice::HeadsetOnly);
        assert_eq!(aec_choice(Some("headset-only")), AecChoice::HeadsetOnly);
        assert_eq!(aec_choice(Some("AEC3")), AecChoice::Aec3);
        assert_eq!(aec_choice(Some("bogus")), AecChoice::Aec3);
    }

    #[test]
    fn every_choice_except_the_explicit_opt_out_cancels_echo() {
        // The UI gate: the AEC3 default and `nlms` cancel, so the warning is
        // hidden; only the explicit `off`/`headset-only` opt-out stands warned.
        assert!(aec_choice(None).cancels_echo());
        assert!(aec_choice(Some("aec3")).cancels_echo());
        assert!(aec_choice(Some("nlms")).cancels_echo());
        assert!(!aec_choice(Some("off")).cancels_echo());
        assert!(!aec_choice(Some("headset-only")).cancels_echo());
    }

    #[test]
    fn the_suppressor_defaults_to_rnnoise() {
        // Track 1A, at the app layer: with no `OPENROOM_NS` opt-out the meeting runs
        // RNNoise, because the hiss is audible to the listener, not the sender.
        assert_eq!(suppressor_for(None).name(), "rnnoise");
        assert_eq!(suppressor_for(Some("rnnoise")).name(), "rnnoise");
    }

    #[test]
    fn the_suppressor_is_off_only_when_asked() {
        // The A/B control: `off` and its `none` alias select the pass-through,
        // so suppression is never off unless the operator typed one of them.
        assert_eq!(suppressor_for(Some("off")).name(), "off");
        assert_eq!(suppressor_for(Some("none")).name(), "off");
    }

    #[test]
    fn an_unknown_openroom_ns_falls_back_to_rnnoise() {
        // A typo must not turn suppression off: an unrecognised value is treated
        // as the default (and warned about), which the built name proves.
        assert_eq!(suppressor_for(Some("bogus")).name(), "rnnoise");
    }
    /// A counting canceller double: every process call and every set_delay
    /// lands in shared counters the test reads after the wrapper drops it.
    struct FakeCanceller {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        delay: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl EchoCanceller for FakeCanceller {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn delay_frames(&self) -> usize {
            self.delay.load(Ordering::SeqCst)
        }
        fn process(&mut self, _mic: &mut [f32], _reference: &[f32]) {
            self.calls.fetch_add(1, Ordering::SeqCst);
        }
        fn set_delay(&mut self, frames: usize) {
            self.delay.store(frames, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_disabled_toggle_canceller_never_processes_and_rebuilds_on_reenable() {
        // The bypass is the whole point of the wrapper: while the shared flag
        // is off the inner canceller must see zero frames. On the re-enable
        // edge a fresh inner is built (the counting rebuild proves it, at the
        // delay set_delay last recorded) and processing resumes on it.
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let built_delay = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let enabled = Arc::new(AtomicBool::new(false));
        let rebuild_calls = Arc::clone(&calls);
        let rebuild_builds = Arc::clone(&builds);
        let rebuild_delay = Arc::clone(&built_delay);
        let mut canceller = ToggleCanceller::for_test(
            Box::new(FakeCanceller {
                calls: Arc::clone(&calls),
                delay: Arc::new(std::sync::atomic::AtomicUsize::new(960)),
            }),
            AecChoice::Aec3,
            Arc::clone(&enabled),
            960,
            Arc::new(move |_choice, delay| {
                rebuild_builds.fetch_add(1, Ordering::SeqCst);
                rebuild_delay.store(delay, Ordering::SeqCst);
                Box::new(FakeCanceller {
                    calls: Arc::clone(&rebuild_calls),
                    delay: Arc::new(std::sync::atomic::AtomicUsize::new(delay)),
                }) as Box<dyn EchoCanceller>
            }),
        );
        let mut mic = [0.0f32; 4];
        let reference = [0.0f32; 4];
        assert_eq!(
            canceller.name(),
            "off",
            "a disabled toggle-canceller did not report off before any process"
        );
        canceller.process(&mut mic, &reference);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "a disabled toggle-canceller processed a frame"
        );
        // set_delay while disabled is recorded, not forwarded to a dropped
        // inner, and becomes the rebuild's alignment.
        canceller.set_delay(480);
        enabled.store(true, Ordering::SeqCst);
        canceller.process(&mut mic, &reference);
        canceller.process(&mut mic, &reference);
        assert_eq!(
            canceller.name(),
            "fake",
            "an enabled toggle-canceller did not report its inner name"
        );
        assert_eq!(
            builds.load(Ordering::SeqCst),
            1,
            "re-enable did not rebuild exactly once"
        );
        assert_eq!(
            built_delay.load(Ordering::SeqCst),
            480,
            "the rebuild missed the recorded delay"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "the rebuilt canceller did not process"
        );
        // set_delay forwards to the live inner as well as recording.
        canceller.set_delay(240);
        assert_eq!(canceller.delay_frames(), 240);
        enabled.store(false, Ordering::SeqCst);
        assert_eq!(
            canceller.name(),
            "off",
            "a re-disabled toggle-canceller did not report off"
        );
        canceller.process(&mut mic, &reference);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "disabling did not stop processing"
        );
    }

    /// A counting suppressor double: process calls and resets in shared
    /// counters.
    struct FakeSuppressor {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        resets: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Suppressor for FakeSuppressor {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn process(&mut self, _frame: &mut [f32]) {
            self.calls.fetch_add(1, Ordering::SeqCst);
        }
        fn reset(&mut self) {
            self.resets.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_disabled_toggle_suppressor_never_processes_and_resets_on_reenable() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let resets = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let enabled = Arc::new(AtomicBool::new(false));
        let mut suppressor = ToggleSuppressor::new(
            Box::new(FakeSuppressor {
                calls: Arc::clone(&calls),
                resets: Arc::clone(&resets),
            }),
            Arc::clone(&enabled),
        );
        let mut frame = [0.0f32; 4];
        assert_eq!(
            suppressor.name(),
            "off",
            "a disabled toggle-suppressor did not report off before any process"
        );
        suppressor.process(&mut frame);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "a disabled toggle-suppressor processed a frame"
        );
        enabled.store(true, Ordering::SeqCst);
        suppressor.process(&mut frame);
        suppressor.process(&mut frame);
        assert_eq!(
            suppressor.name(),
            "fake",
            "an enabled toggle-suppressor did not report its inner name"
        );
        assert_eq!(
            resets.load(Ordering::SeqCst),
            1,
            "the re-enable edge did not reset exactly once"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        enabled.store(false, Ordering::SeqCst);
        assert_eq!(
            suppressor.name(),
            "off",
            "a re-disabled toggle-suppressor did not report off"
        );
        suppressor.process(&mut frame);
        enabled.store(true, Ordering::SeqCst);
        suppressor.process(&mut frame);
        assert_eq!(
            resets.load(Ordering::SeqCst),
            2,
            "a second re-enable did not reset again"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn dsp_toggles_are_independent_in_name_and_processing() {
        // The AEC and NS flags are separate atomics: flipping one must not
        // change the other's reported name or whether it processes.
        let canceller_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let suppressor_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let suppressor_resets = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let aec_on = Arc::new(AtomicBool::new(true));
        let ns_on = Arc::new(AtomicBool::new(false));
        let mut canceller = ToggleCanceller::new(
            Box::new(FakeCanceller {
                calls: Arc::clone(&canceller_calls),
                delay: Arc::new(std::sync::atomic::AtomicUsize::new(960)),
            }),
            AecChoice::Aec3,
            Arc::clone(&aec_on),
            960,
        );
        let mut suppressor = ToggleSuppressor::new(
            Box::new(FakeSuppressor {
                calls: Arc::clone(&suppressor_calls),
                resets: Arc::clone(&suppressor_resets),
            }),
            Arc::clone(&ns_on),
        );
        let mut frame = [0.0f32; 4];
        let reference = [0.0f32; 4];
        assert_eq!(canceller.name(), "fake");
        assert_eq!(suppressor.name(), "off");
        canceller.process(&mut frame, &reference);
        suppressor.process(&mut frame);
        assert_eq!(canceller_calls.load(Ordering::SeqCst), 1);
        assert_eq!(suppressor_calls.load(Ordering::SeqCst), 0);
        ns_on.store(true, Ordering::SeqCst);
        assert_eq!(
            canceller.name(),
            "fake",
            "flipping NS changed the canceller name"
        );
        assert_eq!(suppressor.name(), "fake");
        suppressor.process(&mut frame);
        assert_eq!(canceller_calls.load(Ordering::SeqCst), 1);
        assert_eq!(suppressor_calls.load(Ordering::SeqCst), 1);
        aec_on.store(false, Ordering::SeqCst);
        assert_eq!(canceller.name(), "off");
        assert_eq!(
            suppressor.name(),
            "fake",
            "flipping AEC changed the suppressor name"
        );
        canceller.process(&mut frame, &reference);
        suppressor.process(&mut frame);
        assert_eq!(canceller_calls.load(Ordering::SeqCst), 1);
        assert_eq!(suppressor_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_aec_and_ns_resolvers_put_the_environment_over_the_file() {
        // AEC: a present non-empty env decides (off/headset-only off, every
        // other value on — the aec_choice reading); blank or absent falls
        // through to the persisted choice.
        assert!(!resolve_aec_enabled(Some("off"), true));
        assert!(!resolve_aec_enabled(Some("headset-only"), true));
        assert!(resolve_aec_enabled(Some("nlms"), false));
        assert!(resolve_aec_enabled(Some("aec3"), false));
        assert!(resolve_aec_enabled(Some("bogus"), false));
        assert!(resolve_aec_enabled(Some(""), true));
        assert!(!resolve_aec_enabled(Some(""), false));
        assert!(resolve_aec_enabled(None, true));
        assert!(!resolve_aec_enabled(None, false));
        // NS: the suppressor_for reading — off/none off, every other present
        // value (rnnoise and typos alike) on; blank or absent is the file's.
        assert!(!resolve_ns_enabled(Some("off"), true));
        assert!(!resolve_ns_enabled(Some("none"), true));
        assert!(resolve_ns_enabled(Some("rnnoise"), false));
        assert!(resolve_ns_enabled(Some("bogus"), false));
        assert!(resolve_ns_enabled(Some("  "), true));
        assert!(!resolve_ns_enabled(Some("  "), false));
        assert!(resolve_ns_enabled(None, true));
        assert!(!resolve_ns_enabled(None, false));
    }

    #[test]
    fn the_device_delay_is_frames_at_48k_not_milliseconds() {
        assert_eq!(frames_for_us(0), 0);
        assert_eq!(frames_for_us(1_000_000), 48_000);
        // 20 ms is 960 frames: the one unit a canceller is aligned in.
        assert_eq!(frames_for_us(20_000), 960);
    }

    #[test]
    fn a_handle_that_cannot_start_still_reports_a_sentence() {
        // The base URL is refused by the transport, so the thread reports
        // `Failed` without ever opening a socket. This exercises the event
        // plumbing without a server.
        let handle = Handle::start(
            Start {
                base: "https://meet.example".to_string(),
                room: "hop-1".to_string(),
                me: "me".to_string(),
                token: Secret::new("tok_test"),
                // No camera for this thread's synthetic run: the supervisor, if
                // the build has a source, starts off and opens no device.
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
        let mut events = handle.take_events().expect("first taker owns the stream");
        let mut got = None;
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until && got.is_none() {
            if let Ok(event) = events.try_recv() {
                got = Some(event);
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        match got {
            Some(Event::Failed(message)) => {
                assert!(
                    message.contains("TLS") || message.contains("http"),
                    "{message}"
                )
            }
            other => panic!("expected a failure sentence, got {other:?}"),
        }
    }

    /// A capture whose `frame()` blocks until released: the "hung read" a
    /// stalled camera device produces, on the camera supervisor's own thread.
    struct HungSource {
        gate: Arc<(Mutex<bool>, std::sync::Condvar)>,
        entered: mpsc::Sender<()>,
        open: bool,
    }

    impl openroom_client_media::capture::Capture for HungSource {
        fn frame(&mut self, _now: Duration) -> Option<YuvFrame> {
            let (lock, cv) = &*self.gate;
            let _ = self.entered.send(());
            let mut released = lock.lock().expect("gate");
            while !*released {
                released = cv.wait(released).expect("gate wait");
            }
            self.open = false;
            None
        }

        fn dimensions(&self) -> (u32, u32) {
            (crate::camera::WIDTH, crate::camera::HEIGHT)
        }

        fn is_open(&self) -> bool {
            self.open
        }
    }

    /// The isolation test's transport: counts packets, opens no socket, and
    /// reports the session dead when the test says stop — the same shape a real
    /// session has from the send loop's side.
    struct CountingSession {
        sent: Arc<AtomicU64>,
        stop: Arc<AtomicBool>,
        served: u32,
    }

    impl PacketSink for CountingSession {
        fn write_audio(&mut self, _packet: &[u8], _rtp_ms: u64) -> bool {
            self.sent.fetch_add(1, Ordering::Relaxed);
            true
        }
    }

    impl SendSession for CountingSession {
        fn serve(&mut self, _wait: Duration) -> bool {
            self.served += 1;
            !self.stop.load(Ordering::Acquire)
        }

        fn connected(&self) -> bool {
            true
        }
    }

    /// A session with no socket that records the file chunks it was asked to
    /// write and reports a settable buffered amount, for the pacer tests.
    struct FilePacingSession {
        buffered: Option<usize>,
        /// Bytes the "wire" gains per written chunk, so a test can watch the
        /// buffered amount cross the limit mid-pass.
        buffered_growth: usize,
        written: Vec<Vec<u8>>,
    }

    impl PacketSink for FilePacingSession {
        fn write_audio(&mut self, _packet: &[u8], _rtp_ms: u64) -> bool {
            true
        }
    }

    impl SendSession for FilePacingSession {
        fn serve(&mut self, _wait: Duration) -> bool {
            true
        }

        fn connected(&self) -> bool {
            true
        }

        fn send_file_chunk(&mut self, bytes: &[u8]) -> bool {
            self.written.push(bytes.to_vec());
            self.buffered = self
                .buffered
                .map(|buffered| buffered + self.buffered_growth);
            true
        }

        fn buffered_files(&mut self) -> Option<usize> {
            self.buffered
        }
    }

    /// A session that refuses every file chunk, for the pacer's refusal path.
    struct RefusingSession;

    impl PacketSink for RefusingSession {
        fn write_audio(&mut self, _packet: &[u8], _rtp_ms: u64) -> bool {
            true
        }
    }

    impl SendSession for RefusingSession {
        fn serve(&mut self, _wait: Duration) -> bool {
            true
        }

        fn connected(&self) -> bool {
            true
        }

        fn send_file_chunk(&mut self, _bytes: &[u8]) -> bool {
            false
        }
    }

    #[test]
    fn chunks_to_drain_stops_at_the_buffer_limit_and_caps_the_burst() {
        // No channel to ask about is not "backed up": an attempt is allowed
        // (the write itself refuses a closed channel).
        assert_eq!(chunks_to_drain(None, 0), 0);
        assert_eq!(chunks_to_drain(None, 10), FILE_CHUNKS_PER_PASS);
        assert_eq!(chunks_to_drain(Some(0), 10), FILE_CHUNKS_PER_PASS);
        // Never more than queued.
        assert_eq!(chunks_to_drain(Some(0), 2), 2);
        // The limit is the boundary, not a margin: one byte under still drains.
        assert_eq!(
            chunks_to_drain(Some(FILE_CHUNK_BUFFERED_LIMIT - 1), 10),
            FILE_CHUNKS_PER_PASS
        );
        assert_eq!(chunks_to_drain(Some(FILE_CHUNK_BUFFERED_LIMIT), 10), 0);
        assert_eq!(chunks_to_drain(Some(1024 * 1024), 10), 0);
    }

    #[test]
    fn the_pacer_writes_at_most_four_chunks_per_pass_in_order() {
        let mut queue: VecDeque<Vec<u8>> = (0..10u8).map(|i| vec![i]).collect();
        let mut session = FilePacingSession {
            buffered: Some(0),
            buffered_growth: 0,
            written: Vec::new(),
        };
        let mut pace = FilePace::default();
        let t0 = Instant::now();
        assert_eq!(
            drain_file_queue(&mut queue, &mut pace, t0, &mut session),
            FILE_CHUNKS_PER_PASS
        );
        assert_eq!(session.written.len(), FILE_CHUNKS_PER_PASS);
        assert_eq!(queue.len(), 6);
        // The next window continues where the last stopped, in order: the
        // channel is ordered, so a reordered queue would corrupt the file.
        assert_eq!(
            drain_file_queue(&mut queue, &mut pace, t0 + FILE_PACE_WINDOW, &mut session),
            FILE_CHUNKS_PER_PASS
        );
        let expected: Vec<Vec<u8>> = (0..8u8).map(|i| vec![i]).collect();
        assert_eq!(session.written, expected);
    }

    #[test]
    fn the_pacer_stops_while_the_channel_is_backed_up() {
        let mut queue: VecDeque<Vec<u8>> = (0..3u8).map(|i| vec![i]).collect();
        let mut session = FilePacingSession {
            buffered: Some(FILE_CHUNK_BUFFERED_LIMIT),
            buffered_growth: 0,
            written: Vec::new(),
        };
        let mut pace = FilePace::default();
        let t0 = Instant::now();
        assert_eq!(drain_file_queue(&mut queue, &mut pace, t0, &mut session), 0);
        assert!(session.written.is_empty());
        assert_eq!(queue.len(), 3, "a backed-up channel dropped chunks");
        // Once the wire drains, the same queue goes out - in the same window,
        // because the backed-up attempt spent no budget.
        session.buffered = Some(0);
        assert_eq!(drain_file_queue(&mut queue, &mut pace, t0, &mut session), 3);
        assert!(queue.is_empty());
    }

    #[test]
    fn file_messages_are_forwarded_to_the_ui_beside_the_channel_readiness() {
        // The send thread is the only leg with data channels; a file message
        // decoded there must reach the app as its own event, and an open of the
        // files channel must still update the merged readiness snapshot.
        let (tx, mut rx) = event_channel();
        let ready: ChannelReadyState = Arc::new(Mutex::new([false; 3]));
        forward_channel_events(
            &tx,
            &ready,
            vec![
                ChannelEvent::Files(FileMsg::FileWithdraw { file_id: 9 }),
                ChannelEvent::Open {
                    kind: DataChannelKind::Files,
                },
            ],
        );
        let events: Vec<Event> = std::iter::from_fn(|| rx.try_recv()).collect();
        assert!(
            matches!(
                events.first(),
                Some(Event::Files(FileMsg::FileWithdraw { file_id: 9 }))
            ),
            "the file message did not reach the UI: {events:?}"
        );
        assert!(
            matches!(
                events.get(1),
                Some(Event::DataChannelsReady {
                    files: true,
                    rel: false,
                    ..
                })
            ),
            "the files channel open did not reach the readiness snapshot: {events:?}"
        );
    }

    #[test]
    fn the_pacer_rechecks_the_buffer_before_every_chunk() {
        // The anti-head-of-line rule: writing is what fills the channel, so a
        // burst that starts under the limit must stop as soon as a write takes
        // it to the limit - not finish its four-chunk allowance first.
        let mut queue: VecDeque<Vec<u8>> = (0..8u8).map(|i| vec![i]).collect();
        let mut session = FilePacingSession {
            buffered: Some(FILE_CHUNK_BUFFERED_LIMIT - 64 * 1024),
            buffered_growth: 64 * 1024,
            written: Vec::new(),
        };
        let mut pace = FilePace::default();
        assert_eq!(
            drain_file_queue(&mut queue, &mut pace, Instant::now(), &mut session),
            1,
            "the pacer kept writing after the channel reached its limit"
        );
        assert_eq!(session.written, vec![vec![0u8]]);
        assert_eq!(queue.len(), 7, "the unwritten chunks were dropped");
    }

    #[test]
    fn a_refused_file_chunk_stays_at_the_front_of_the_queue() {
        let mut queue = VecDeque::from(vec![vec![1u8], vec![2u8]]);
        let mut pace = FilePace::default();
        assert_eq!(
            drain_file_queue(&mut queue, &mut pace, Instant::now(), &mut RefusingSession),
            0
        );
        assert_eq!(queue.len(), 2, "a refused chunk was dropped");
        assert_eq!(queue.front(), Some(&vec![1u8]), "the order was lost");
    }

    #[test]
    fn files_pace_allows_four_chunks_per_twenty_ms_window() {
        let t0 = Instant::now();
        let mut pace = FilePace::default();
        // A fresh pace opens a window and allows the burst.
        assert_eq!(pace.budget(t0), FILE_CHUNKS_PER_PASS);
        pace.drained = FILE_CHUNKS_PER_PASS;
        // Inside the window nothing more.
        assert_eq!(
            pace.budget(t0 + FILE_PACE_WINDOW - Duration::from_millis(1)),
            0
        );
        // Exactly at the boundary the window reopens.
        assert_eq!(pace.budget(t0 + FILE_PACE_WINDOW), FILE_CHUNKS_PER_PASS);
        assert_eq!(pace.drained, 0, "a new window kept the old count");
    }

    #[test]
    fn files_pace_partial_window_returns_only_the_remainder() {
        let t0 = Instant::now();
        let mut pace = FilePace::default();
        assert_eq!(pace.budget(t0), FILE_CHUNKS_PER_PASS);
        pace.drained = 3;
        assert_eq!(pace.budget(t0), FILE_CHUNKS_PER_PASS - 3);
        pace.drained = FILE_CHUNKS_PER_PASS;
        assert_eq!(pace.budget(t0), 0);
        // A regressed clock is still inside the window: no new budget.
        assert_eq!(pace.budget(t0 - Duration::from_millis(5)), 0);
    }

    #[test]
    fn files_two_drains_in_one_window_never_exceed_four() {
        let mut queue: VecDeque<Vec<u8>> = (0..10u8).map(|i| vec![i]).collect();
        let mut session = FilePacingSession {
            buffered: Some(0),
            buffered_growth: 0,
            written: Vec::new(),
        };
        let mut pace = FilePace::default();
        let t0 = Instant::now();
        assert_eq!(
            drain_file_queue(&mut queue, &mut pace, t0, &mut session),
            FILE_CHUNKS_PER_PASS
        );
        assert_eq!(
            drain_file_queue(&mut queue, &mut pace, t0, &mut session),
            0,
            "a second call in the same window wrote more"
        );
        assert_eq!(session.written.len(), FILE_CHUNKS_PER_PASS);
        // The next window resumes.
        assert_eq!(
            drain_file_queue(&mut queue, &mut pace, t0 + FILE_PACE_WINDOW, &mut session),
            FILE_CHUNKS_PER_PASS
        );
        assert_eq!(session.written.len(), 2 * FILE_CHUNKS_PER_PASS);
    }

    #[test]
    fn files_refused_chunk_does_not_spend_the_pace_budget() {
        let mut queue = VecDeque::from(vec![vec![1u8], vec![2u8]]);
        let mut pace = FilePace::default();
        let t0 = Instant::now();
        assert_eq!(
            drain_file_queue(&mut queue, &mut pace, t0, &mut RefusingSession),
            0
        );
        assert_eq!(pace.drained, 0, "a refused write spent the budget");
        // The same window still has its full budget for a working channel.
        let mut session = FilePacingSession {
            buffered: Some(0),
            buffered_growth: 0,
            written: Vec::new(),
        };
        assert_eq!(drain_file_queue(&mut queue, &mut pace, t0, &mut session), 2);
        assert_eq!(session.written.len(), 2);
    }

    /// A capture that reports a device-layer delay the way a real backend does,
    /// with a quiet block on every read.
    struct DelayedCapture {
        delay_us: u64,
    }

    impl openroom_client_media::playback::AudioCapture for DelayedCapture {
        fn sample_rate(&self) -> u32 {
            OPUS_RATE
        }

        fn channels(&self) -> u16 {
            1
        }

        fn read(&mut self, out: &mut [f32]) -> usize {
            let n = out.len().min(960);
            out[..n].fill(0.0);
            n
        }

        fn level(&self) -> f32 {
            0.0
        }

        fn capture_delay_us_avg(&self) -> u64 {
            self.delay_us
        }
    }

    /// A capture whose backend reports the device gone — the unplug the send
    /// thread's loss poll exists to notice. It yields no samples, like a dead
    /// device, and stays "lost" so one pass cannot hide the state.
    struct LostCapture;

    impl openroom_client_media::playback::AudioCapture for LostCapture {
        fn sample_rate(&self) -> u32 {
            OPUS_RATE
        }

        fn channels(&self) -> u16 {
            1
        }

        fn read(&mut self, _out: &mut [f32]) -> usize {
            0
        }

        fn level(&self) -> f32 {
            0.0
        }

        fn device_lost(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_pick_that_failed_and_a_lost_device_are_reported_differently() {
        // A pick that will not open is an open error the user can retry; a
        // reopen after the backend reported the device gone is a loss. The
        // dock reads the two apart, so the loop must not conflate them — which
        // is why the choice is a pure function, testable where no audio device
        // exists to open.
        assert_eq!(switch_fallback_reason(false), FallbackReason::OpenFailed);
        assert_eq!(switch_fallback_reason(true), FallbackReason::Lost);
    }

    #[test]
    fn the_capture_tap_forwards_a_lost_device() {
        // The send thread asks the tap whether the device is gone, so a loss
        // that happens inside the decorator has to reach the loop; a tap that
        // returned the trait default would hide every unplug.
        let slot: MicLevel = Arc::new(AtomicU32::new(0));
        let tap = LevelTap::new(Box::new(LostCapture), slot);
        assert!(
            tap.device_lost(),
            "the capture tap swallowed the device loss"
        );
    }

    #[test]
    fn a_lost_capture_is_reopened_and_reported_to_the_dock() {
        // An unplugged microphone must not be drained forever: on the pass that
        // sees the loss, the send thread reopens the pick in force and tells the
        // UI. Here the pick itself cannot be reopened, so the reopen lands on
        // the OS default (or on silence); the state the send thread keeps and
        // the notice it emits must both carry that effective selection, never
        // the dead pick. This is the negative proof for committing *before* the
        // switch: the old code logged and stored the requested pick.

        let (_cmd_tx, cmd_rx) = mpsc::channel::<SendCmd>();
        let (_ref_tx, ref_rx) = mpsc::sync_channel::<Reference>(REFERENCE_QUEUE_CAP);
        let (ev_tx, mut ev_rx) = event_channel();
        let mic = openroom_client_media::seat::MicSignals::default();
        let output_delay = AtomicU64::new(0);
        let mic_level: MicLevel = Arc::new(AtomicU32::new(0));
        let mut path = SendPath::new(
            Box::new(LostCapture),
            Box::new(OpusPureEncoder::new(OPUS_RATE, 1, encode_config()).expect("an Opus encoder")),
            Box::new(NoCanceller),
            MicPolicy::new(),
        )
        .expect("a send path over a lost capture");
        let mut session = CountingSession {
            sent: Arc::new(AtomicU64::new(0)),
            stop: Arc::new(AtomicBool::new(false)),
            served: 0,
        };
        let mut state = SendState::new();
        let pick = DeviceSelection::Specific(DeviceId::new("mic-gone"));
        state.mic_sel = pick.clone();
        let mut tell = |_muted: bool| {};

        let _ = send_pass(
            &mut path,
            &mut session,
            &cmd_rx,
            &ref_rx,
            None,
            None,
            &output_delay,
            &mic,
            true,
            &mic_level,
            &ev_tx,
            &mut tell,
            &mut state,
        );

        let mut selection = None;
        for event in std::iter::from_fn(|| ev_rx.try_recv()) {
            if let Event::DeviceNotice {
                kind: DeviceKind::Mic,
                selection: sel,
                ..
            } = event
            {
                selection = Some(sel);
            }
        }
        let selection =
            selection.expect("a capture reported lost did not reach the dock as a notice");
        assert_eq!(
            selection,
            Some(DeviceSelection::Default),
            "the notice reported the dead pick instead of the selection now in force"
        );
        assert_ne!(
            selection,
            Some(pick.clone()),
            "the notice still named the pick that could not open"
        );
        assert_eq!(
            state.mic_sel,
            DeviceSelection::Default,
            "the send thread kept the pick that could not open instead of the default it fell back to"
        );
    }

    #[test]
    fn a_switch_pick_that_is_present_lands_on_it() {
        // The shipped engine behind every device switch: the pick opens, so an
        // ordinary (non-loss) switch commits the pick, reports no fallback and
        // raises no notice.
        let switched = switch_with(
            "mic",
            &DeviceSelection::Specific(DeviceId::new("a")),
            false,
            |sel| {
                if sel.id() == Some("a") {
                    Ok("A")
                } else {
                    Err("no".to_string())
                }
            },
            || "SILENCE",
        );
        assert_eq!(switched.device, "A");
        assert_eq!(
            switched.effective,
            DeviceSelection::Specific(DeviceId::new("a"))
        );
        assert_eq!(
            switched.fallback, None,
            "an ordinary switch reported a fallback"
        );
    }

    #[test]
    fn a_switch_falls_back_to_the_default_when_the_pick_is_gone() {
        // A pick that will not open falls to the OS default: the chosen device
        // is gone, but the meeting keeps a working one, and the selection now in
        // force is the default — not the dead pick.
        let switched = switch_with(
            "mic",
            &DeviceSelection::Specific(DeviceId::new("gone")),
            false,
            |sel| match sel {
                DeviceSelection::Default => Ok("DEFAULT"),
                DeviceSelection::Specific(_) => Err("open failed".to_string()),
            },
            || "SILENCE",
        );
        assert_eq!(switched.device, "DEFAULT");
        assert_eq!(switched.effective, DeviceSelection::Default);
        assert_eq!(switched.fallback, Some(FallbackReason::OpenFailed));
    }

    #[test]
    fn a_switch_degrades_when_nothing_opens() {
        // Nothing opens at all: the meeting degrades to silence rather than
        // dropping, and says there was no device. The selection in force is the
        // default the degraded capture stands in for.
        let switched = switch_with(
            "mic",
            &DeviceSelection::Default,
            false,
            |_sel| Err::<&str, _>("nothing".to_string()),
            || "SILENCE",
        );
        assert_eq!(switched.device, "SILENCE");
        assert_eq!(switched.effective, DeviceSelection::Default);
        assert_eq!(switched.fallback, Some(FallbackReason::NoDevices));
    }

    #[test]
    fn a_loss_switch_reports_lost_even_on_the_pick_itself() {
        // The backend said the device went away; the dock must hear *lost* even
        // though the reopen landed back on the same pick, which stays in force.
        let switched = switch_with(
            "mic",
            &DeviceSelection::Specific(DeviceId::new("a")),
            true,
            |_sel| Ok("A"),
            || "SILENCE",
        );
        assert_eq!(switched.device, "A");
        assert_eq!(
            switched.effective,
            DeviceSelection::Specific(DeviceId::new("a"))
        );
        assert_eq!(switched.fallback, Some(FallbackReason::Lost));
    }

    #[test]
    fn a_loss_reopen_fires_once_per_selection() {
        // An unplug reopens the current pick once; a rejected reopen must not be
        // retried every tick, and a replug or a new pick re-arms it.
        let a = DeviceSelection::Specific(DeviceId::new("a"));
        let b = DeviceSelection::Specific(DeviceId::new("b"));
        assert!(reopen_now(true, None, &a), "the first loss must reopen");
        assert!(
            !reopen_now(true, Some(&a), &a),
            "a latched reopen fired again on the same pick"
        );
        assert!(
            reopen_now(true, Some(&a), &b),
            "a new pick must re-arm the reopen"
        );
        assert!(
            !reopen_now(false, Some(&a), &a),
            "a healthy device must not reopen"
        );
    }

    #[test]
    fn non_zero_capture_and_playback_delays_reach_the_aec_line() {
        // The defect this guards: at open neither stream has run a callback, so
        // `aec_dev_delay_ms` was a one-shot read of two zeros while the live
        // `dev_delay_ms` (capture) and `device_ms` (speaker) were in the tens.
        // `send_pass` must refresh the sum from both live numbers every pass.
        let (_cmd_tx, cmd_rx) = mpsc::channel::<SendCmd>();
        let (_ref_tx, ref_rx) = mpsc::sync_channel::<Reference>(REFERENCE_QUEUE_CAP);
        let (ev_tx, _ev_rx) = event_channel();
        let mic = openroom_client_media::seat::MicSignals::default();
        let output_delay = AtomicU64::new(18_000);
        let mic_level: MicLevel = Arc::new(AtomicU32::new(0));
        let mut path = SendPath::new(
            Box::new(DelayedCapture { delay_us: 25_000 }),
            Box::new(OpusPureEncoder::new(OPUS_RATE, 1, encode_config()).expect("an Opus encoder")),
            Box::new(NoCanceller),
            MicPolicy::new(),
        )
        .expect("a send path over a delayed capture");
        let mut session = CountingSession {
            sent: Arc::new(AtomicU64::new(0)),
            stop: Arc::new(AtomicBool::new(false)),
            served: 0,
        };
        let mut state = SendState::new();
        let mut tell = |_muted: bool| {};

        let _ = send_pass(
            &mut path,
            &mut session,
            &cmd_rx,
            &ref_rx,
            None,
            None,
            &output_delay,
            &mic,
            true,
            &mic_level,
            &ev_tx,
            &mut tell,
            &mut state,
        );
        let both = path.device_delay_ms();
        assert!(
            (both - 43.0).abs() < 0.5,
            "capture 25 ms + output 18 ms should read 43 ms, got {both}"
        );

        // The output half dropping to zero leaves the capture half, not zero:
        // each term is read live rather than snapshotted together at open.
        output_delay.store(0, Ordering::Relaxed);
        let _ = send_pass(
            &mut path,
            &mut session,
            &cmd_rx,
            &ref_rx,
            None,
            None,
            &output_delay,
            &mic,
            true,
            &mic_level,
            &ev_tx,
            &mut tell,
            &mut state,
        );
        let capture_only = path.device_delay_ms();
        assert!(
            (capture_only - 25.0).abs() < 0.5,
            "capture 25 ms + output 0 should read 25 ms, got {capture_only}"
        );
    }

    #[test]
    fn a_hung_camera_pull_never_stalls_or_drops_the_audio_send() {
        // Step 4 safety. Audio capture, encode and send run on their own thread
        // with their own clock, so this holds a camera device in a `frame()`
        // that never returns — the worst case the camera supervisor exists for —
        // and checks the real send loop keeps emitting whole frames with no
        // capture overrun, before, during and after the bounded shutdown of that
        // stuck device.
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let (entered_tx, entered_rx) = mpsc::channel();
        let factory: openroom_client_media::camera_supervisor::OpenDevice = {
            let gate = Arc::clone(&gate);
            Box::new(move || {
                Ok(Box::new(HungSource {
                    gate: Arc::clone(&gate),
                    entered: entered_tx.clone(),
                    open: true,
                })
                    as Box<dyn openroom_client_media::capture::Capture>)
            })
        };
        let mut cam = Camera::with_factory(
            factory,
            openroom_client_media::camera_supervisor::Params {
                poll: Duration::from_millis(1),
                ..Default::default()
            },
            true,
        );
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the camera worker never entered its pull");

        let sent = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = mpsc::channel::<SendCmd>();
        let (_ref_tx, ref_rx) = mpsc::sync_channel::<Reference>(REFERENCE_QUEUE_CAP);
        let (ev_tx, _ev_rx) = event_channel();
        let mic = openroom_client_media::seat::MicSignals::default();

        let audio = {
            let sent = Arc::clone(&sent);
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                let mut path = SendPath::new(
                    Box::new(Paced::new(ToneCapture::a440())),
                    Box::new(
                        OpusPureEncoder::new(OPUS_RATE, 1, encode_config())
                            .expect("an Opus encoder"),
                    ),
                    Box::new(NoCanceller),
                    MicPolicy::new(),
                )
                .expect("a send path over the synthetic tone");
                let mut session = CountingSession {
                    sent,
                    stop,
                    served: 0,
                };
                let mut state = SendState::new();
                let mut tell = |_muted: bool| {};
                let output_delay = AtomicU64::new(0);
                let mic_level: MicLevel = Arc::new(AtomicU32::new(0));
                let mut ticks: Vec<Instant> = Vec::new();
                loop {
                    ticks.push(Instant::now());
                    match send_pass(
                        &mut path,
                        &mut session,
                        &cmd_rx,
                        &ref_rx,
                        None,
                        None,
                        &output_delay,
                        &mic,
                        true,
                        &mic_level,
                        &ev_tx,
                        &mut tell,
                        &mut state,
                    ) {
                        SendStep::Closed => panic!("the command channel closed mid-test"),
                        SendStep::Session => break,
                        SendStep::Continue | SendStep::Log => {}
                    }
                }
                (path.stats(), ticks, session.served)
            })
        };

        // The send loop's first packets are not instant (thread start, the
        // capture's own pacing, the startup fade), so wait for it to be
        // producing before measuring. Both waits are bounded and the camera
        // stays hung throughout.
        let warm = Instant::now();
        while sent.load(Ordering::Relaxed) < 5 && warm.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(10));
        }
        let base = sent.load(Ordering::Relaxed);
        assert!(
            base >= 5,
            "audio never started while the camera pull was hung: {base} packets in 5 s"
        );
        // Frames must keep going out while the camera is stuck. Wait for ten
        // more packets against a bounded deadline rather than sampling a fixed
        // wall slice: under a full parallel `cargo test --workspace` run the
        // audio thread can be descheduled for hundreds of milliseconds, while
        // a loop blocked on the hung camera makes no progress at all. The
        // observed rate floor (10/s) is one fifth of the 50/s nominal pace.
        let wait_for = |from: u64, more: u64, within: Duration| {
            let t0 = Instant::now();
            while sent.load(Ordering::Relaxed) < from + more && t0.elapsed() < within {
                thread::sleep(Duration::from_millis(5));
            }
            let elapsed = t0.elapsed();
            let now = sent.load(Ordering::Relaxed);
            let rate = (now - from) as f64 / elapsed.as_secs_f64().max(0.001);
            (now, elapsed, rate)
        };
        let (during, elapsed, rate) = wait_for(base, 10, Duration::from_secs(2));
        assert!(
            during >= base + 10 && rate >= 10.0,
            "audio stopped while the camera pull was hung: {} packets in {elapsed:?} ({rate:.0}/s)",
            during - base
        );

        // The hung device must not hold the shutdown past its bound, on the
        // thread that owns the audio loop.
        let t0 = Instant::now();
        let outcome = cam.shutdown(Duration::from_millis(50));
        let shutdown = t0.elapsed();
        assert!(
            matches!(
                outcome,
                openroom_client_media::camera_supervisor::Shutdown::TimedOut { still_open: true }
            ),
            "expected a reported timeout, got {outcome:?}"
        );
        assert!(
            shutdown < Duration::from_millis(400),
            "the stuck camera held its shutdown for {shutdown:?}"
        );

        // And the audio keeps flowing once the pull has been detached.
        let (after, elapsed, rate) = wait_for(during, 10, Duration::from_secs(2));
        assert!(
            after >= during + 10 && rate >= 10.0,
            "audio slowed after the camera shutdown: {during} then {after} packets in {elapsed:?} ({rate:.0}/s)"
        );

        stop.store(true, Ordering::Release);
        let (stats, ticks, served) = audio.join().expect("the audio thread");

        assert!(
            stats.sent >= after,
            "the send path counted {} packets, the sink {after}",
            stats.sent
        );
        assert!(
            stats.capture_overrun == 0,
            "the capture queue overflowed while the camera was stuck: {stats:?}"
        );
        assert_eq!(
            stats.encode_errors, 0,
            "an encode error while the camera was stuck: {stats:?}"
        );
        assert!(
            stats.frames >= 20,
            "only {} frames in ~500 ms; the send path was not keeping up",
            stats.frames
        );
        assert!(served > 0, "the send loop never served its session");
        // A stall is a gap far out of line with this run's own pacing. The
        // 60 ms floor keeps an unloaded run as tight as before; on a loaded
        // host the median rises with the max, while a loop blocked on the hung
        // camera is an outlier of seconds against a ~20 ms median.
        let mut gaps: Vec<Duration> = ticks
            .windows(2)
            .map(|w| w[1].saturating_duration_since(w[0]))
            .collect();
        gaps.sort_unstable();
        let median = gaps.get(gaps.len() / 2).copied().unwrap_or_default();
        let gap = gaps.last().copied().unwrap_or_default();
        // The 95th percentile, not the single worst gap: one scheduler
        // preemption is not a stall, while a loop blocked on the camera keeps
        // every following pass slow and blows the percentile out.
        let p95 = gaps.get(gaps.len() * 95 / 100).copied().unwrap_or_default();
        assert!(
            p95 < Duration::from_millis(60).max(median * 4),
            "the send loop stalled: p95 {p95:?}, worst {gap:?}, median {median:?}"
        );
        // The percentile tolerates one preemption; a block on the hung camera
        // is exactly one huge gap, so the worst gap keeps a hard (if generous)
        // ceiling that a multi-second lock still fails.
        assert!(
            gap < Duration::from_millis(250),
            "the send loop blocked for {gap:?} (p95 {p95:?}, median {median:?})"
        );

        // Let the detached worker leave its pull.
        *gate.0.lock().expect("gate") = true;
        gate.1.notify_all();
        drop(cmd_tx);
    }

    /// Records the order of the operations the send loop performs, so the
    /// isolation claim — "the microphone never waits behind video" — is a
    /// property the loop is checked against and not a comment.
    struct OrderSession {
        ops: Arc<Mutex<Vec<&'static str>>>,
        stop: Arc<AtomicBool>,
    }

    impl PacketSink for OrderSession {
        fn write_audio(&mut self, _packet: &[u8], _rtp_ms: u64) -> bool {
            self.ops.lock().expect("ops").push("audio");
            true
        }

        fn write_video(&mut self, _packet: &VideoPacket) -> bool {
            self.ops.lock().expect("ops").push("video");
            true
        }
    }

    impl SendSession for OrderSession {
        fn serve(&mut self, _wait: Duration) -> bool {
            self.ops.lock().expect("ops").push("serve");
            !self.stop.load(Ordering::Acquire)
        }

        fn connected(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_video_backlog_is_never_written_ahead_of_the_microphone() {
        // The video thread encodes on its own thread and hands access units
        // across a bounded queue; this loop must drain that queue only *after*
        // the microphone's frame for the pass is on the wire. With a backlog
        // queued up front, every pass that carries both must still write its
        // audio first — otherwise a slow encode or a stalled session would sit
        // in front of a live voice.
        let (_cmd_tx, cmd_rx) = mpsc::channel::<SendCmd>();
        let (_ref_tx, ref_rx) = mpsc::sync_channel::<Reference>(REFERENCE_QUEUE_CAP);
        let (ev_tx, _ev_rx) = event_channel();
        let mic = openroom_client_media::seat::MicSignals::default();
        let output_delay = AtomicU64::new(0);
        let mic_level: MicLevel = Arc::new(AtomicU32::new(0));
        let (vid_tx, vid_rx) = mpsc::channel::<VideoPacket>();
        let vid_slot: VideoRxSlot = Arc::new(Mutex::new(Some(vid_rx)));
        // Far more than one pass can drain, so the queue is never empty when the
        // audio write happens.
        for i in 0..600u64 {
            vid_tx
                .send(VideoPacket {
                    layer: openroom_client_media::simulcast::Layer::Q,
                    bytes: vec![0u8; 8],
                    rtp_ms: i * 33,
                    keyframe: i == 0,
                })
                .expect("queue the backlog");
        }

        let ops = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let mut session = OrderSession {
            ops: Arc::clone(&ops),
            stop: Arc::clone(&stop),
        };
        let mut path = SendPath::new(
            Box::new(Paced::new(ToneCapture::a440())),
            Box::new(OpusPureEncoder::new(OPUS_RATE, 1, encode_config()).expect("an Opus encoder")),
            Box::new(NoCanceller),
            MicPolicy::new(),
        )
        .expect("a send path over the synthetic tone");
        let mut state = SendState::new();
        let mut tell = |_muted: bool| {};

        for _ in 0..40 {
            let _ = send_pass(
                &mut path,
                &mut session,
                &cmd_rx,
                &ref_rx,
                Some(&vid_slot),
                None,
                &output_delay,
                &mic,
                true,
                &mic_level,
                &ev_tx,
                &mut tell,
                &mut state,
            );
            thread::sleep(Duration::from_millis(5));
        }
        stop.store(true, Ordering::Release);

        let ops = ops.lock().expect("ops").clone();
        // `serve` ends a pass; split the recording there.
        let mut pass_ops: Vec<Vec<&'static str>> = vec![Vec::new()];
        for op in ops {
            if op == "serve" {
                pass_ops.push(Vec::new());
            } else {
                pass_ops.last_mut().expect("a pass").push(op);
            }
        }
        let first = |pass: &[&'static str], what: &str| pass.iter().position(|o| *o == what);

        let mut with_audio = 0usize;
        let mut with_video = 0usize;
        for (i, pass) in pass_ops.iter().enumerate() {
            let audio = first(pass, "audio");
            let video = first(pass, "video");
            if audio.is_some() {
                with_audio += 1;
            }
            if video.is_some() {
                with_video += 1;
            }
            if let (Some(a), Some(v)) = (audio, video) {
                assert!(
                    a < v,
                    "pass {i} wrote video before the microphone: {pass:?}"
                );
            }
        }

        assert!(
            with_video > 0,
            "the video queue was never drained: {with_video} passes carried video"
        );
        // ~200 ms of passes at a 20 ms frame: five is a loose floor that still
        // fails a pass that stops writing audio.
        assert!(
            with_audio >= 5,
            "only {with_audio} passes carried audio while video was queued"
        );
        assert_eq!(path.stats().encode_errors, 0, "{:?}", path.stats());
    }

    #[test]
    fn a_video_burst_cannot_lengthen_an_audio_pass() {
        // A video IDR fills the bounded queue in one frame. Each `write_video`
        // on this thread costs a whole `poll_output` flush, so an unbounded
        // drain can make the pass long enough to hold the microphone's own
        // write off the capture device's cadence. The loop must cap how many
        // access units one pass writes.
        let (_cmd_tx, cmd_rx) = mpsc::channel::<SendCmd>();
        let (_ref_tx, ref_rx) = mpsc::sync_channel::<Reference>(REFERENCE_QUEUE_CAP);
        let (ev_tx, _ev_rx) = event_channel();
        let mic = openroom_client_media::seat::MicSignals::default();
        let output_delay = AtomicU64::new(0);
        let mic_level: MicLevel = Arc::new(AtomicU32::new(0));
        let (vid_tx, vid_rx) = mpsc::channel::<VideoPacket>();
        let vid_slot: VideoRxSlot = Arc::new(Mutex::new(Some(vid_rx)));
        for i in 0..600u64 {
            vid_tx
                .send(VideoPacket {
                    layer: openroom_client_media::simulcast::Layer::Q,
                    bytes: vec![0u8; 8],
                    rtp_ms: i * 33,
                    keyframe: i == 0,
                })
                .expect("queue the burst");
        }

        let ops = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let mut session = OrderSession {
            ops: Arc::clone(&ops),
            stop: Arc::clone(&stop),
        };
        let mut path = SendPath::new(
            Box::new(Paced::new(ToneCapture::a440())),
            Box::new(OpusPureEncoder::new(OPUS_RATE, 1, encode_config()).expect("an Opus encoder")),
            Box::new(NoCanceller),
            MicPolicy::new(),
        )
        .expect("a send path over the synthetic tone");
        let mut state = SendState::new();
        let mut tell = |_muted: bool| {};

        for _ in 0..40 {
            let _ = send_pass(
                &mut path,
                &mut session,
                &cmd_rx,
                &ref_rx,
                Some(&vid_slot),
                None,
                &output_delay,
                &mic,
                true,
                &mic_level,
                &ev_tx,
                &mut tell,
                &mut state,
            );
            thread::sleep(Duration::from_millis(5));
        }
        stop.store(true, Ordering::Release);

        let ops = ops.lock().expect("ops").clone();
        let mut pass_ops: Vec<Vec<&'static str>> = vec![Vec::new()];
        for op in ops {
            if op == "serve" {
                pass_ops.push(Vec::new());
            } else {
                pass_ops.last_mut().expect("a pass").push(op);
            }
        }

        let mut max_video = 0usize;
        for (i, pass) in pass_ops.iter().enumerate() {
            let video = pass.iter().filter(|o| **o == "video").count();
            assert!(
                video <= VIDEO_AUS_PER_PASS,
                "pass {i} wrote {video} access units, more than the bound {VIDEO_AUS_PER_PASS}"
            );
            max_video = max_video.max(video);
        }
        assert!(
            max_video > 0,
            "the video queue was never drained, so the bound proved nothing"
        );
    }

    /// Records every video packet a slot drain writes, in arrival order, so a
    /// rebind test can say which consumer generation saw what.
    #[derive(Default)]
    struct RecordingSink {
        packets: Arc<Mutex<Vec<VideoPacket>>>,
    }

    impl PacketSink for RecordingSink {
        fn write_audio(&mut self, _packet: &[u8], _rtp_ms: u64) -> bool {
            true
        }

        fn write_video(&mut self, packet: &VideoPacket) -> bool {
            self.packets
                .lock()
                .expect("recorded packets")
                .push(packet.clone());
            true
        }
    }

    /// Spin until f holds, or fail after limit — the video.rs shape.
    fn wait_until(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if f() {
                return true;
            }
            thread::sleep(Duration::from_millis(1));
        }
        f()
    }

    fn both_layers_keyframed(packets: &[VideoPacket]) -> bool {
        use openroom_client_media::simulcast::Layer;
        packets.iter().any(|p| p.layer == Layer::Q && p.keyframe)
            && packets.iter().any(|p| p.layer == Layer::H && p.keyframe)
    }

    /// The rebind bridge: a real synthetic camera (the unit the meeting
    /// runs), a real VideoSend encoder over its reader, and the media-loop
    /// slot holding the receiver the encoder's sender feeds — the three
    /// pieces FnF-3 re-binds, with no device and no session.
    fn synthetic_video_bridge() -> (Camera, VideoSend, VideoRxSlot, Arc<AtomicU64>) {
        let camera = Camera::with_factory(
            crate::camera::open_device(crate::camera::Source::Synthetic),
            openroom_client_media::camera_supervisor::Params {
                poll: Duration::from_millis(1),
                backoff_base: Duration::from_millis(5),
                backoff_max: Duration::from_millis(20),
                max_attempts: 5,
                shutdown_timeout: Duration::from_millis(200),
            },
            true,
        );
        assert!(
            wait_until(Duration::from_secs(5), || camera.state()
                == CameraState::Running),
            "the synthetic camera never reached Running: {:?}",
            camera.state()
        );
        let (tx, rx) = mpsc::sync_channel::<VideoPacket>(VIDEO_QUEUE_CAP);
        let pli = Arc::new(AtomicU64::new(0));
        let video_send = VideoSend::start(VideoSetup {
            reader: camera.reader(),
            pli: Arc::clone(&pli),
            honour_pli: true,
            governed: false,
            tx,
            camera_preview: Arc::new(Mutex::new(None)),
            preview_epoch: Arc::new(AtomicU64::new(0)),
        })
        .expect("the video send thread");
        let slot: VideoRxSlot = Arc::new(Mutex::new(Some(rx)));
        (camera, video_send, slot, pli)
    }

    /// One send-worker generation for the rebind tests: drain the slot into
    /// packets until stop is set, then mark joined on the way out so a test
    /// can prove the thread really ended before the next generation
    /// attaches (the join-before-attach ordering the fix relies on).
    fn spawn_video_consumer(
        slot: VideoRxSlot,
        packets: Arc<Mutex<Vec<VideoPacket>>>,
        stop: Arc<AtomicBool>,
        joined: Arc<AtomicBool>,
    ) -> thread::JoinHandle<()> {
        thread::spawn(move || {
            let mut sink = RecordingSink { packets };
            while !stop.load(Ordering::Acquire) {
                let _ = drain_video_slot(&slot, &mut sink);
                thread::sleep(Duration::from_millis(1));
            }
            joined.store(true, Ordering::Release);
        })
    }

    /// Stop a consumer generation and prove its packet count is frozen: the
    /// join has happened, and a settle window passes with nothing arriving —
    /// a still-living consumer (or a second drainer) would move the count.
    /// Returns the frozen count.
    fn stop_consumer(
        consumer: thread::JoinHandle<()>,
        stop: &AtomicBool,
        joined: &AtomicBool,
        packets: &Arc<Mutex<Vec<VideoPacket>>>,
    ) -> usize {
        stop.store(true, Ordering::Release);
        consumer.join().expect("the consumer thread");
        assert!(joined.load(Ordering::Acquire), "the consumer never exited");
        let frozen = packets.lock().expect("recorded packets").len();
        thread::sleep(Duration::from_millis(100));
        assert_eq!(
            packets.lock().expect("recorded packets").len(),
            frozen,
            "packets kept arriving after the consumer joined"
        );
        frozen
    }

    /// Wait until packets carries a keyframe on both layers, re-asserting
    /// the PLI bits periodically — the shape of the far side's PLI backstop
    /// after a rebind, and the guard against the encoder's 300 ms debounce
    /// suppressing the single bit-set a rebuild performs.
    fn wait_for_both_layer_keyframes(
        packets: &Arc<Mutex<Vec<VideoPacket>>>,
        pli: &AtomicU64,
    ) -> bool {
        use openroom_client_media::simulcast::Layer;
        let bits = Layer::Q.bit() | Layer::H.bit();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut last_kick = Instant::now();
        loop {
            {
                let held = packets.lock().expect("recorded packets");
                if both_layers_keyframed(&held) {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            if last_kick.elapsed() >= Duration::from_millis(400) {
                pli.fetch_or(bits, Ordering::AcqRel);
                last_kick = Instant::now();
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_reattached_video_receiver_survives_a_publisher_stop_and_start() {
        // FnF-3: the receiver lives in the media-loop slot, outside any one
        // publisher generation. Stopping consumer 1 (the old publisher's
        // send worker, joined) must not disconnect the encoder or strand
        // the receiver: consumer 2 — and consumer 3, a second rebind —
        // attach the same slot and receive, with a fresh IDR per layer
        // after the retained pli bits are set, exactly as a Tier-2 rebuild
        // re-binds after publisher = None.
        use openroom_client_media::simulcast::Layer;
        let (mut camera, mut video_send, slot, pli) = synthetic_video_bridge();
        let opens_before = camera.counters().opens;
        assert!(opens_before >= 1, "the synthetic camera never opened");
        let bits = Layer::Q.bit() | Layer::H.bit();

        // Generation 1: the first publisher.
        let packets1 = Arc::new(Mutex::new(Vec::new()));
        let stop1 = Arc::new(AtomicBool::new(false));
        let joined1 = Arc::new(AtomicBool::new(false));
        let consumer1 = spawn_video_consumer(
            Arc::clone(&slot),
            Arc::clone(&packets1),
            Arc::clone(&stop1),
            Arc::clone(&joined1),
        );
        assert!(
            wait_until(Duration::from_secs(5), || {
                let held = packets1.lock().expect("recorded packets");
                held.iter().any(|p| p.layer == Layer::Q) && held.iter().any(|p| p.layer == Layer::H)
            }),
            "consumer 1 never received both layers"
        );
        let frozen1 = stop_consumer(consumer1, &stop1, &joined1, &packets1);
        assert!(frozen1 > 0, "consumer 1 received nothing to freeze");
        assert!(
            video_send.is_alive(),
            "the encoder died when consumer 1 stopped: its tx was disconnected"
        );

        // Generation 2: the rebind. Same slot, pli bits set after attach.
        pli.fetch_or(bits, Ordering::AcqRel);
        let packets2 = Arc::new(Mutex::new(Vec::new()));
        let stop2 = Arc::new(AtomicBool::new(false));
        let joined2 = Arc::new(AtomicBool::new(false));
        let consumer2 = spawn_video_consumer(
            Arc::clone(&slot),
            Arc::clone(&packets2),
            Arc::clone(&stop2),
            Arc::clone(&joined2),
        );
        assert!(
            wait_for_both_layer_keyframes(&packets2, &pli),
            "consumer 2 got no keyframe on both layers after the rebind"
        );
        let frozen2 = stop_consumer(consumer2, &stop2, &joined2, &packets2);
        assert!(frozen2 > 0, "consumer 2 received nothing to freeze");
        assert_eq!(
            packets1.lock().expect("recorded packets").len(),
            frozen1,
            "consumer 1 moved after its join"
        );
        assert!(
            video_send.is_alive(),
            "the encoder died at the first rebind"
        );

        // Generation 3: a second rebind is the same operation.
        pli.fetch_or(bits, Ordering::AcqRel);
        let packets3 = Arc::new(Mutex::new(Vec::new()));
        let stop3 = Arc::new(AtomicBool::new(false));
        let joined3 = Arc::new(AtomicBool::new(false));
        let consumer3 = spawn_video_consumer(
            Arc::clone(&slot),
            Arc::clone(&packets3),
            Arc::clone(&stop3),
            Arc::clone(&joined3),
        );
        assert!(
            wait_for_both_layer_keyframes(&packets3, &pli),
            "consumer 3 got no keyframe on both layers after the second rebind"
        );
        stop_consumer(consumer3, &stop3, &joined3, &packets3);
        assert_eq!(
            packets1.lock().expect("recorded packets").len(),
            frozen1,
            "consumer 1 moved after the second rebind"
        );
        assert_eq!(
            packets2.lock().expect("recorded packets").len(),
            frozen2,
            "consumer 2 moved after its join"
        );
        assert_eq!(
            camera.counters().opens,
            opens_before,
            "a rebind reopened the camera device"
        );
        assert!(video_send.is_alive());

        video_send.stop();
        let _ = camera.shutdown(SHUTDOWN_BOUND);
    }

    #[test]
    fn camera_off_at_rebind_attaches_but_sends_nothing_until_on() {
        // FnF-3's off case: a rebuild while the camera is off still attaches
        // the slot and re-offers the pli (the m-line must persist), but the
        // fix sets no pli bits and the encoder encodes nothing while off —
        // so a later toggle-on is what resumes video, on the existing
        // resume-IDR path, with exactly one device reopen.
        let (mut camera, mut video_send, slot, pli) = synthetic_video_bridge();

        camera.set_enabled(false);
        assert!(
            wait_until(Duration::from_secs(5), || camera.state()
                == CameraState::Off),
            "the camera never reached Off: {:?}",
            camera.state()
        );
        assert!(
            wait_until(Duration::from_secs(5), || {
                video_send.stats().camera_off_frames > 0
            }),
            "the encoder never entered its camera-off branch"
        );
        // The slot still holds the receiver: off detaches nothing.
        {
            let held = slot.lock().expect("the video slot");
            assert!(held.is_some(), "camera-off dropped the retained receiver");
        }
        assert_eq!(
            pli.load(Ordering::Acquire),
            0,
            "the off rebind set pli bits"
        );

        // Clear whatever the encoder queued before it saw the off state —
        // the encoder's off branch queues nothing new, so this terminates —
        // then a drain window against the still-attached slot: no packets.
        let packets = Arc::new(Mutex::new(Vec::new()));
        let mut sink = RecordingSink {
            packets: Arc::clone(&packets),
        };
        assert!(
            wait_until(Duration::from_secs(5), || {
                drain_video_slot(&slot, &mut sink) == 0
            }),
            "the pre-off backlog never drained"
        );
        packets.lock().expect("recorded packets").clear();
        let window = Instant::now();
        let mut drained_off = 0u64;
        while window.elapsed() < Duration::from_millis(300) {
            drained_off += drain_video_slot(&slot, &mut sink);
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(drained_off, 0, "packets drained while the camera was off");
        assert!(
            packets.lock().expect("recorded packets").is_empty(),
            "packets arrived while the camera was off"
        );

        // Toggle on: the resume-IDR path sends a keyframe on both layers,
        // and the supervisor reopens the device exactly once.
        let opens_before_on = camera.counters().opens;
        camera.set_enabled(true);
        assert!(
            wait_until(Duration::from_secs(5), || {
                let _ = drain_video_slot(&slot, &mut sink);
                let held = packets.lock().expect("recorded packets");
                both_layers_keyframed(&held)
            }),
            "no resumed keyframe on both layers after toggle-on"
        );
        assert_eq!(
            camera.counters().opens,
            opens_before_on + 1,
            "toggle-on did not reopen the device exactly once"
        );
        assert_eq!(
            pli.load(Ordering::Acquire),
            0,
            "pli bits appeared with no rebind-side set"
        );
        {
            let held = slot.lock().expect("the video slot");
            assert!(held.is_some(), "toggle-on lost the retained receiver");
        }

        video_send.stop();
        let _ = camera.shutdown(SHUTDOWN_BOUND);
    }

    #[test]
    fn a_stopped_capture_is_stopped_by_the_fade_bound_not_only_the_gain() {
        // A live, audible mix that has just been asked to stop: nothing to do
        // yet, so the graceful fade can drain.
        let at_edge = Instant::now();
        assert!(
            !loopback_stop_due(true, 1.0, Some(at_edge), at_edge),
            "a capture was torn down the instant the falling edge arrived"
        );
        // Past the bound the fade is abandoned even though the gain never moved:
        // the escape for a send path that stopped producing frames.
        assert!(
            loopback_stop_due(true, 1.0, Some(at_edge), at_edge + LOOPBACK_FADE_BOUND),
            "a capture outlived the share because the fade never advanced"
        );
        // A faded mix stops at once, well inside the bound.
        assert!(
            loopback_stop_due(true, 0.0, Some(at_edge), at_edge),
            "a faded mix was not stopped"
        );
        // Nothing running, or nothing asked to stop: leave it alone.
        assert!(
            !loopback_stop_due(false, 1.0, Some(at_edge), at_edge),
            "a capture that is not running was stopped"
        );
        assert!(
            !loopback_stop_due(true, 1.0, None, at_edge + LOOPBACK_FADE_BOUND),
            "a capture never asked to stop was torn down"
        );
    }

    #[test]
    fn quality_sample_deltas_gaps_errors_and_jitter() {
        // W2-L16: the estimator feed is the delta since the previous
        // snapshot, so a counter that merely stays high (cumulative) must
        // not read as fresh damage, and a fresh gap/error burst must.
        fn stats_with(
            gaps: u64,
            video_errors: u64,
            audio_errors: u64,
            jitter_p95_ms: f64,
        ) -> Stats {
            let mut report = openroom_client_media::report::DecodeReport {
                gaps,
                ..Default::default()
            };
            report.video[0].errors = video_errors;
            report.audio[0].errors = audio_errors;
            let jitter = openroom_client_media::jitter::JitterStats {
                jitter_p95_ms,
                ..Default::default()
            };
            let audio = openroom_client_media::pipeline::AudioView {
                jitter,
                ..Default::default()
            };
            Stats {
                report,
                mix: Default::default(),
                pacer: Default::default(),
                device_queued_frames: 0,
                device_underruns: 0,
                device_errors: 0,
                device_recoveries: 0,
                device_stalls: 0,
                device_dropped_frames: 0,
                budget_cores: 0.0,
                load_cores: 0.0,
                pressure: 0,
                connected: true,
                slots: vec![openroom_client_media::pipeline::SlotView {
                    label: "peer".to_string(),
                    priority: Priority::Visible,
                    action: openroom_client_media::policy::DecodeAction::Full,
                    offered: 0,
                    pictures: 0,
                    skipped: 0,
                    skipped_gops: 0,
                    frozen_frames: 0,
                    hidden_decode_skipped: 0,
                    decode_ms_avg: 0.0,
                    decode_ms_max: 0.0,
                    pre_idr_dropped: 0,
                    convert_ms_avg: 0.0,
                    errors: 0,
                    backlog: 0,
                    backlog_max: 0,
                    backend: "none",
                    mft_name: None,
                    audio: Some(audio),
                }],
            }
        }

        let prev = stats_with(5, 1, 2, 10.0);
        let cur = stats_with(7, 4, 2, 42.5);
        let sample = quality_sample(&prev, &cur, true, Some(33.0), Some(1.5));
        assert!(sample.connected, "the connected flag did not carry over");
        assert_eq!(sample.rtt_ms, Some(33.0), "the RTT sample did not carry");
        assert_eq!(sample.loss_pct, Some(1.5), "the loss sample did not carry");
        assert_eq!(sample.gaps_delta, 2, "gaps did not delta");
        assert_eq!(
            sample.errors_delta, 3,
            "video+audio errors did not delta together"
        );
        assert_eq!(
            sample.jitter_p95_ms, 42.5,
            "the cur jitter p95 did not carry"
        );

        // Identical snapshots delta to zero, and a counter reset (a rebuilt
        // pipeline restarting its report) saturates instead of wrapping.
        let steady = quality_sample(&cur, &cur, false, None, None);
        assert_eq!(steady.rtt_ms, None);
        assert_eq!(steady.loss_pct, None);
        assert_eq!(steady.gaps_delta, 0);
        assert_eq!(steady.errors_delta, 0);
        assert!(!steady.connected);
        let reset = quality_sample(&cur, &prev, true, None, None);
        assert_eq!(reset.gaps_delta, 0, "a counter reset wrapped");
        assert_eq!(reset.errors_delta, 0, "a counter reset wrapped");
    }

    #[test]
    fn combined_transport_metrics_takes_the_worst_leg_and_sanitises() {
        let none = TransportStats::default();
        assert_eq!(
            combined_transport_metrics(Some(&none), Some(&none)),
            (None, None)
        );
        let sub = TransportStats {
            ingress_loss_fraction: Some(0.025),
            ..Default::default()
        };
        let pub_ = TransportStats {
            rtt_ms: Some(80.0),
            egress_loss_fraction: Some(0.01),
            ..Default::default()
        };
        let (rtt, loss) = combined_transport_metrics(Some(&sub), Some(&pub_));
        assert_eq!(rtt, Some(80.0));
        assert_eq!(loss, Some(2.5), "the worse (subscriber) loss fraction wins");
        // Worst leg wins both axes independently.
        let sub2 = TransportStats {
            rtt_ms: Some(240.0),
            ingress_loss_fraction: Some(0.09),
            ..Default::default()
        };
        let (rtt, loss) = combined_transport_metrics(Some(&sub2), Some(&pub_));
        assert_eq!(rtt, Some(240.0));
        assert_eq!(loss, Some(9.0));
        // Non-finite values and negative RTT are unknown, never evidence;
        // a finite negative fraction clamps to zero percent.
        let bad = TransportStats {
            rtt_ms: Some(f32::NAN),
            ingress_loss_fraction: Some(f32::INFINITY),
            ..Default::default()
        };
        assert_eq!(combined_transport_metrics(Some(&bad), None), (None, None));
        let neg = TransportStats {
            rtt_ms: Some(-5.0),
            egress_loss_fraction: Some(-0.5),
            ..Default::default()
        };
        let (rtt, loss) = combined_transport_metrics(None, Some(&neg));
        assert_eq!(rtt, None);
        assert_eq!(loss, Some(0.0));
    }

    #[test]
    fn net_stats_gate_parses_the_off_values() {
        assert!(net_stats_enabled_from(None));
        assert!(net_stats_enabled_from(Some("on")));
        assert!(!net_stats_enabled_from(Some("off")));
        assert!(!net_stats_enabled_from(Some("none")));
        assert!(!net_stats_enabled_from(Some("0")));
    }
}
