//! The meeting's camera: one [`CameraSupervisor`] on its own thread, and the
//! policy around which device to open.
//!
//! This is the device half of the meeting's lifecycle, and it is deliberately
//! thin. The state machine (`Running -> Lost -> Retrying -> Running`, or
//! `Paused` once the retry budget is spent), the release-on-off, and the
//! bounded shutdown all live in
//! `openroom_client_media::camera_supervisor`; this module only chooses *which*
//! device the supervisor opens and holds the meeting's one handle to it:
//!
//! - **Real** — the machine's own camera, from the `camera-pipewire` (preferred
//!   on Linux) / `camera-v4l` / `camera-mf` backend when this build has one.
//! - **Synthetic** — a frame counter with no device, so a headless host (this
//!   WSL venue has no webcam) and the released gate exercise the same supervisor
//!   the real camera would. `OPENROOM_CAMERA=synthetic` is the manual-check switch.
//! - **Fault** — a source that fails on a schedule (`OPENROOM_CAMERA=fault:once`,
//!   `fault:always`, `fault:flap`), so the three faults the state machine exists
//!   for can be injected on the shipped binary, not only in a unit test.
//!
//! Nothing here ever pulls a device on the UI thread. A toggle is an atomic
//! store ([`Camera::set_enabled`]) and a read is an atomic load
//! ([`Camera::state`]), so a camera whose `frame()` never returns cannot stall
//! the render loop, the audio send path, or the app's exit: the pull runs on the
//! supervisor's own thread and the only thing that waits for it is a *bounded*
//! [`Camera::shutdown`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use openroom_client_media::Fps;
use openroom_client_media::camera_supervisor::{
    CameraState, CameraSupervisor, Counters, OpenDevice, Params, Shutdown,
};
use openroom_client_media::capture::Capture;
use openroom_client_media::device_select::DeviceSelection;
use openroom_client_media::frame::YuvFrame;
use openroom_client_media::synthetic_send::CounterSource;

/// The picture the camera is asked for: the grid's tile shape, so a camera frame
/// and a decoded participant frame are the same size for a Step-4 encoder.
pub const WIDTH: u32 = 640;
pub const HEIGHT: u32 = 360;

/// The rate the camera is asked to run at — the product's grid rate (ADR-0020).
const FPS: Fps = 30;

/// The synthetic counter's seed, fixed so a headless run is deterministic.
const SEED: u32 = 0x5eed;

/// How long a meeting waits for the camera worker on the way out.
///
/// Long enough for a healthy device to close (the worker wakes every poll and
/// releases it), short enough that a device stuck inside a blocking `frame()`
/// pull cannot hold the leaving thread past a blink. On timeout the pull is
/// detached and reported [`Shutdown::TimedOut`]; it is never waited on forever.
pub const SHUTDOWN_BOUND: Duration = Duration::from_millis(500);

/// Which device the meeting opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// No camera this meeting: the dock shows no control, the way a
    /// subscribe-only meeting shows no microphone. The build's default when no
    /// real backend is compiled in and no override asks for one.
    None,
    /// A frame counter with no device.
    Synthetic,
    /// The machine's own camera, from the compiled backend.
    Real,
    /// A source that fails on a schedule, for the fault-injection checks.
    Fault(Fault),
}

/// A failure schedule for [`Source::Fault`]: the three faults the supervisor's
/// state machine exists to survive, injectable without hardware that misbehaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Fail one pull (the third), then recover: a transient error.
    Once,
    /// Fail every pull: a device that never comes back.
    Always,
    /// Fail every other pull: a flapping device.
    Flap,
}

/// The source `OPENROOM_CAMERA` asks for.
///
/// Values: `off`/`none`, `synthetic`, `real`, `fault:once|always|flap`. Unset or
/// unrecognised is the product default ([`default_source`]) — a typo falls back
/// rather than silently disabling a working camera.
pub fn source_from_env() -> Source {
    source_of(std::env::var("OPENROOM_CAMERA").ok().as_deref())
}

/// Whether a chosen source can actually open a camera. `Source::None` (the
/// default when this build has no backend and no override asks for one) cannot;
/// synthetic, fault-injection and real sources all count as available.
pub(crate) fn source_available(source: Source) -> bool {
    !matches!(source, Source::None)
}

