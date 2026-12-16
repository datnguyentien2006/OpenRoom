//! The pre-join lobby's local-only media preview.
//!
//! This is the meeting's media thread with the network taken out. While the
//! user sits on the lobby it opens a camera and a microphone on the machine and
//! shows the newest camera frame and the microphone's level; it never opens a
//! socket, never signals, and never publishes. The room only exists after
//! **Join**, and the handoff is deterministic: the preview's devices are
//! released *before* the meeting's media thread starts, so Windows' camera
//! (which a process holds exclusively) is never asked for twice at once.
//!
//! The shape mirrors `crate::media::Handle`: a command channel the UI writes,
//! an event channel the UI drains through a subscription, and two lock-free
//! slots the UI reads once per frame (the camera picture and the level meter).
//! The camera is the same `crate::camera::Camera` the meeting uses and the meter
//! is the same `LevelTap` the send path uses, so the lobby shows what the
//! meeting will do.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::futures::Stream;
use iced::futures::channel::mpsc as futures_mpsc;
use openroom_client_media::camera_supervisor::CameraState;
use openroom_client_media::device_select::{
    DeviceInventory, DeviceKind, DeviceSelection, FallbackReason,
};
use openroom_client_media::playback::AudioCapture;

use crate::camera::{Camera, SHUTDOWN_BOUND, Source};
use crate::media::{self, MicLevel};
use crate::video::{CameraPreviewSlot, clear_camera_preview, publish_camera_preview};

/// Opens the preview's microphone. Production opens the host device through
/// [`open_host_microphone`]; the thread-lifecycle unit test installs
/// `no_microphone`, the identical start/inventory/bounded-stop path with no
/// physical WASAPI device attached.
type MicOpener = fn(&DeviceSelection) -> Result<Box<dyn AudioCapture>, String>;

/// The production microphone opener: the real host device, or the feature-off
/// error string. It is the meeting's own opener, so the lobby opens exactly the
/// microphone the room will.
fn open_host_microphone(sel: &DeviceSelection) -> Result<Box<dyn AudioCapture>, String> {
    media::open_microphone_selected(sel)
}

/// The silent opener the lifecycle test uses: it never touches a host device,
/// reporting the same error a build without `audio-device` would, so the
/// preview thread opens no physical audio while keeping the full start/stop
/// contract under test.
#[cfg(test)]
fn no_microphone(_sel: &DeviceSelection) -> Result<Box<dyn AudioCapture>, String> {
    Err("the preview was started without a microphone".to_string())
}

/// How often the preview thread drains its commands and pulls a fresh frame.
///
/// Fast enough that a toggle feels immediate and the 30 fps camera never queues
/// more than one frame (the slot is latest-frame-wins), slow enough that the
/// preview costs an idle thread almost nothing while the user reads the form.
const TICK: Duration = Duration::from_millis(15);

/// What the lobby preview is told to do. The mirror of `media::Command`, minus
/// everything that needs a room.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Turn the local camera on (opening a device) or off (releasing it).
    SetCam(bool),
    /// Mute or unmute the local microphone. Muting drives the meter to `0.0`
    /// without stopping the capture, so unmuting is instant.
    SetMicMuted(bool),
    /// Re-enumerate the machine's devices off the UI thread.
    RefreshDevices,
    /// Switch the microphone, the speaker or the camera the preview uses.
    SwitchMic(DeviceSelection),
    SwitchSpeaker(DeviceSelection),
    SwitchCamera(DeviceSelection),
    /// Play a short local test chime on the selected speaker.
    TestSpeaker,
    /// Release every device and end the thread.
    Stop,
}

/// Whether the speaker test played.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeakerTest {
    Played,
    Unavailable,
}

/// What the lobby preview reports back. The mirror of `media::Event`.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The machine's device inventory, re-enumerated off the UI thread.
    Devices(DeviceInventory),
    /// The camera's state changed (a toggle landing, a loss, a recovery).
    Camera(CameraState),
    /// A pick fell back to the system default, or a device went away. When the
    /// preview's switch carries a selection, it is the one now in force: the
    /// screen commits it so the picker stops ticking a device the preview did
    /// not open. `None` is a report with no correction.
    DeviceNotice {
        kind: DeviceKind,
        reason: FallbackReason,
        selection: Option<DeviceSelection>,
    },
    /// The speaker test's result.
    SpeakerTest(SpeakerTest),
    /// The thread released its devices and ended.
    Stopped,
}