/// Whether this build currently has a camera source it can open: false when
/// `source_from_env() == Source::None`, true for a real backend, an explicit
/// synthetic/fault override, and the product's camera-enabled build.
pub(crate) fn backend_available() -> bool {
    source_available(source_from_env())
}

/// The pure half of [`source_from_env`], so the mapping is testable without the
/// process environment.
pub fn source_of(raw: Option<&str>) -> Source {
    match raw.map(str::trim) {
        Some("none" | "off") => Source::None,
        Some("synthetic") => Source::Synthetic,
        Some("real") => Source::Real,
        Some("fault:once") => Source::Fault(Fault::Once),
        Some("fault:always") => Source::Fault(Fault::Always),
        Some("fault:flap") => Source::Fault(Fault::Flap),
        _ => default_source(),
    }
}

/// The product default: the real camera when this build has a backend, and no
/// camera otherwise. A build with neither backend (the headless gate) therefore
/// opens nothing unless `OPENROOM_CAMERA` names a synthetic or fault source.
fn default_source() -> Source {
    if real_available() {
        Source::Real
    } else {
        Source::None
    }
}

/// Whether a real camera backend was compiled into this binary. This must
/// match the cfg attributes on enumerate and real_device exactly — a bare
/// feature check would claim a backend on a target the gated arms do not
/// cover (a non-x86_64 Linux build carrying camera-v4l, for instance),
/// where enumeration is empty and the factory only errors.
fn real_available() -> bool {
    cfg!(any(
        all(
            target_os = "linux",
            target_arch = "x86_64",
            feature = "camera-v4l"
        ),
        all(target_os = "windows", feature = "camera-mf")
    ))
}

/// The factory the supervisor's worker thread calls to open (or reopen) the
/// device. It runs on the worker, so the device it returns never crosses a
/// thread — see the `OpenDevice` documentation for why that is what lets the
/// real backends be opened without an `unsafe impl Send`.
pub fn open_device(source: Source) -> OpenDevice {
    match source {
        // Never reached through `Camera::start_selected` (which returns `None` for
        // `Source::None`), and an honest refusal if a caller opens it directly.
        Source::None => Box::new(|| Err("the camera is disabled for this meeting".to_string())),
        Source::Synthetic => Box::new(|| {
            Ok(Box::new(CounterSource::new(WIDTH, HEIGHT, FPS, SEED)) as Box<dyn Capture>)
        }),
        Source::Fault(fault) => {
            // One counter across every reopen, so "fail once" and "flap" mean
            // across the life of the meeting, not per device.
            let pulls = Arc::new(AtomicU64::new(0));
            Box::new(move || {
                Ok(Box::new(FaultSource::new(
                    CounterSource::new(WIDTH, HEIGHT, FPS, SEED),
                    fault,
                    Arc::clone(&pulls),
                )) as Box<dyn Capture>)
            })
        }
        // A direct caller gets a real camera on the OS default, but it is not
        // switchable: the pick a switch stores into lives with [`Camera::start_selected`],
        // the entry point that keeps a handle to it. [`Camera::switch`] then
        // reports `false`, surfaced as a notice — never a silent no-op.
        Source::Real => real_device(Arc::new(Mutex::new(DeviceSelection::Default))),
    }
}

/// The machine's cameras as `(id, label, is_default)`, for the device picker.
///
/// Empty when no camera backend was compiled into this binary. The id is stable
/// across a replug — Media Foundation's symbolic link on Windows, the
/// `/dev/videoN` path on Linux — so a switch and a recovery bind the same
/// physical camera.
#[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "camera-v4l"))]
pub fn enumerate() -> Vec<(String, String, bool)> {
    openroom_client_media::camera_backend::enumerate()
}

#[cfg(all(target_os = "windows", feature = "camera-mf"))]
pub fn enumerate() -> Vec<(String, String, bool)> {
    openroom_client_media::camera_mf::enumerate()
}

#[cfg(not(any(
    all(target_os = "linux", target_arch = "x86_64", feature = "camera-v4l"),
    all(target_os = "windows", feature = "camera-mf")
)))]
pub fn enumerate() -> Vec<(String, String, bool)> {
    Vec::new()
}

/// The real-camera factory. It reads the shared `target` on every open, so a
/// switch changes which device the *next* open binds without rebuilding the
/// supervisor: [`Camera::switch`] stores the pick and asks the worker to reopen.
///
/// A specific pick that has gone away falls back to the default device rather
/// than failing the reopen, so an unplug recovers on the default and a replug
/// with the same id binds that camera again.
#[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "camera-v4l"))]
fn real_device(target: Arc<Mutex<DeviceSelection>>) -> OpenDevice {
    // The backend policy (PipeWire preferred, V4L2 fallback) and the specific-id
    // fallback both live in `camera_backend`, so the desktop carries no OS-side
    // choice here.
    Box::new(move || {
        let sel = target.lock().map(|t| t.clone()).unwrap_or_default();
        openroom_client_media::camera_backend::open_selected(&sel, WIDTH, HEIGHT)
    })
}

#[cfg(all(target_os = "windows", feature = "camera-mf"))]
fn real_device(target: Arc<Mutex<DeviceSelection>>) -> OpenDevice {
    use openroom_client_media::camera_mf::MfCamera;
    Box::new(move || {
        let sel = target.lock().map(|t| t.clone()).unwrap_or_default();
        match sel.id() {
            Some(id) => match MfCamera::open_selected(id, WIDTH, HEIGHT) {
                Ok(c) => Ok(Box::new(c) as Box<dyn Capture>),
                Err(e) => {
                    tracing::warn!(
                        device = %id,
                        error = %e,
                        "the selected camera failed to open; falling back to the first device"
                    );
                    match MfCamera::first(WIDTH, HEIGHT) {
                        Ok(c) => Ok(Box::new(c) as Box<dyn Capture>),
                        Err(_) => Err(format!("media foundation camera: {e}")),
                    }
                }
            },
            None => match MfCamera::first(WIDTH, HEIGHT) {
                Ok(c) => Ok(Box::new(c) as Box<dyn Capture>),
                Err(e) => Err(format!("media foundation camera: {e}")),
            },
        }
    })
}

#[cfg(not(any(
    all(target_os = "linux", target_arch = "x86_64", feature = "camera-v4l"),
    all(target_os = "windows", feature = "camera-mf")
)))]
fn real_device(_target: Arc<Mutex<DeviceSelection>>) -> OpenDevice {
    Box::new(|| Err("no camera backend in this build".to_string()))
}

/// A counter source that plays a [`Fault`] schedule: it marks itself shut and
/// returns no frame on a failing pull, exactly as the real adapters do on an
/// error, so the supervisor sees the same "device closed" it would from hardware.
struct FaultSource {
    inner: CounterSource,
    fault: Fault,
    /// Shared across every reopen, so the schedule outlives a single device.
    pulls: Arc<AtomicU64>,
    open: bool,
}

impl FaultSource {
    fn new(inner: CounterSource, fault: Fault, pulls: Arc<AtomicU64>) -> Self {
        Self {
            inner,
            fault,
            pulls,
            open: true,
        }
    }

    fn should_fail(&self) -> bool {
        let n = self.pulls.fetch_add(1, Ordering::Relaxed);
        match self.fault {
            Fault::Once => n == 2,
            Fault::Always => true,
            Fault::Flap => n % 2 == 1,
        }
    }
}

impl Capture for FaultSource {
    fn frame(&mut self, now: Duration) -> Option<YuvFrame> {
        if self.should_fail() {
            self.open = false;
            return None;
        }
        self.inner.frame(now)
    }

    fn dimensions(&self) -> (u32, u32) {
        self.inner.dimensions()
    }

    fn is_open(&self) -> bool {
        self.open
    }
}

/// The meeting's camera: the supervisor, plus the last state this side saw so
/// the media loop can emit only transitions rather than a line per tick.
pub struct Camera {
    supervisor: CameraSupervisor,
    last: CameraState,
    /// The real camera's current pick, shared with the worker's `OpenDevice`
    /// closure. `None` for a synthetic, fault or backend-less camera: there is
    /// nothing to retarget, and [`switch`](Self::switch) reports that.
    target: Option<Arc<Mutex<DeviceSelection>>>,
}