/// What the preview starts with: the toggles and the three picks the user made
/// in the lobby carry straight into it, so returning to the lobby restores them.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub cam: bool,
    pub mic_muted: bool,
    pub mic: DeviceSelection,
    pub speaker: DeviceSelection,
    pub camera: DeviceSelection,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            cam: true,
            mic_muted: false,
            mic: DeviceSelection::Default,
            speaker: DeviceSelection::Default,
            camera: DeviceSelection::Default,
        }
    }
}

/// A local preview the handoff can release deterministically.
///
/// A trait, not the concrete `Handle`, so the stop-before-start ordering is a
/// unit test with a fake that records the two calls — the invariant is the
/// order, and a test that can see the order is what proves it.
pub trait PreviewSession {
    /// Release every device the preview holds. Blocks (bounded) until released;
    /// `true` if the release completed within `bound`.
    fn stop(&self, bound: Duration) -> bool;
}

/// Release the lobby's devices, then start the meeting. **The one place the
/// handoff order is written.** Stop first, always: the meeting's media thread
/// opens the camera the moment it starts, and the lobby must not be holding it.
pub fn handoff<T>(preview: Option<&dyn PreviewSession>, start: impl FnOnce() -> T) -> T {
    if let Some(preview) = preview
        && !preview.stop(SHUTDOWN_BOUND)
    {
        tracing::warn!("the lobby preview did not release within the bound; starting anyway");
    }
    start()
}

/// A cheap, shareable handle to the preview thread, in the shape of
/// `media::Handle` so the app installs its subscription the same way.
#[derive(Clone)]
pub struct Handle {
    commands: Sender<Command>,
    events: Arc<Mutex<Option<futures_mpsc::UnboundedReceiver<Event>>>>,
    camera_preview: CameraPreviewSlot,
    mic_level: MicLevel,
    stopped: Arc<AtomicBool>,
    /// Every command this handle dispatched, in order. Test-only, exactly as
    /// `media::Handle`'s is: a UI test asserts which command a control sends
    /// without racing the preview thread.
    #[cfg(test)]
    sent: Arc<Mutex<Vec<Command>>>,
    id: u64,
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("lobby::Handle").finish_non_exhaustive()
    }
}

impl std::hash::Hash for Handle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl PartialEq for Handle {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for Handle {}

impl PreviewSession for Handle {
    fn stop(&self, bound: Duration) -> bool {
        Handle::stop(self, bound)
    }
}

impl Handle {
    /// Start the preview thread. `source` is the camera source to open; a build
    /// with no backend and no `OPENROOM_CAMERA` override passes `Source::None`, and
    /// the preview then shows the placeholder rather than failing. The
    /// microphone is the real host device in an `audio-device` build; otherwise
    /// the preview reports no audio device.
    pub fn start(config: Config, source: Source) -> Self {
        Self::start_with(config, source, open_host_microphone)
    }

    /// Start the preview thread with no microphone: the identical thread, event
    /// stream and bounded stop, but no host audio device. Test-only, so the
    /// start -> inventory -> stop contract stays exercised on a machine whose
    /// microphone `open_mic` would otherwise open under `audio-device`.
    #[cfg(test)]
    pub(crate) fn start_silent(config: Config, source: Source) -> Self {
        Self::start_with(config, source, no_microphone)
    }

    /// The one start body both `start` and `start_silent` run, so the two differ
    /// only in the microphone opener.
    fn start_with(config: Config, source: Source, mic_opener: MicOpener) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let (command_tx, command_rx) = mpsc::channel::<Command>();
        let (event_tx, event_rx) = futures_mpsc::unbounded::<Event>();
        let camera_preview: CameraPreviewSlot = Arc::new(Mutex::new(None));
        let mic_level: MicLevel = Arc::new(AtomicU32::new(0));
        let stopped = Arc::new(AtomicBool::new(false));
        #[cfg(test)]
        let sent = Arc::new(Mutex::new(Vec::new()));

        let thread_camera_preview = Arc::clone(&camera_preview);
        let thread_mic_level = Arc::clone(&mic_level);
        let thread_stopped = Arc::clone(&stopped);
        std::thread::Builder::new()
            .name("zr-lobby".into())
            .spawn(move || {
                let _ = event_tx.unbounded_send(Event::Devices(media::enumerate_devices()));
                run(
                    config,
                    source,
                    mic_opener,
                    thread_camera_preview,
                    thread_mic_level,
                    command_rx,
                    event_tx,
                );
                thread_stopped.store(true, Ordering::Release);
            })
            .expect("the OS could not give us a thread for the lobby preview");

        Self {
            commands: command_tx,
            events: Arc::new(Mutex::new(Some(event_rx))),
            camera_preview,
            mic_level,
            stopped,
            #[cfg(test)]
            sent,
            id: NEXT.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// The local camera's self-view slot, for the mirrored preview tile.
    pub fn camera_preview(&self) -> CameraPreviewSlot {
        Arc::clone(&self.camera_preview)
    }

    /// The lock-free microphone meter slot, for the level bar.
    pub fn mic_level(&self) -> MicLevel {
        Arc::clone(&self.mic_level)
    }

    /// Send a command to the preview thread.
    pub fn send(&self, command: Command) {
        #[cfg(test)]
        self.sent.lock().expect("sent lock").push(command.clone());
        // A send that fails means the thread is gone; a preview that has already
        // stopped has nothing to do, and the next join starts a fresh one.
        let _ = self.commands.send(command);
    }

    /// Release every device and wait, bounded, for the thread to confirm it.
    ///
    /// The thread sets `stopped` only after `shutdown` has returned, and
    /// `shutdown` waits for the camera worker to drop its device, so a `true`
    /// here means the camera and microphone handles are closed. `false` at the
    /// bound means the preview was detached (a camera stuck in a blocking pull)
    /// rather than waited on forever; the meeting still starts.
    pub fn stop(&self, bound: Duration) -> bool {
        let _ = self.commands.send(Command::Stop);
        let deadline = Instant::now() + bound;
        while !self.stopped.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    /// Take the event stream once, without iced. Same single-consumer rule as
    /// `media::Handle`.
    #[cfg(test)]
    pub(crate) fn take_events(&self) -> Option<futures_mpsc::UnboundedReceiver<Event>> {
        self.events.lock().expect("event receiver lock").take()
    }

    /// Every command this handle dispatched, in order. Test-only.
    #[cfg(test)]
    pub(crate) fn sent_commands(&self) -> Vec<Command> {
        self.sent.lock().expect("sent lock").clone()
    }
}

/// The subscription the app installs while the lobby is up.
pub fn subscription(handle: &Handle) -> iced::Subscription<Event> {
    iced::Subscription::run_with(handle.clone(), listen)
}

fn listen(handle: &Handle) -> impl Stream<Item = Event> + use<> {
    crate::stream_once::take_or_spent(handle.events.lock().expect("event receiver lock").take())
}

/// The preview thread's body: drain commands, keep the slots fresh, repeat.
fn run(
    config: Config,
    source: Source,
    mic_opener: MicOpener,
    camera_preview: CameraPreviewSlot,
    mic_level: MicLevel,
    commands: Receiver<Command>,
    events: futures_mpsc::UnboundedSender<Event>,
) {
    let mut state = State::new(config, camera_preview, mic_level, source, mic_opener);
    loop {
        loop {
            match commands.try_recv() {
                Ok(Command::Stop) => {
                    state.shutdown();
                    let _ = events.unbounded_send(Event::Stopped);
                    return;
                }
                Ok(command) => state.apply(command, &events),
                Err(TryRecvError::Empty) => break,
                // The UI dropped the handle without a Stop: release anyway.
                Err(TryRecvError::Disconnected) => {
                    state.shutdown();
                    return;
                }
            }
        }
        state.tick(&events);
        std::thread::sleep(TICK);
    }
}

/// The preview thread's own state. Everything here lives on the one thread, so a
/// capture or a camera handle never crosses one — the same rule the media thread
/// follows.
struct State {
    cam_on: bool,
    mic_muted: bool,
    mic_sel: DeviceSelection,
    speaker_sel: DeviceSelection,
    camera_sel: DeviceSelection,
    source: Source,
    camera: Option<Camera>,
    capture: Option<Box<dyn AudioCapture>>,
    /// The block the capture is drained into; reused, so a tick allocates
    /// nothing.
    scratch: Vec<f32>,
    camera_preview: CameraPreviewSlot,
    /// The self-view stop epoch, shared shape with the meeting's media loop. The
    /// lobby preview runs on one thread, so nothing bumps it here; it exists so
    /// the publish call is the same one the meeting's encode thread uses.
    preview_epoch: Arc<AtomicU64>,
    mic_level: MicLevel,
    /// Opens the microphone: the host device in production, a silent opener in
    /// the lifecycle test, so the thread never opens audio hardware on a bench.
    mic_opener: MicOpener,
}

impl State {
    fn new(
        config: Config,
        camera_preview: CameraPreviewSlot,
        mic_level: MicLevel,
        source: Source,
        mic_opener: MicOpener,
    ) -> Self {
        let mut state = Self {
            cam_on: config.cam,
            mic_muted: config.mic_muted,
            mic_sel: config.mic,
            speaker_sel: config.speaker,
            camera_sel: config.camera,
            source,
            camera: None,
            capture: None,
            scratch: Vec::new(),
            camera_preview,
            preview_epoch: Arc::new(AtomicU64::new(0)),
            mic_level,
            mic_opener,
        };
        if state.cam_on {
            state.open_camera();
        }
        state.open_mic();
        state
    }

    /// Open the camera on the current pick, if the build and the environment
    /// have one. A build with no source leaves `camera` as `None` and the
    /// preview shows the placeholder.
    fn open_camera(&mut self) {
        if self.camera.is_some() {
            return;
        }
        self.camera = Camera::start_selected(self.source, true, &self.camera_sel);
        if self.camera.is_some() {
            tracing::info!(selection = ?self.camera_sel, "lobby preview camera opened");
        }
    }

    /// Open the microphone on the current pick, tapping it into the meter slot.
    /// A build with no audio device, or a pick that will not open, leaves the
    /// microphone absent and the meter at zero.
    fn open_mic(&mut self) {
        if self.capture.is_some() {
            return;
        }
        match (self.mic_opener)(&self.mic_sel) {
            Ok(capture) => {
                self.capture = Some(media::tapped_capture(capture, Arc::clone(&self.mic_level)));
                tracing::info!(selection = ?self.mic_sel, "lobby preview microphone opened");
            }
            Err(error) => {
                tracing::debug!(%error, "lobby preview has no microphone");
            }
        }
    }

    fn apply(&mut self, command: Command, events: &futures_mpsc::UnboundedSender<Event>) {
        match command {
            Command::SetCam(on) => {
                self.cam_on = on;
                match (&self.camera, on) {
                    (Some(camera), true) => camera.set_enabled(true),
                    (Some(camera), false) => {
                        camera.set_enabled(false);
                        clear_camera_preview(&self.camera_preview);
                    }
                    (None, true) => self.open_camera(),
                    (None, false) => clear_camera_preview(&self.camera_preview),
                }
                tracing::info!(on, "lobby preview camera toggled");
            }
            Command::SetMicMuted(muted) => {
                self.mic_muted = muted;
                if muted {
                    media::store_mic_level(&self.mic_level, 0.0);
                }
                tracing::info!(muted, "lobby preview microphone toggled");
            }
            Command::RefreshDevices => {
                let _ = events.unbounded_send(Event::Devices(media::enumerate_devices()));
            }
            Command::SwitchMic(sel) => self.switch_mic(sel, events),
            Command::SwitchSpeaker(sel) => self.speaker_sel = sel,
            Command::SwitchCamera(sel) => {
                self.camera_sel = sel.clone();
                match &self.camera {
                    Some(camera) if camera.switch(&sel) => {}
                    Some(_) => {
                        let _ = events.unbounded_send(Event::DeviceNotice {
                            kind: DeviceKind::Camera,
                            reason: FallbackReason::NoDevices,
                            selection: None,
                        });
                    }
                    None => self.open_camera(),
                }
            }
            Command::TestSpeaker => {
                // Off the command loop: opening the device and draining the tone
                // can take most of `SHUTDOWN_BOUND`, and a `Stop` queued behind
                // it would then miss the bounded handoff's window while the
                // preview still held the camera. A detached thread keeps the
                // loop free to answer `Stop` at once.
                let sel = self.speaker_sel.clone();
                let events = events.clone();
                std::thread::spawn(move || {
                    let played = media::play_test_tone(&sel).is_ok();
                    if !played {
                        let _ = events.unbounded_send(Event::DeviceNotice {
                            kind: DeviceKind::Speaker,
                            reason: FallbackReason::OpenFailed,
                            selection: None,
                        });
                    }
                    let _ = events.unbounded_send(Event::SpeakerTest(if played {
                        SpeakerTest::Played
                    } else {
                        SpeakerTest::Unavailable
                    }));
                });
            }
            Command::Stop => {}
        }
    }

    /// Switch the microphone, falling back to the system default on a pick that
    /// will not open — exactly the meeting's rule, so the lobby never lies about
    /// which microphone the room will hear.
    fn switch_mic(&mut self, sel: DeviceSelection, events: &futures_mpsc::UnboundedSender<Event>) {
        self.capture = None;
        match (self.mic_opener)(&sel) {
            Ok(capture) => {
                self.mic_sel = sel;
                self.capture = Some(media::tapped_capture(capture, Arc::clone(&self.mic_level)));
            }
            Err(error) => {
                tracing::warn!(%error, ?sel, "lobby microphone switch fell back");
                self.mic_sel = DeviceSelection::Default;
                if let Ok(capture) = (self.mic_opener)(&DeviceSelection::Default) {
                    self.capture =
                        Some(media::tapped_capture(capture, Arc::clone(&self.mic_level)));
                }
                // The pick could not open, so the preview fell back to the
                // system default and its record already says so: carry that as
                // the selection in force so the screen's tick follows it.
                let _ = events.unbounded_send(Event::DeviceNotice {
                    kind: DeviceKind::Mic,
                    reason: FallbackReason::Lost,
                    selection: Some(DeviceSelection::Default),
                });
            }
        }
    }

    /// One tick: publish the newest camera frame, read the microphone, and
    /// report a camera transition.
    fn tick(&mut self, events: &futures_mpsc::UnboundedSender<Event>) {
        if self.cam_on
            && let Some(camera) = &self.camera
            && let Some((frame, generation)) = camera.reader().latest()
        {
            let epoch = self.preview_epoch.load(Ordering::Acquire);
            publish_camera_preview(
                &self.camera_preview,
                &self.preview_epoch,
                epoch,
                generation,
                &frame,
            );
        }
        if let Some(camera) = &mut self.camera
            && let Some(state) = camera.take_state_change()
        {
            let _ = events.unbounded_send(Event::Camera(state));
        }
        if let Some(capture) = &mut self.capture {
            let want = (capture.sample_rate().max(1) as usize / 100).max(64)
                * capture.channels().max(1) as usize;
            if self.scratch.len() < want {
                self.scratch.resize(want, 0.0);
            }
            let _ = capture.read(&mut self.scratch);
            if self.mic_muted {
                media::store_mic_level(&self.mic_level, 0.0);
            }
        } else {
            media::store_mic_level(&self.mic_level, 0.0);
        }
    }

    /// Release the camera and the microphone, bounded. The camera's own
    /// `shutdown` waits for the worker to drop the device, so when this returns
    /// the handles are closed and the meeting can open them.
    fn shutdown(&mut self) {
        if let Some(mut camera) = self.camera.take() {
            let _ = camera.shutdown(SHUTDOWN_BOUND);
        }
        clear_camera_preview(&self.camera_preview);
        self.capture = None;
        media::store_mic_level(&self.mic_level, 0.0);
        tracing::info!("lobby preview stopped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_handoff_stops_the_preview_before_it_starts_the_meeting() {
        // The whole point of the trait: the ordering of the two calls is what
        // keeps the meeting from asking Windows for a camera the preview still
        // holds. A fake records the order the real code cannot be made to.
        struct Recorder {
            log: Mutex<Vec<&'static str>>,
        }
        impl PreviewSession for Recorder {
            fn stop(&self, _bound: Duration) -> bool {
                self.log.lock().expect("log").push("stop");
                true
            }
        }
        let recorder = Recorder {
            log: Mutex::new(Vec::new()),
        };
        let started = handoff(Some(&recorder), || {
            recorder.log.lock().expect("log").push("start");
            7
        });
        assert_eq!(started, 7);
        assert_eq!(*recorder.log.lock().expect("log"), vec!["stop", "start"]);
    }

    #[test]
    fn the_handoff_without_a_preview_just_runs_the_start() {
        assert_eq!(handoff(None, || 3), 3);
    }

    #[test]
    fn the_default_config_previews_with_the_camera_on_and_the_microphone_live() {
        let config = Config::default();
        assert!(config.cam);
        assert!(!config.mic_muted);
        assert!(config.mic.is_default());
        assert!(config.speaker.is_default());
        assert!(config.camera.is_default());
    }

    #[test]
    fn a_started_preview_reports_the_inventory_then_stops_on_command() {
        // The silent start spawns the same preview thread as `Handle::start`
        // (both go through `start_with`), but installs a no-device microphone
        // opener, so the start -> inventory -> bounded-stop contract holds
        // without opening the host WASAPI device `open_mic` would pick up under
        // `audio-device`.
        let handle = Handle::start_silent(Config::default(), Source::None);
        let mut events = handle.take_events().expect("first taker owns the stream");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut first = None;
        while Instant::now() < deadline && first.is_none() {
            match events.try_recv() {
                Ok(event) => first = Some(event),
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        assert!(
            matches!(first, Some(Event::Devices(_))),
            "expected the inventory first, got {first:?}"
        );
        assert!(
            handle.stop(SHUTDOWN_BOUND),
            "the preview did not stop in time"
        );
    }
}