impl Camera {
    /// Start the camera for `source`, held per `enabled`, on the pick `sel`
    /// names — the pre-join lobby's entry, so a camera chosen there is the
    /// device the supervisor opens on its first pull rather than a default it
    /// then switches away from.
    ///
    /// `None` for [`Source::None`]: a meeting with no camera has no supervisor to
    /// keep, the same shape as a subscribe-only meeting's absent microphone. The
    /// `enabled` flag is set *before* the worker starts, so a camera that begins
    /// off never opens the device even for one pull.
    pub fn start_selected(source: Source, enabled: bool, sel: &DeviceSelection) -> Option<Self> {
        match source {
            Source::None => None,
            Source::Real => {
                if real_available() {
                    let target = Arc::new(Mutex::new(sel.clone()));
                    Some(Self::build(
                        real_device(Arc::clone(&target)),
                        Params::default(),
                        enabled,
                        Some(target),
                    ))
                } else {
                    // No backend compiled for this target: build the camera
                    // with no pick target, so switch reports false instead
                    // of pretending a retarget landed on the stub factory
                    // that only errors.
                    Some(Self::with_factory(
                        real_device(Arc::new(Mutex::new(sel.clone()))),
                        Params::default(),
                        enabled,
                    ))
                }
            }
            other => Some(Self::with_factory(
                open_device(other),
                Params::default(),
                enabled,
            )),
        }
    }

    /// Start with an explicit factory and timing.
    ///
    /// The fault-injection tests build the supervisor through this, so they
    /// exercise the same [`Camera`] the meeting does rather than the supervisor
    /// directly — the wiring inside `openroom-desktop` is what is under test. A
    /// camera built this way carries no pick target, so [`switch`](Self::switch)
    /// reports `false`; [`start_selected`](Self::start_selected) is the entry
    /// that keeps it.
    pub fn with_factory(open: OpenDevice, params: Params, enabled: bool) -> Self {
        Self::build(open, params, enabled, None)
    }

    fn build(
        open: OpenDevice,
        params: Params,
        enabled: bool,
        target: Option<Arc<Mutex<DeviceSelection>>>,
    ) -> Self {
        Self {
            supervisor: CameraSupervisor::with_params_and_state(open, params, enabled),
            last: if enabled {
                CameraState::Opening
            } else {
                CameraState::Off
            },
            target,
        }
    }

    /// Switch to another camera by its stable id, or back to the system default.
    ///
    /// Returns `false` when this camera is not a real, switchable device — a
    /// synthetic or fault source, or a build with no backend — so the caller can
    /// say so rather than pretend. On a real camera the pick is stored and the
    /// supervisor is asked to drop the current device and reopen on it; the swap
    /// is asynchronous, so read [`state`](Self::state) to see it land.
    pub fn switch(&self, sel: &DeviceSelection) -> bool {
        let Some(target) = &self.target else {
            return false;
        };
        // A poisoned lock means another thread panicked holding the pick, so
        // which device a reopen would bind is unknowable: report the switch as
        // not taken rather than store into it and pretend it landed.
        match target.lock() {
            Ok(mut t) => *t = sel.clone(),
            Err(_) => return false,
        }
        self.supervisor.request_reopen();
        true
    }

    /// Build a switchable camera around an explicit factory and target, for the
    /// switch tests. The factory must read `target`, as [`real_device`] does.
    #[cfg(test)]
    pub fn with_switchable_factory(
        open: OpenDevice,
        params: Params,
        enabled: bool,
        target: Arc<Mutex<DeviceSelection>>,
    ) -> Self {
        Self::build(open, params, enabled, Some(target))
    }

    /// Turn the camera on or off. Off releases the device (the fd/handle closes
    /// and the light goes out); on opens a fresh one. Asynchronous: read
    /// [`state`](Self::state) to see it land.
    pub fn set_enabled(&self, on: bool) {
        self.supervisor.set_enabled(on);
    }

    /// Whether the camera is currently asked to be on.
    pub fn is_enabled(&self) -> bool {
        self.supervisor.is_enabled()
    }

    /// Where the camera is now, for the dock and the log.
    pub fn state(&self) -> CameraState {
        self.supervisor.state()
    }

    /// The lifecycle counters, for the log line.
    pub fn counters(&self) -> Counters {
        self.supervisor.counters()
    }

    /// The reason from the most recent camera failure — an open that failed or a
    /// device that was lost — or `None` while healthy. The media loop logs it
    /// beside a state change, so a camera that stays down carries its reason
    /// rather than only a state.
    pub fn last_error(&self) -> Option<String> {
        self.supervisor.last_error()
    }

    /// A read-only handle to this camera's frames, for the video encoder's own
    /// thread. It never stops or joins the supervisor; this side keeps that
    /// responsibility.
    pub fn reader(&self) -> openroom_client_media::camera_supervisor::FrameReader {
        self.supervisor.reader()
    }

    /// The state, if and only if it changed since the previous call.
    pub fn take_state_change(&mut self) -> Option<CameraState> {
        let now = self.supervisor.state();
        if now == self.last {
            None
        } else {
            self.last = now;
            Some(now)
        }
    }

    /// Stop the worker, closing the device, waiting at most `timeout`. The
    /// meeting uses [`SHUTDOWN_BOUND`]; the outcome is logged so a device that
    /// could not be closed in time is visible rather than assumed.
    pub fn shutdown(&mut self, timeout: Duration) -> Shutdown {
        self.supervisor.shutdown_timeout(timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Condvar, Mutex, mpsc};
    use std::thread;

    /// Millisecond timing, so a three-attempt backoff takes milliseconds in a
    /// test rather than seconds.
    fn fast() -> Params {
        Params {
            poll: Duration::from_millis(1),
            backoff_base: Duration::from_millis(5),
            backoff_max: Duration::from_millis(20),
            max_attempts: 5,
            shutdown_timeout: Duration::from_millis(200),
        }
    }

    /// Spin until `f` is true or `limit` elapses; return whether it became true.
    fn wait_until(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + limit;
        while std::time::Instant::now() < deadline {
            if f() {
                return true;
            }
            thread::sleep(Duration::from_millis(1));
        }
        f()
    }

    #[test]
    fn the_env_selects_the_source_and_a_typo_falls_back_to_the_default() {
        assert_eq!(source_of(Some("synthetic")), Source::Synthetic);
        assert_eq!(source_of(Some("off")), Source::None);
        assert_eq!(source_of(Some("none")), Source::None);
        assert_eq!(source_of(Some("fault:once")), Source::Fault(Fault::Once));
        assert_eq!(
            source_of(Some("fault:always")),
            Source::Fault(Fault::Always)
        );
        assert_eq!(source_of(Some("fault:flap")), Source::Fault(Fault::Flap));
        // Whitespace is trimmed; anything else (including a typo) is the default.
        assert_eq!(source_of(Some("  synthetic  ")), Source::Synthetic);
        assert_eq!(source_of(Some("nonsense")), default_source());
        assert_eq!(source_of(Some("")), default_source());
        assert_eq!(source_of(None), default_source());
    }

    #[test]
    fn only_source_none_is_unavailable_and_the_helper_follows_the_env_resolution() {
        assert!(!source_available(Source::None));
        assert!(source_available(Source::Synthetic));
        assert!(source_available(Source::Real));
        assert!(source_available(Source::Fault(Fault::Once)));
        assert_eq!(backend_available(), source_available(source_from_env()));
    }

    #[test]
    fn a_real_source_is_switchable_exactly_when_a_backend_is_compiled() {
        // switch returning true promises a retarget the next open will
        // honour. On a build with no backend for this target the factory is
        // a stub that only errors, so the promise must not be made.
        use openroom_client_media::device_select::DeviceId;
        if let Some(mut cam) = Camera::start_selected(Source::Real, true, &DeviceSelection::Default)
        {
            let sel = DeviceSelection::Specific(DeviceId::new("cam-x"));
            assert_eq!(
                cam.switch(&sel),
                real_available(),
                "switchability must match the compiled backend"
            );
            let _ = cam.shutdown(SHUTDOWN_BOUND);
        } else {
            assert!(
                !real_available(),
                "start_selected(Real) returned None although a backend is compiled"
            );
        }
    }

    #[test]
    fn no_source_off_build_means_no_camera_supervisor() {
        // `Source::None` is "no camera", not "a camera that never opens": no
        // thread, no handle, and a `None` the meeting reads as "show no control".
        assert!(Camera::start_selected(Source::None, true, &DeviceSelection::Default).is_none());
    }

    #[test]
    fn camera_off_releases_the_device_and_on_opens_a_fresh_one() {
        // F7, through the app's own `Camera`: off drops the capture object (the
        // fd/handle closes on real hardware), and on reopens a fresh device.
        let mut cam = Camera::with_factory(open_device(Source::Synthetic), fast(), true);
        assert!(
            wait_until(Duration::from_millis(500), || cam.state()
                == CameraState::Running),
            "never reached Running: {:?}",
            cam.state()
        );
        let opens = cam.counters().opens;

        cam.set_enabled(false);
        assert!(
            wait_until(Duration::from_millis(500), || {
                cam.state() == CameraState::Off && cam.counters().drops >= 1
            }),
            "camera-off did not release the device: {:?} {:?}",
            cam.state(),
            cam.counters()
        );

        cam.set_enabled(true);
        assert!(
            wait_until(Duration::from_millis(500), || {
                cam.state() == CameraState::Running && cam.counters().opens > opens
            }),
            "camera-on did not reopen: {:?} {:?}",
            cam.state(),
            cam.counters()
        );
        assert_eq!(cam.shutdown(SHUTDOWN_BOUND), Shutdown::Closed);
    }

    #[test]
    fn a_camera_switch_reopens_the_device_the_pick_names() {
        // `switch` must change which device the *next* open binds, not only
        // record the pick: the supervisor reopens through the same factory,
        // which reads the shared target. The factory here has the real one's
        // shape — a closure over the shared `DeviceSelection` that opens the
        // picked camera and records what it bound.
        use openroom_client_media::device_select::DeviceId;

        let opened: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let target = Arc::new(Mutex::new(DeviceSelection::Default));
        let factory: OpenDevice = {
            let opened = Arc::clone(&opened);
            let target = Arc::clone(&target);
            let mut inner = open_device(Source::Synthetic);
            Box::new(move || {
                let sel = target.lock().map(|t| t.clone()).unwrap_or_default();
                opened
                    .lock()
                    .expect("opened")
                    .push(sel.id().map(str::to_string));
                inner()
            })
        };
        let cam = Camera::with_switchable_factory(factory, fast(), true, Arc::clone(&target));

        assert!(
            wait_until(Duration::from_millis(500), || cam.state()
                == CameraState::Running),
            "never reached Running: {:?}",
            cam.state()
        );
        // The first open followed the default, so it named no id.
        assert_eq!(
            opened.lock().expect("opened").last().cloned(),
            Some(None),
            "the first open did not follow the default"
        );

        let sel = DeviceSelection::Specific(DeviceId::new("cam-2"));
        assert!(cam.switch(&sel), "a switchable camera refused a switch");
        assert_eq!(*target.lock().expect("target"), sel);

        assert!(
            wait_until(Duration::from_millis(500), || {
                opened.lock().expect("opened").last().cloned() == Some(Some("cam-2".to_string()))
            }),
            "the switch did not reopen on the picked device: {:?}",
            opened.lock().expect("opened")
        );
    }

    #[test]
    fn a_source_that_is_not_a_real_device_refuses_a_switch() {
        // A synthetic or fault camera has nothing to retarget; `switch` reports
        // that rather than pretend a device changed.
        use openroom_client_media::device_select::DeviceId;
        let cam = Camera::with_factory(open_device(Source::Synthetic), fast(), true);
        let sel = DeviceSelection::Specific(DeviceId::new("cam-2"));
        assert!(!cam.switch(&sel), "a non-real camera accepted a switch");
    }

    /// A source whose `frame()` blocks until the test releases it — the "hung
    /// read" a stalled device produces.
    struct BlockingSource {
        gate: Arc<(Mutex<bool>, Condvar)>,
        entered: mpsc::Sender<()>,
        open: bool,
    }

    impl Capture for BlockingSource {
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
            (WIDTH, HEIGHT)
        }

        fn is_open(&self) -> bool {
            self.open
        }
    }

    #[test]
    fn a_hung_pull_shuts_down_within_the_bound_and_says_so() {
        // F8: a device stuck in `frame()` must not hold shutdown past the bound.
        // The pull is detached and the outcome is `TimedOut`, not a frozen call.
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (entered_tx, entered_rx) = mpsc::channel();
        let limit = Duration::from_millis(50);
        let factory: OpenDevice = {
            let gate = Arc::clone(&gate);
            Box::new(move || {
                Ok(Box::new(BlockingSource {
                    gate: Arc::clone(&gate),
                    entered: entered_tx.clone(),
                    open: true,
                }) as Box<dyn Capture>)
            })
        };
        let mut cam = Camera::with_factory(factory, fast(), true);
        entered_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("the worker never entered the blocking pull");

        let t0 = std::time::Instant::now();
        let outcome = cam.shutdown(limit);
        let elapsed = t0.elapsed();
        assert!(
            matches!(outcome, Shutdown::TimedOut { still_open: true }),
            "expected a reported timeout, got {outcome:?}"
        );
        assert!(
            elapsed < Duration::from_millis(400),
            "shutdown blocked for {elapsed:?}"
        );

        // Release the pull: the worker observes the stop flag and closes.
        *gate.0.lock().expect("gate") = true;
        gate.1.notify_all();
    }

    #[test]
    fn a_transient_error_is_recovered_from() {
        // F9, fault 1: a single error must not end the camera.
        let mut cam = Camera::with_factory(open_device(Source::Fault(Fault::Once)), fast(), true);
        assert!(
            wait_until(Duration::from_millis(1000), || cam.state()
                == CameraState::Running
                && cam.counters().lost >= 1),
            "never recovered: {:?} {:?}",
            cam.state(),
            cam.counters()
        );
        assert_eq!(cam.shutdown(SHUTDOWN_BOUND), Shutdown::Closed);
    }

    #[test]
    fn a_persistent_failure_backs_off_without_spinning() {
        // F9, fault 2: a dead device retries on a bounded backoff, never in a
        // tight loop, and never falsely reports Running.
        let mut cam = Camera::with_factory(
            open_device(Source::Fault(Fault::Always)),
            Params {
                backoff_base: Duration::from_millis(10),
                backoff_max: Duration::from_millis(40),
                ..fast()
            },
            true,
        );
        let t0 = std::time::Instant::now();
        let mut ever_running = false;
        while t0.elapsed() < Duration::from_millis(400) {
            if cam.state() == CameraState::Running {
                ever_running = true;
            }
            thread::sleep(Duration::from_millis(1));
        }
        let c = cam.counters();
        assert!(!ever_running, "a dead device reported Running");
        assert!(c.lost >= 1, "no loss recorded: {c:?}");
        assert!(c.retries <= 40, "backoff not bounding retries: {c:?}");
        // The reason a camera stays down must reach the app, not just a state:
        // the media loop logs `last_error()` beside a state change.
        assert!(
            cam.last_error().is_some(),
            "a dead device surfaced no reason: {c:?}"
        );
        assert_eq!(cam.shutdown(SHUTDOWN_BOUND), Shutdown::Closed);
    }

    #[test]
    fn a_flapping_device_is_reported_and_recovers() {
        // F9, fault 3: an intermittent device is visible as a loss and returns.
        let mut cam = Camera::with_factory(open_device(Source::Fault(Fault::Flap)), fast(), true);
        assert!(
            wait_until(Duration::from_millis(1500), || cam.counters().lost >= 2),
            "flapping not reported: {:?}",
            cam.counters()
        );
        assert!(
            wait_until(Duration::from_millis(1500), || cam.state()
                == CameraState::Running),
            "never returned to Running: {:?}",
            cam.state()
        );
        assert_eq!(cam.shutdown(SHUTDOWN_BOUND), Shutdown::Closed);
    }

    #[test]
    fn a_transition_is_reported_once_not_every_tick() {
        // The media loop calls this every pass; only a change may emit an event
        // and a log line, or a running camera would log sixty times a second.
        let mut cam = Camera::with_factory(open_device(Source::Synthetic), fast(), true);
        assert!(wait_until(Duration::from_millis(500), || cam.state()
            == CameraState::Running));
        // Drain to the stable state.
        while cam.take_state_change().is_some() {}
        assert_eq!(
            cam.take_state_change(),
            None,
            "Running reported as a change"
        );

        cam.set_enabled(false);
        assert!(wait_until(Duration::from_millis(500), || cam.state()
            == CameraState::Off));
        let first = cam.take_state_change();
        assert_eq!(first, Some(CameraState::Off));
        assert_eq!(cam.take_state_change(), None, "Off reported twice");
        assert_eq!(cam.shutdown(SHUTDOWN_BOUND), Shutdown::Closed);
    }
}
