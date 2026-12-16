//! The camera supervisor: a camera on its own thread, with a state machine and
//! a bounded shutdown.
//!
//! [`Capture`](crate::capture::Capture) is a *pull* seam: whoever calls it
//! takes as long as the device takes to answer. The real backends are quick —
//! v4l2 polls non-blocking and the Media Foundation adapter requests samples
//! asynchronously, so a stalled camera leaves the slot empty instead of hanging
//! the call — but the trait cannot *promise* that, and a bad source can still
//! block. The meeting's UI thread, its encoder and its shutdown must not be the
//! ones to find that out, so nothing above this module pulls a device directly:
//! it asks the supervisor for the latest frame and the current state.
//!
//! Three problems this module exists to solve, each with a test that injects the
//! fault rather than waiting for a real camera to misbehave:
//!
//! - **Camera off must release the device, not just stop frames.** Turning the
//!   camera off *drops* the capture object — the fd/handle closes and, on real
//!   hardware, the camera light goes out — and turning it on opens a fresh one.
//!   [`Switchable`](crate::capture::Switchable) only pauses a stream, which
//!   leaves the device open and the light on, so the supervisor does not use it.
//! - **A hung pull must not freeze the application.** The pull runs on this
//!   module's own thread, and [`CameraSupervisor::shutdown`] bounds how long it
//!   waits for that thread: a stuck source becomes a reported timeout, never a
//!   frozen UI, encoder or exit.
//! - **A device that errors is not lost for the meeting.** The state machine runs
//!   `Running -> Lost -> Retrying -> Running` with a bounded backoff, so a camera
//!   that drops out can return by itself, and the UI has a state to show while it
//!   is gone. A device that stays gone past `Params::max_attempts` parks in
//!   `Paused` with no further opens until a manual on resets the budget, so a
//!   camera another process holds cannot become an endless reopen storm.
//!
//! # The limit, stated
//!
//! A source whose `frame()` never returns cannot be *closed* by another thread
//! through this trait: `frame` takes `&mut self`, so while the pull is in flight
//! no other thread can reach the object at all. The supervisor therefore bounds
//! *its own* wait and reports [`Shutdown::TimedOut`]; the worker drops the device
//! the moment the blocking call returns. Real device code stays thin: the Media
//! Foundation adapter's asynchronous `ReadSample` never blocks a pull, so this
//! bound is a safety net for a bad source rather than the path a real camera
//! takes.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::capture::Capture;
use crate::frame::YuvFrame;

/// A factory that opens a camera, called on the supervisor's own thread.
///
/// It is a `FnMut` because a real open may need to advance a device cursor or
/// reuse a scratch buffer. The closure itself is `Send` — it is built on the
/// caller's thread and moved to the worker — but the device it returns is not
/// required to be: `run` calls the closure *on* the worker thread and keeps the
/// box in a local, so the device is created on and never leaves the thread that
/// pulls it. That is what lets the real backends (whose v4l2 mapping and Media
/// Foundation reader are `!Send` on purpose) be opened here without an
/// `unsafe impl Send`. `Err` is a *String* rather than a typed error because the
/// two backends' error types differ (`CameraError` on Linux, a
/// `windows::core::Error` on Windows) and the supervisor only needs to know that
/// the open failed and to try again later.
pub type OpenDevice = Box<dyn FnMut() -> Result<Box<dyn Capture>, String> + Send + 'static>;

/// Where the camera is, as the UI shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CameraState {
    /// Off by the user's choice; no device is held.
    Off,
    /// Bringing a device up (or the first pull still pending).
    Opening,
    /// Frames are flowing.
    Running,
    /// The device errored and has been closed; a retry is due.
    Lost,
    /// Backing off before the next open attempt.
    Retrying,
    /// Consecutive failures hit the budget: the device stays closed until a
    /// manual on. Without this a camera another process holds reopened forever
    /// and `lost`/`retries` climbed without bound (a live run showed
    /// `lost 90 · retries 90`).
    Paused,
    /// The supervisor has been shut down.
    Stopped,
}

impl CameraState {
    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Off,
            1 => Self::Opening,
            2 => Self::Running,
            3 => Self::Lost,
            4 => Self::Retrying,
            5 => Self::Paused,
            _ => Self::Stopped,
        }
    }

    /// A short label for a status line, in the product's voice.
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "camera off",
            Self::Opening => "starting camera",
            Self::Running => "camera on",
            Self::Lost => "camera lost",
            Self::Retrying => "camera lost — retrying",
            Self::Paused => "camera unavailable — retry",
            Self::Stopped => "camera stopped",
        }
    }
}

/// How often the worker wakes, how far it backs off, and how long shutdown may
/// wait. The defaults are the product's; tests use millisecond values so a
/// three-attempt backoff takes milliseconds, not seconds.
#[derive(Clone, Copy, Debug)]
pub struct Params {
    /// The worker's sleep between pulls. Small enough that a 30 fps source is
    /// polled in time, large enough not to spin.
    pub poll: Duration,
    /// The first retry delay after a loss; doubles up to `backoff_max`.
    pub backoff_base: Duration,
    /// The largest retry delay. The "bounded" in bounded backoff.
    pub backoff_max: Duration,
    /// Consecutive failed attempts (an open that failed, or a device that was
    /// lost) before the worker parks in [`CameraState::Paused`]. A frame that
    /// flows, or a manual on, starts the budget over.
    pub max_attempts: u32,
    /// How long [`CameraSupervisor::shutdown`] waits for the worker by default.
    pub shutdown_timeout: Duration,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            poll: Duration::from_millis(5),
            backoff_base: Duration::from_millis(250),
            backoff_max: Duration::from_secs(8),
            max_attempts: 5,
            shutdown_timeout: Duration::from_secs(2),
        }
    }
}

/// Counters the UI and the tests read. Cheap atomics, no locking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Devices opened successfully.
    pub opens: u64,
    /// Devices dropped (closed). With `opens`, proves the device was released.
    pub drops: u64,
    /// Times the device errored and was closed to retry.
    pub lost: u64,
    /// Retry attempts entered (each after a loss or a failed open).
    pub retries: u64,
    /// Frames published to readers.
    pub frames: u64,
}

/// The outcome of a shutdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shutdown {
    /// The worker stopped and the device was closed within the timeout.
    Closed,
    /// The worker was still inside a call when the timeout expired. It has been
    /// detached (the caller is not blocked), and `still_open` says whether a
    /// device was still held at that moment.
    TimedOut { still_open: bool },
}

/// The reason recorded when a device closes itself: a lost camera has no typed
/// error to hand back, only the fact that it stopped producing frames.
const LOST_REASON: &str = "the camera stopped producing frames";

struct Shared {
    stop: AtomicBool,
    enabled: AtomicBool,
    state: AtomicU8,
    generation: AtomicU64,
    opens: AtomicU64,
    drops: AtomicU64,
    lost: AtomicU64,
    retries: AtomicU64,
    frames: AtomicU64,
    /// Set by a manual on: the worker starts the backoff over so the next
    /// attempt is not held behind the delays a run of failures grew. The worker
    /// owns the backoff value, so the request is passed to it this way.
    reset_backoff: AtomicBool,
    /// Set by [`CameraSupervisor::request_reopen`]: the worker drops the device
    /// it holds and opens a fresh one on the next iteration. This is how a caller
    /// retargets the worker to a new device (a picker change) without tearing the
    /// supervisor down and starting another — the frames, state and counters stay
    /// on the one thread the UI already watches.
    device_change: AtomicBool,
    /// The sentence from the most recent failure — a failed open or a device
    /// that was lost — for the desktop's log. Cleared once a frame flows again.
    last_error: Mutex<Option<String>>,
    frame: Mutex<Option<Arc<YuvFrame>>>,
    finished: Mutex<bool>,
    finished_cv: Condvar,
    /// Sleep/wake for the worker: `sleep_sliced` waits on this condvar and
    /// wakes immediately when stop/enabled/reset_backoff/device_change are
    /// mutated by another thread (see notify_wake). A separate condvar from
    /// finished_cv so a backoff wake never disturbs shutdown waiting.
    wake: Mutex<()>,
    wake_cv: Condvar,
    /// Bumped by every notify_wake: lets a sleeper tell a fresh mutation
    /// from the level of the flags (enabled=true is the normal level, not a
    /// wake request, and checking levels alone would busy-spin in Off).
    wake_gen: AtomicU64,
    params: Params,
}

impl Shared {
    fn new(params: Params) -> Self {
        Self {
            stop: AtomicBool::new(false),
            // A camera supervisor starts enabled: the pre-join screen builds one
            // and then asks for a preview.
            enabled: AtomicBool::new(true),
            state: AtomicU8::new(CameraState::Opening as u8),
            generation: AtomicU64::new(0),
            opens: AtomicU64::new(0),
            drops: AtomicU64::new(0),
            lost: AtomicU64::new(0),
            retries: AtomicU64::new(0),
            frames: AtomicU64::new(0),
            reset_backoff: AtomicBool::new(false),
            device_change: AtomicBool::new(false),
            last_error: Mutex::new(None),
            frame: Mutex::new(None),
            finished: Mutex::new(false),
            finished_cv: Condvar::new(),
            wake: Mutex::new(()),
            wake_cv: Condvar::new(),
            wake_gen: AtomicU64::new(0),
            params,
        }
    }

    fn state(&self) -> CameraState {
        CameraState::from_u8(self.state.load(Ordering::Acquire))
    }

    fn clear_frame(&self) {
        *self.frame.lock().expect("frame mutex") = None;
    }

    fn set_state(&self, s: CameraState) {
        // A retained frame must not outlive the states that mean "no usable
        // picture": clear it before publishing Off/Lost/Paused, so a reader
        // that sees one of those states never also sees the stale frame.
        if matches!(
            s,
            CameraState::Off | CameraState::Lost | CameraState::Paused
        ) {
            self.clear_frame();
        }
        self.state.store(s as u8, Ordering::Release);
    }

    /// Snapshot of the four flags a backoff/poll sleep cares about.
    fn wake_snapshot(&self) -> [bool; 4] {
        [
            self.stop.load(Ordering::Acquire),
            self.enabled.load(Ordering::Acquire),
            self.reset_backoff.load(Ordering::Acquire),
            self.device_change.load(Ordering::Acquire),
        ]
    }

    /// True when any of the four flags changed (or a wake was notified)
    /// since the snapshot/generation a sleep started from. Comparing
    /// against the baseline taken at sleep entry is what makes this an
    /// edge test: enabled=true is the steady level while running and
    /// paused, enabled=false is the steady level while off, and neither
    /// may wake a sleep by itself or the poll sleeps would busy-spin.
    fn wake_requested(&self, baseline: [bool; 4], generation: u64) -> bool {
        self.wake_gen.load(Ordering::Acquire) != generation || self.wake_snapshot() != baseline
    }

    /// A stop, or a one-shot flag (reset_backoff/device_change) the worker
    /// loop-top has not consumed yet, is already pending. Checked at
    /// sleep entry and again under the wake lock in sleep_sliced, so a
    /// request that landed while the worker was busy elsewhere (e.g.
    /// inside open(), before any baseline snapshot) still returns the
    /// sleep at once instead of being folded into that baseline and
    /// sleeping a full backoff. `enabled` is deliberately not in this
    /// set: it is a level, and the Off branch sleeps with it steady-low.
    fn pending_wake_request(&self) -> bool {
        self.stop.load(Ordering::Acquire)
            || self.reset_backoff.load(Ordering::Acquire)
            || self.device_change.load(Ordering::Acquire)
    }

    /// Wake a worker sleeping in sleep_sliced. Callers store their atomic
    /// FIRST, then call this: the store bumps the generation, then the wake
    /// mutex is taken and notified. Exactly what this guarantees:
    /// - a mutation that lands WHILE the worker sleeps wakes it promptly
    ///   (the snapshot/generation change is seen on recheck); and
    /// - a stop/reset_backoff/device_change already pending when a
    ///   sleep is entered (pending_wake_request, rechecked under the
    ///   wake lock) makes that sleep return at once, for the loop-top
    ///   to consume.
    ///
    /// NOT guaranteed: an enabled-only change (a level, not a one-shot)
    /// landing before a sleep's baseline snapshot is folded into that
    /// baseline, so that sleep runs to its deadline/next wake and the
    /// change is observed at the next loop top -- at most one poll
    /// interval for poll sleeps, up to the remaining backoff for a
    /// backoff sleep entered afterwards. set_enabled(true) is exempt in
    /// practice: it also sets the one-shot reset_backoff.
    fn notify_wake(&self) {
        self.wake_gen.fetch_add(1, Ordering::AcqRel);
        let _guard = self.wake.lock().unwrap_or_else(|e| e.into_inner());
        self.wake_cv.notify_all();
    }

    fn counters(&self) -> Counters {
        Counters {
            opens: self.opens.load(Ordering::Relaxed),
            drops: self.drops.load(Ordering::Relaxed),
            lost: self.lost.load(Ordering::Relaxed),
            retries: self.retries.load(Ordering::Relaxed),
            frames: self.frames.load(Ordering::Relaxed),
        }
    }

    fn is_finished(&self) -> bool {
        *self.finished.lock().expect("finished mutex")
    }

    /// The reason from the last failure, or `None` while the camera is healthy.
    fn last_error(&self) -> Option<String> {
        self.last_error.lock().expect("last_error mutex").clone()
    }

    fn set_last_error(&self, message: String) {
        *self.last_error.lock().expect("last_error mutex") = Some(message);
    }

    fn clear_last_error(&self) {
        *self.last_error.lock().expect("last_error mutex") = None;
    }

    /// Sleep for `total` on the wake condvar. Returns early when a flag
    /// mutates during the sleep, or at once when stop/reset_backoff/
    /// device_change is already pending at entry (see notify_wake for
    /// the exact guarantee, including the enabled-level exception).
    /// Elapsed time is accounted against a deadline, so spurious wakeups
    /// (or a notify that changed nothing) do not shorten the total sleep.
    fn sleep_sliced(&self, total: Duration) {
        if total.is_zero() {
            thread::yield_now();
            return;
        }
        // Pending one-shot/stop at entry (e.g. requested during open(),
        // before this snapshot): return now and let the loop-top consume
        // it, rather than folding it into the baseline and sleeping the
        // full duration. The under-lock recheck below closes the window
        // between this load and the snapshot: a store-then-notify
        // producer either lands before that recheck (seen there) or
        // blocks on the wake lock until this thread is actually waiting
        // (and its notify then wakes it).
        if self.pending_wake_request() {
            return;
        }
        let baseline = self.wake_snapshot();
        let generation = self.wake_gen.load(Ordering::Acquire);
        if self.wake_requested(baseline, generation) {
            return;
        }
        let deadline = Instant::now() + total;
        let mut guard = self.wake.lock().unwrap_or_else(|e| e.into_inner());
        while !self.wake_requested(baseline, generation) && !self.pending_wake_request() {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (next, _) = self
                .wake_cv
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
    }
}

/// One camera, owned by one thread, with a state the UI can draw.
pub struct CameraSupervisor {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl CameraSupervisor {
    /// Start a supervisor with the product's parameters.
    pub fn start(open: OpenDevice) -> Self {
        Self::with_params(open, Params::default())
    }

    /// Start a supervisor with explicit timing, for tests and tuning. It starts
    /// enabled; [`with_params_and_state`](Self::with_params_and_state) is the
    /// form for a caller that wants the device held from the first pull.
    pub fn with_params(open: OpenDevice, params: Params) -> Self {
        Self::with_params_and_state(open, params, true)
    }

    /// Start a supervisor with explicit timing and an explicit initial on/off
    /// state.
    ///
    /// The flag is set *before* the worker is spawned, so an off meeting never
    /// opens the device even for one pull — the difference between a camera that
    /// is off and a camera that blinks on and back off on the way in.
    pub fn with_params_and_state(open: OpenDevice, params: Params, enabled: bool) -> Self {
        let shared = Arc::new(Shared::new(params));
        shared.enabled.store(enabled, Ordering::Release);
        shared.notify_wake();
        if !enabled {
            // With no device yet and the worker about to start, the honest state
            // is already Off rather than the `Opening` a fresh `Shared` holds.
            shared.set_state(CameraState::Off);
        }
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("camera".into())
            .spawn(move || run(worker_shared, open))
            .expect("spawning the camera thread");
        Self {
            shared,
            worker: Some(worker),
        }
    }

    /// The current state, for a status line.
    pub fn state(&self) -> CameraState {
        self.shared.state()
    }

    /// Turn the camera on or off.
    ///
    /// Off *releases* the device: the worker drops the capture object, which
    /// closes the fd/handle and puts the camera light out. On opens a fresh
    /// device. The change is asynchronous; read [`state`](Self::state) to see it
    /// land.
    pub fn set_enabled(&self, on: bool) {
        self.shared.enabled.store(on, Ordering::Release);
        if on {
            // A manual on is fresh intent: ask the worker to retry at once
            // rather than after a grown backoff. The last error is deliberately
            // *not* cleared here — this runs on the caller's thread with no
            // matching state store, so clearing it could publish `state=Lost`
            // beside an empty reason. The worker clears it, in order, once a
            // frame actually flows (the `clear_last_error` before `Running`).
            self.shared.reset_backoff.store(true, Ordering::Release);
        }
        self.shared.notify_wake();
    }

    /// Ask the worker to release the device it holds and open a fresh one,
    /// without a new supervisor.
    ///
    /// This is the retarget a picker change needs: the caller's open closure
    /// already answers with the newly picked device, so dropping the current one
    /// and reopening is all that changes. The change is asynchronous; read
    /// [`state`](Self::state) to see it land. A device that was parked in
    /// [`Paused`](CameraState::Paused) also gets its attempt budget back, so a
    /// retarget is a fresh start rather than a retry the budget refuses.
    pub fn request_reopen(&self) {
        self.shared.device_change.store(true, Ordering::Release);
        self.shared.notify_wake();
    }

    /// Whether the camera is currently asked to be on.
    pub fn is_enabled(&self) -> bool {
        self.shared.enabled.load(Ordering::Acquire)
    }

    /// The most recent frame and its generation, or `None` before the first
    /// arrives. The generation climbs once per published frame, so a reader can
    /// tell "a new frame" from "the same one again".
    pub fn latest(&self) -> Option<(Arc<YuvFrame>, u64)> {
        let frame = self.shared.frame.lock().expect("frame mutex");
        let generation = self.shared.generation.load(Ordering::Acquire);
        frame.as_ref().map(|f| (Arc::clone(f), generation))
    }

    /// The counters, for a diagnostics panel or a test.
    pub fn counters(&self) -> Counters {
        self.shared.counters()
    }

    /// The sentence from the most recent failure — an open that failed or a
    /// device that was lost — or `None` while the camera is healthy. The desktop
    /// logs it alongside a state change, so a camera that will not come up
    /// carries a reason instead of only a state.
    pub fn last_error(&self) -> Option<String> {
        self.shared.last_error()
    }

    /// Stop the worker and close the device, waiting up to the configured
    /// timeout. See [`shutdown_timeout`](Self::shutdown_timeout).
    pub fn shutdown(&mut self) -> Shutdown {
        let timeout = self.shared.params.shutdown_timeout;
        self.shutdown_timeout(timeout)
    }

    /// [`shutdown`](Self::shutdown) with an explicit timeout.
    ///
    /// Sets the stop flag, then waits up to `timeout` for the worker to finish
    /// (which includes dropping the device). On timeout the worker is detached —
    /// the caller is never blocked past `timeout` — and the result says whether a
    /// device was still held.
    pub fn shutdown_timeout(&mut self, timeout: Duration) -> Shutdown {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.notify_wake();
        let deadline = Instant::now() + timeout;
        let mut finished = self.shared.finished.lock().expect("finished mutex");
        while !*finished {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (guard, _) = self
                .shared
                .finished_cv
                .wait_timeout(finished, deadline - now)
                .expect("finished condvar");
            finished = guard;
        }
        let done = *finished;
        drop(finished);

        if done {
            if let Some(h) = self.worker.take() {
                let _ = h.join();
            }
            return Shutdown::Closed;
        }

        let c = self.shared.counters();
        let still_open = c.opens > c.drops;
        // Detach: dropping the handle does not join, so a source stuck in a
        // blocking pull cannot hold the caller.
        self.worker.take();
        Shutdown::TimedOut { still_open }
    }
}

impl Drop for CameraSupervisor {
    fn drop(&mut self) {
        // Never block in a destructor: ask the worker to stop, and only reclaim
        // it if it has already finished. A worker that is mid-pull will observe
        // the stop flag and close the device on its own, then the thread ends.
        self.shared.stop.store(true, Ordering::Release);
        self.shared.notify_wake();
        if let Some(h) = self.worker.take()
            && self.shared.is_finished()
        {
            let _ = h.join();
        }
    }
}

/// A read-only handle to one supervisor's frames and state, for a *consumer* on
/// another thread.
///
/// The video encoder is the reason this exists: it needs "the latest picture and
/// its generation" many times a second without owning, stopping or joining the
/// camera. Cloning [`CameraSupervisor`] would give it the worker handle and make
/// two owners of one device; a [`FrameReader`] shares only the state the worker
/// publishes, so the camera has exactly one owner and the reader is cheap.
#[derive(Clone)]
pub struct FrameReader {
    shared: Arc<Shared>,
}

impl CameraSupervisor {
    /// A handle to this camera's frames and state for another thread. It never
    /// stops or joins the worker; the supervisor's owner does that.
    pub fn reader(&self) -> FrameReader {
        FrameReader {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl FrameReader {
    /// The most recent frame and its generation, exactly as
    /// [`CameraSupervisor::latest`]. `None` before the first frame.
    pub fn latest(&self) -> Option<(Arc<YuvFrame>, u64)> {
        let frame = self.shared.frame.lock().expect("frame mutex");
        let generation = self.shared.generation.load(Ordering::Acquire);
        frame.as_ref().map(|f| (Arc::clone(f), generation))
    }

    /// Where the camera is now. Off/Paused/Lost/Retrying mean "send nothing".
    pub fn state(&self) -> CameraState {
        self.shared.state()
    }

    /// Whether the camera is currently asked to be on.
    pub fn is_enabled(&self) -> bool {
        self.shared.enabled.load(Ordering::Acquire)
    }
}

/// Panic backstop for the finished flag: if the state machine unwinds
/// through a panicking open() (or any other panic), shutdown() still wakes
/// and reports `Closed` instead of waiting out its timeout. The normal
/// end-of-run set below is kept too; both are idempotent (setting true and
/// notifying again after the first notify is harmless).
struct FinishedGuard(Arc<Shared>);

impl Drop for FinishedGuard {
    fn drop(&mut self) {
        let mut finished = self.0.finished.lock().unwrap_or_else(|e| e.into_inner());
        *finished = true;
        drop(finished);
        self.0.finished_cv.notify_all();
    }
}

/// The worker: the state machine that owns the device.
fn run(shared: Arc<Shared>, mut open: OpenDevice) {
    let _finished_guard = FinishedGuard(Arc::clone(&shared));
    let start = Instant::now();
    let mut device: Option<Box<dyn Capture>> = None;
    let mut backoff = shared.params.backoff_base;
    // Consecutive failed attempts since the last frame. A camera another process
    // holds fails every open; unbounded, that reopens forever and the counters
    // climb without limit (`lost 90 · retries 90` on a live run). At
    // `max_attempts` the worker parks in `Paused` until a manual on.
    let mut attempts: u32 = 0;

    while !shared.stop.load(Ordering::Acquire) {
        // A manual on is consumed here: start the backoff over so a fresh
        // attempt is not held behind the delays a run of failures grew, and
        // give the camera a fresh attempt budget.
        if shared.reset_backoff.swap(false, Ordering::AcqRel) {
            backoff = shared.params.backoff_base;
            attempts = 0;
        }
        // A retarget (a new device picked) is consumed here, before the
        // enabled/attempt/device checks below: the device currently held belongs
        // to the old pick, so it is released, the published frame is cleared,
        // and the budget is reset so the next iteration reopens whatever the
        // open closure now answers with. Clearing the device here rather than
        // only setting a flag is what makes the reopen immediate instead of
        // waiting for a loss the old device may never report.
        if shared.device_change.swap(false, Ordering::AcqRel) {
            if device.take().is_some() {
                shared.drops.fetch_add(1, Ordering::Relaxed);
            }
            *shared.frame.lock().expect("frame mutex") = None;
            attempts = 0;
            backoff = shared.params.backoff_base;
        }
        if !shared.enabled.load(Ordering::Acquire) {
            // Off means released, not paused: drop the device so its fd/handle
            // closes and the hardware light goes out.
            if device.take().is_some() {
                shared.drops.fetch_add(1, Ordering::Relaxed);
            }
            shared.set_state(CameraState::Off);
            shared.sleep_sliced(shared.params.poll);
            continue;
        }

        if attempts >= shared.params.max_attempts {
            // Parked. The device is already closed, and nothing is retried and
            // no counter climbs until a manual on resets the budget above. This
            // is the terminal state the live run needed: bounded, visible, and
            // leaveable with one press.
            if shared.state() != CameraState::Paused {
                shared.set_state(CameraState::Paused);
            }
            shared.sleep_sliced(shared.params.poll);
            continue;
        }

        if device.is_none() {
            shared.set_state(CameraState::Opening);
            match open() {
                Ok(d) => {
                    device = Some(d);
                    shared.opens.fetch_add(1, Ordering::Relaxed);
                    // Deliberately no backoff reset here. An open that succeeds
                    // but whose device fails the very next pull — a camera
                    // another process holds — must still back off, or the
                    // worker reopens at `backoff_base` until the attempt budget
                    // parks it. The reset
                    // belongs where a frame actually flows, below.
                }
                Err(msg) => {
                    shared.set_last_error(msg);
                    shared.retries.fetch_add(1, Ordering::Relaxed);
                    attempts += 1;
                    if attempts >= shared.params.max_attempts {
                        // Budget exhausted: park straight in Paused (the
                        // frame clear rides along in set_state) instead of
                        // sleeping one more backoff nobody will use.
                        shared.set_state(CameraState::Paused);
                    } else {
                        shared.set_state(CameraState::Retrying);
                        shared.sleep_sliced(backoff);
                        backoff = (backoff * 2).min(shared.params.backoff_max);
                    }
                    continue;
                }
            }
        }

        let d = device.as_mut().expect("device just opened");
        let now = start.elapsed();
        let frame = d.frame(now);
        let alive = d.is_open();

        let published = if let Some(f) = frame {
            let mut slot = shared.frame.lock().expect("frame mutex");
            *slot = Some(Arc::new(f));
            shared.generation.fetch_add(1, Ordering::Release);
            shared.frames.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        };

        if !alive {
            // The device closed itself (an error or end of stream). Close and
            // schedule a bounded retry rather than returning `None` forever —
            // which is the lie the `Capture` docs warn about. The reason is set
            // before the state, so a poll cannot read `Lost` beside an empty
            // reason.
            if device.take().is_some() {
                shared.drops.fetch_add(1, Ordering::Relaxed);
            }
            shared.lost.fetch_add(1, Ordering::Relaxed);
            shared.set_last_error(LOST_REASON.to_string());
            shared.retries.fetch_add(1, Ordering::Relaxed);
            attempts += 1;
            if attempts >= shared.params.max_attempts {
                // As on the open-failure path: straight to Paused (frame
                // cleared by set_state), no wasted final backoff sleep.
                shared.set_state(CameraState::Paused);
            } else {
                shared.set_state(CameraState::Lost);
                shared.sleep_sliced(backoff);
                backoff = (backoff * 2).min(shared.params.backoff_max);
            }
            continue;
        }

        // A frame from a device that is *still open* is the only proof of
        // health, so it is the only thing that resets the backoff and clears the
        // last failure. This sits below the `!alive` check on purpose: a device
        // that yields a last frame and then reports itself closed on the same
        // pull (an MF reader whose re-arm failed) is not healthy, and treating it
        // as such would reset the backoff to `backoff_base` on every reopen — the
        // reopen storm this whole path exists to stop. The reason is cleared
        // before the state flips to `Running`, so a poll cannot read `Running`
        // beside a stale reason.
        if published {
            shared.clear_last_error();
            if shared.state() != CameraState::Running {
                shared.set_state(CameraState::Running);
            }
            backoff = shared.params.backoff_base;
            attempts = 0;
        }

        shared.sleep_sliced(shared.params.poll);
    }

    // Shutdown: release the device before the thread ends.
    if device.take().is_some() {
        shared.drops.fetch_add(1, Ordering::Relaxed);
    }
    shared.set_state(CameraState::Stopped);
    // The FinishedGuard at the top of run() repeats this on drop (its real
    // job is the panic path); setting/notifying twice is idempotent.
    *shared.finished.lock().expect("finished mutex") = true;
    shared.finished_cv.notify_all();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synthetic_send::CounterSource;
    use std::sync::atomic::AtomicU64;
    use std::sync::mpsc;

    /// A shared fault schedule and receipt, held across every reopen so a
    /// schedule like "fail once" survives the device being closed and reopened.
    #[derive(Default)]
    struct Events {
        opens: AtomicU64,
        drops: AtomicU64,
        pulls: AtomicU64,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Script {
        Healthy,
        /// Fail exactly one pull, overall (the 3rd), then never again.
        FailOnce,
        /// Fail every pull.
        FailAlways,
        /// Fail on every other pull.
        Flap,
        /// Deliver one frame per open, then report the device closed on that same
        /// pull — the shape of an MF reader whose re-arm fails after it hands
        /// back a buffered frame (`camera_mf` sets `open = false` and still
        /// returns the frame).
        FrameThenClose,
    }

    /// A source that plays a script and counts its own open/drop life, so a test
    /// can prove the *object* was dropped (releasing the fd) — not merely that
    /// the supervisor stopped asking it for frames.
    struct ScriptedSource {
        inner: CounterSource,
        events: Arc<Events>,
        script: Script,
        open: bool,
    }

    impl ScriptedSource {
        fn new(events: Arc<Events>, script: Script) -> Self {
            Self {
                inner: CounterSource::new(64, 36, 30, 1),
                events,
                script,
                open: true,
            }
        }

        fn should_fail(&self) -> bool {
            let n = self.events.pulls.fetch_add(1, Ordering::Relaxed);
            match self.script {
                Script::Healthy => false,
                Script::FailAlways => true,
                Script::FailOnce => n == 2,
                Script::Flap => n % 2 == 1,
                // Reached only through `frame`'s early branch for this script,
                // which never calls `should_fail`; the arm keeps the match total.
                Script::FrameThenClose => false,
            }
        }
    }

    impl Capture for ScriptedSource {
        fn frame(&mut self, now: Duration) -> Option<YuvFrame> {
            if self.script == Script::FrameThenClose {
                // Deliver the one frame, then mark the device shut on the same
                // pull. `is_open()` is read after `frame()`, so the supervisor
                // sees `Some(frame)` and `alive == false` together.
                self.open = false;
                return self.inner.frame(now);
            }
            if self.should_fail() {
                // Exactly what the real adapters do on an error: mark the device
                // shut and report no frame.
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

    impl Drop for ScriptedSource {
        fn drop(&mut self) {
            self.events.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn scripted(events: &Arc<Events>, script: Script) -> OpenDevice {
        let events = Arc::clone(events);
        Box::new(move || {
            events.opens.fetch_add(1, Ordering::Relaxed);
            Ok(Box::new(ScriptedSource::new(Arc::clone(&events), script)) as Box<dyn Capture>)
        })
    }

    fn fast() -> Params {
        Params {
            poll: Duration::from_millis(1),
            backoff_base: Duration::from_millis(5),
            backoff_max: Duration::from_millis(20),
            max_attempts: 5,
            shutdown_timeout: Duration::from_millis(200),
        }
    }

    /// Spin until `f` is true or `limit` elapses; returns whether it became true.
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

    #[test]
    fn a_healthy_camera_runs_and_publishes_frames() {
        let events = Arc::new(Events::default());
        let mut sup = CameraSupervisor::with_params(scripted(&events, Script::Healthy), fast());
        assert!(
            wait_until(Duration::from_millis(500), || sup.state()
                == CameraState::Running),
            "never reached Running: {:?}",
            sup.state()
        );
        assert!(
            wait_until(Duration::from_millis(500), || sup.latest().is_some()),
            "no frame published"
        );
        // Two reads a few ms apart are a new generation (frames keep climbing).
        let (_, g1) = sup.latest().expect("frame");
        let grew = wait_until(Duration::from_millis(500), || {
            sup.latest().map(|(_, g)| g > g1).unwrap_or(false)
        });
        assert!(grew, "generation did not advance");
        assert_eq!(sup.shutdown(), Shutdown::Closed);
        assert_eq!(sup.state(), CameraState::Stopped);
    }

    #[test]
    fn camera_off_releases_the_device_and_on_opens_a_fresh_one() {
        // Requirement (a): off drops the capture object (closing the fd/handle),
        // and on reopens — it does not merely pause the stream.
        let events = Arc::new(Events::default());
        let mut sup = CameraSupervisor::with_params(scripted(&events, Script::Healthy), fast());
        assert!(wait_until(Duration::from_millis(500), || sup.state()
            == CameraState::Running));

        sup.set_enabled(false);
        assert!(
            wait_until(Duration::from_millis(500), || {
                sup.state() == CameraState::Off && events.drops.load(Ordering::Relaxed) >= 1
            }),
            "camera-off did not drop the device: state {:?}, drops {}",
            sup.state(),
            events.drops.load(Ordering::Relaxed)
        );
        let opens_before = events.opens.load(Ordering::Relaxed);

        sup.set_enabled(true);
        assert!(
            wait_until(Duration::from_millis(500), || {
                sup.state() == CameraState::Running
                    && events.opens.load(Ordering::Relaxed) > opens_before
            }),
            "camera-on did not reopen the device: state {:?}, opens {} (was {opens_before})",
            sup.state(),
            events.opens.load(Ordering::Relaxed)
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn a_reopen_request_releases_the_device_and_opens_a_second_one() {
        // A picker change retargets the running worker: it must drop the device
        // it holds and open again, and the state must settle back to a live one.
        // A second open — not merely a drop — is the proof the request took.
        let events = Arc::new(Events::default());
        let mut sup = CameraSupervisor::with_params(scripted(&events, Script::Healthy), fast());
        assert!(wait_until(Duration::from_millis(500), || sup.state()
            == CameraState::Running));
        let opens_before = events.opens.load(Ordering::Relaxed);

        sup.request_reopen();

        assert!(
            wait_until(Duration::from_millis(500), || {
                events.opens.load(Ordering::Relaxed) > opens_before
                    && matches!(sup.state(), CameraState::Running | CameraState::Opening)
            }),
            "a reopen request did not open a second device: opens {}, state {:?}",
            events.opens.load(Ordering::Relaxed),
            sup.state()
        );
        assert!(
            events.opens.load(Ordering::Relaxed) >= 2,
            "the opens counter did not reach 2: {}",
            events.opens.load(Ordering::Relaxed)
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn shutdown_closes_a_device_that_is_running() {
        let events = Arc::new(Events::default());
        let mut sup = CameraSupervisor::with_params(scripted(&events, Script::Healthy), fast());
        assert!(wait_until(Duration::from_millis(500), || sup.state()
            == CameraState::Running));

        assert_eq!(sup.shutdown(), Shutdown::Closed);
        // The worker released the device on the way out.
        assert!(events.drops.load(Ordering::Relaxed) >= 1);
    }

    /// A source whose `frame()` blocks until the test releases it — the "hung
    /// read" the Windows adapter produces on a stalled camera.
    struct BlockingSource {
        gate: Arc<(Mutex<bool>, Condvar)>,
        entered: mpsc::Sender<()>,
        events: Arc<Events>,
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
            // Once released, report the device shut so the worker closes it and
            // the test can observe the drop.
            self.open = false;
            None
        }

        fn dimensions(&self) -> (u32, u32) {
            (64, 36)
        }

        fn is_open(&self) -> bool {
            self.open
        }
    }

    impl Drop for BlockingSource {
        fn drop(&mut self) {
            self.events.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn a_hung_pull_does_not_block_shutdown_past_the_timeout() {
        // Requirement (b): a blocking read must not freeze the caller's shutdown.
        let events = Arc::new(Events::default());
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (entered_tx, entered_rx) = mpsc::channel();

        let factory = {
            let events = Arc::clone(&events);
            let gate = Arc::clone(&gate);
            Box::new(move || {
                Ok(Box::new(BlockingSource {
                    gate: Arc::clone(&gate),
                    entered: entered_tx.clone(),
                    events: Arc::clone(&events),
                    open: true,
                }) as Box<dyn Capture>)
            }) as OpenDevice
        };

        let mut sup = CameraSupervisor::with_params(factory, fast());
        // Wait until the worker is inside the blocking pull.
        entered_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("worker never entered the pull");

        let t0 = Instant::now();
        let outcome = sup.shutdown_timeout(Duration::from_millis(50));
        let elapsed = t0.elapsed();
        assert!(
            matches!(outcome, Shutdown::TimedOut { still_open: true }),
            "expected TimedOut with the device still held, got {outcome:?}"
        );
        assert!(
            elapsed < Duration::from_millis(400),
            "shutdown blocked for {elapsed:?}"
        );
        // The device is still open because its pull never returned.
        assert_eq!(events.drops.load(Ordering::Relaxed), 0);

        // Release the pull: the worker observes the stop flag, closes the device
        // and the thread ends — no leak, just a bounded, reported wait.
        *gate.0.lock().expect("gate") = true;
        gate.1.notify_all();
        assert!(
            wait_until(Duration::from_millis(1000), || events
                .drops
                .load(Ordering::Relaxed)
                >= 1),
            "the device was never closed after the pull returned"
        );
    }

    #[test]
    fn an_error_once_is_recovered_from() {
        // Requirement (c), fault 1: a single error must not end the camera.
        let events = Arc::new(Events::default());
        let mut sup = CameraSupervisor::with_params(scripted(&events, Script::FailOnce), fast());
        assert!(
            wait_until(Duration::from_millis(1000), || sup.state()
                == CameraState::Running
                && sup.counters().lost >= 1),
            "never recovered: state {:?}, counters {:?}",
            sup.state(),
            sup.counters()
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn an_error_that_never_clears_backs_off_without_spinning() {
        // Requirement (c), fault 2: a dead device retries on a bounded backoff,
        // never in a tight loop, and never falsely reports Running.
        let events = Arc::new(Events::default());
        let params = Params {
            backoff_base: Duration::from_millis(10),
            backoff_max: Duration::from_millis(40),
            ..fast()
        };
        let mut sup = CameraSupervisor::with_params(scripted(&events, Script::FailAlways), params);

        let t0 = Instant::now();
        let mut ever_running = false;
        while t0.elapsed() < Duration::from_millis(400) {
            if sup.state() == CameraState::Running {
                ever_running = true;
            }
            thread::sleep(Duration::from_millis(1));
        }
        let c = sup.counters();
        assert!(!ever_running, "a dead device reported Running");
        assert!(c.lost >= 1, "no loss recorded: {c:?}");

        // With a base of 10 ms growing to 40 ms, 400 ms affords only a handful
        // of attempts; a tight loop would be thousands.
        assert!(
            c.retries <= 40,
            "backoff is not bounding retries: {c:?} in 400 ms"
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn a_flapping_device_is_reported_and_recovers() {
        // Requirement (c), fault 3: a device that drops frames/streams
        // intermittently is visible as a loss and returns to Running.
        let events = Arc::new(Events::default());
        let mut sup = CameraSupervisor::with_params(scripted(&events, Script::Flap), fast());
        assert!(
            wait_until(Duration::from_millis(1500), || sup.counters().lost >= 2),
            "flapping not reported: {:?}",
            sup.counters()
        );
        assert!(
            wait_until(Duration::from_millis(1500), || sup.state()
                == CameraState::Running),
            "never returned to Running: {:?}",
            sup.state()
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn an_open_that_keeps_failing_retries_and_reports_it() {
        let factory: OpenDevice = Box::new(move || Err("no camera".to_string()));
        let mut sup = CameraSupervisor::with_params(factory, fast());
        assert!(wait_until(Duration::from_millis(500), || {
            sup.counters().retries >= 2
        }));
        assert_eq!(sup.counters().opens, 0);
        assert!(matches!(
            sup.state(),
            CameraState::Retrying | CameraState::Opening | CameraState::Paused
        ));
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn a_camera_that_never_opens_pauses_and_a_retry_restarts_it() {
        // The live shape: a camera another process holds fails every open. It
        // must stop after a bounded number of attempts rather than reopen for
        // ever (`lost 90 · retries 90`), report that it has stopped, and leave
        // the pause on a manual on.
        let factory: OpenDevice = Box::new(move || Err("no camera".to_string()));
        let params = Params {
            max_attempts: 3,
            ..fast()
        };
        let mut sup = CameraSupervisor::with_params(factory, params);
        assert!(
            wait_until(Duration::from_millis(1000), || sup.state()
                == CameraState::Paused),
            "never paused: state {:?}, counters {:?}",
            sup.state(),
            sup.counters()
        );
        let parked = sup.counters();
        assert_eq!(parked.opens, 0);
        assert!(
            parked.retries >= 3,
            "fewer attempts than the budget: {parked:?}"
        );

        // Parked is quiet: no more attempts and no more counters.
        thread::sleep(Duration::from_millis(60));
        let later = sup.counters();
        assert_eq!(
            later.retries, parked.retries,
            "a paused camera kept retrying: {later:?}"
        );
        assert_eq!(later.lost, parked.lost, "a paused camera kept losing");

        // A manual on is fresh intent: the budget starts over and it tries again.
        sup.set_enabled(true);
        assert!(
            wait_until(Duration::from_millis(500), || sup.counters().retries
                > later.retries),
            "a retry did not restart the camera: {:?}",
            sup.counters()
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn an_open_that_succeeds_but_never_yields_a_frame_backs_off() {
        // The W-B shape: the camera opens, but the first pull fails at once (a
        // device another process holds). A successful open must *not* reset the
        // backoff, or the worker would reopen at `backoff_base` until the
        // attempt budget parks it — a reopen storm that grows with the pull
        // rate. `FailAlways` is exactly this
        // shape: every open returns a device, every pull fails.
        let events = Arc::new(Events::default());
        let params = Params {
            backoff_base: Duration::from_millis(20),
            backoff_max: Duration::from_millis(200),
            ..fast()
        };
        let mut sup = CameraSupervisor::with_params(scripted(&events, Script::FailAlways), params);

        let t0 = Instant::now();
        let mut ever_running = false;
        while t0.elapsed() < Duration::from_millis(700) {
            if sup.state() == CameraState::Running {
                ever_running = true;
            }
            thread::sleep(Duration::from_millis(1));
        }
        let c = sup.counters();
        assert!(
            !ever_running,
            "a device that never yields a frame reported Running"
        );
        assert!(c.lost >= 1, "no loss recorded: {c:?}");
        // Growing 20 -> 40 -> 80 -> 160 -> 200 ms affords only a handful of
        // attempts in 700 ms. A per-open reset would allow ~35 (700/20), which
        // is the count this fix removes; a tight loop would be thousands.
        assert!(
            c.retries <= 15,
            "a successful open is still resetting the backoff: {c:?} in 700 ms"
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn a_frame_from_a_device_that_then_reports_closed_does_not_reset_the_backoff() {
        // The other half of the W-B guard: an MF reader can deliver a buffered
        // frame and report its re-arm failed *on the same pull* (`camera_mf`
        // sets `open = false` yet still returns the frame). That frame is not
        // proof of health, so the backoff must keep growing — otherwise the
        // reopen storm returns with one frame per open instead of none.
        let events = Arc::new(Events::default());
        let params = Params {
            backoff_base: Duration::from_millis(20),
            backoff_max: Duration::from_millis(200),
            ..fast()
        };
        let mut sup =
            CameraSupervisor::with_params(scripted(&events, Script::FrameThenClose), params);

        let t0 = Instant::now();
        let mut ever_running = false;
        while t0.elapsed() < Duration::from_millis(700) {
            if sup.state() == CameraState::Running {
                ever_running = true;
            }
            thread::sleep(Duration::from_millis(1));
        }
        let c = sup.counters();
        assert!(c.frames >= 1, "the source never delivered its frame: {c:?}");
        assert!(
            !ever_running,
            "a device that closed on the same pull as its frame reported Running"
        );
        assert!(c.lost >= 1, "no loss recorded: {c:?}");
        // Growing 20 -> 40 -> 80 -> 160 -> 200 ms affords only a handful of
        // reopens in 700 ms. Resetting on the frame would allow ~35 (700/20),
        // which is the count this guards against.
        assert!(
            c.retries <= 15,
            "a frame from a closing device reset the backoff: {c:?} in 700 ms"
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn a_failure_once_then_success_resets_the_backoff() {
        // The other half of W-B: a frame is what proves the camera healthy, so
        // the first one after a single error starts the backoff over, and the
        // device returns at once rather than after a grown delay.
        let events = Arc::new(Events::default());
        let mut sup = CameraSupervisor::with_params(scripted(&events, Script::FailOnce), fast());
        // `lost` alone can be read in the window between the counter bump and
        // the state flip, so it does not prove a *recovered* camera. `opens`
        // is bumped again when the worker reopens after that loss, so a second
        // open alongside a loss proves the recovery this test claims. Both are
        // monotonic: the test may poll long after the fact instead of having
        // to catch the few-millisecond `Lost` window, which a descheduled test
        // thread on a loaded machine misses outright.
        assert!(
            wait_until(Duration::from_millis(1000), || {
                let c = sup.counters();
                c.lost >= 1 && c.opens >= 2
            }),
            "the injected error never landed or was never reopened: {:?}, state {:?}",
            sup.counters(),
            sup.state()
        );
        assert!(
            wait_until(Duration::from_millis(1000), || sup.state()
                == CameraState::Running
                && sup.last_error().is_none()),
            "never returned to Running with the reason cleared: state {:?}, reason {:?}",
            sup.state(),
            sup.last_error()
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn last_error_is_surfaced_while_failing_and_cleared_when_running() {
        // A device that never yields a frame leaves its reason behind, so the
        // desktop can log why the camera is not up.
        let events = Arc::new(Events::default());
        let mut sup = CameraSupervisor::with_params(scripted(&events, Script::FailAlways), fast());
        assert!(
            wait_until(Duration::from_millis(500), || sup.last_error().is_some()),
            "no reason surfaced for a device that never yields a frame"
        );
        assert_eq!(sup.last_error().as_deref(), Some(LOST_REASON));
        assert_eq!(sup.shutdown(), Shutdown::Closed);

        // An open that fails surfaces its own message, not a generic one.
        let factory: OpenDevice = Box::new(|| Err("no camera".to_string()));
        let mut sup = CameraSupervisor::with_params(factory, fast());
        assert!(
            wait_until(Duration::from_millis(500), || sup.last_error().as_deref()
                == Some("no camera")),
            "the open failure was not surfaced: {:?}",
            sup.last_error()
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);

        // A device that comes back clears it once a frame flows again.
        let events = Arc::new(Events::default());
        let mut sup = CameraSupervisor::with_params(scripted(&events, Script::FailOnce), fast());
        // `lost` is bumped just before the state flips to `Lost`, so waiting on
        // it alone can observe the *previous* open's `Running` and then race the
        // reason being recorded — the assertion below read that as a recovered
        // camera that still reports an error. `opens >= 2` is the second open,
        // which only happens after the loss, so a `Running` read after it is a
        // genuine recovery. Both counters are monotonic.
        assert!(
            wait_until(Duration::from_millis(1000), || {
                let c = sup.counters();
                c.lost >= 1 && c.opens >= 2
            }),
            "the injected error never landed or was never reopened: {:?}",
            sup.counters()
        );
        assert!(
            wait_until(Duration::from_millis(1000), || sup.state()
                == CameraState::Running),
            "never recovered: {:?}",
            sup.state()
        );
        assert_eq!(
            sup.last_error(),
            None,
            "a recovered camera still reports an error"
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn a_long_backoff_wakes_promptly_on_reopen_and_on_off() {
        // A multi-second backoff must not delay a retarget or an off: both
        // wake the condvar sleep at once. The bound is 2 s (generous for a
        // loaded CI host) against a 5 s backoff, which still proves the
        // wake happened instead of the sleep running out.
        let long_backoff = Params {
            backoff_base: Duration::from_secs(5),
            backoff_max: Duration::from_secs(5),
            max_attempts: 100,
            shutdown_timeout: Duration::from_secs(1),
            ..fast()
        };
        let factory: OpenDevice = Box::new(|| Err("no camera".to_string()));
        let mut sup = CameraSupervisor::with_params(factory, long_backoff);
        assert!(
            wait_until(Duration::from_millis(500), || sup.counters().retries >= 1),
            "never entered backoff: {:?}",
            sup.counters()
        );
        let before = sup.counters().retries;
        let t0 = Instant::now();
        sup.request_reopen();
        assert!(
            wait_until(Duration::from_secs(2), || sup.counters().retries > before),
            "request_reopen did not wake the backoff promptly"
        );
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "reopen wake took {:?}",
            t0.elapsed()
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);

        let factory: OpenDevice = Box::new(|| Err("no camera".to_string()));
        let mut sup = CameraSupervisor::with_params(factory, long_backoff);
        assert!(wait_until(Duration::from_millis(500), || sup
            .counters()
            .retries
            >= 1));
        let t0 = Instant::now();
        sup.set_enabled(false);
        assert!(
            wait_until(Duration::from_secs(2), || sup.state() == CameraState::Off),
            "set_enabled(false) did not wake the backoff promptly: {:?}",
            sup.state()
        );
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "off wake took {:?}",
            t0.elapsed()
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn a_reopen_requested_during_open_is_not_delayed_by_the_following_backoff() {
        // The pre-baseline race: request_reopen() lands while the worker is
        // inside open(), so its generation bump precedes any sleep baseline.
        // The following backoff sleep must still return at once (pending
        // one-shot check) and the reopen must happen well under the 5 s
        // backoff (2 s generous bound), which the unfixed baseline-folding
        // sleep would miss by the full backoff.
        let events = Arc::new(Events::default());
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let (entered_tx, entered_rx) = mpsc::channel();
        let factory: OpenDevice = {
            let events = Arc::clone(&events);
            let release = Arc::clone(&release);
            Box::new(move || {
                let first = events.opens.fetch_add(1, Ordering::Relaxed) == 0;
                if first {
                    let _ = entered_tx.send(());
                    let (lock, cv) = &*release;
                    let mut released = lock.lock().expect("release gate");
                    while !*released {
                        released = cv.wait(released).expect("release gate wait");
                    }
                }
                Err("no camera".to_string())
            })
        };
        let params = Params {
            backoff_base: Duration::from_secs(5),
            backoff_max: Duration::from_secs(5),
            max_attempts: 100,
            shutdown_timeout: Duration::from_secs(1),
            ..fast()
        };
        let mut sup = CameraSupervisor::with_params(factory, params);
        entered_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("worker never entered open");
        sup.request_reopen();
        let t0 = Instant::now();
        *release.0.lock().expect("release gate") = true;
        release.1.notify_all();
        assert!(
            wait_until(Duration::from_secs(2), || events
                .opens
                .load(Ordering::Relaxed)
                >= 2),
            "reopen was delayed by the backoff: opens {}, retries {:?}",
            events.opens.load(Ordering::Relaxed),
            sup.counters()
        );
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "reopen after release took {:?}",
            t0.elapsed()
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn turning_off_clears_the_retained_frame() {
        let events = Arc::new(Events::default());
        let mut sup = CameraSupervisor::with_params(scripted(&events, Script::Healthy), fast());
        assert!(wait_until(Duration::from_millis(500), || sup
            .latest()
            .is_some()));
        sup.set_enabled(false);
        assert!(wait_until(Duration::from_millis(500), || sup.state()
            == CameraState::Off));
        assert!(
            sup.latest().is_none(),
            "a retained frame survived camera off"
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn the_final_attempt_parks_in_paused_without_a_last_backoff_sleep() {
        // Budget of 2 with an 800 ms base: with the fix Paused lands after
        // the first backoff (~800 ms); sleeping once more (doubled to
        // 1.6 s) would push it past 2.4 s. The 1.4 s bound keeps >500 ms
        // of slack for a loaded host while still catching the extra sleep.
        let factory: OpenDevice = Box::new(|| Err("no camera".to_string()));
        let params = Params {
            backoff_base: Duration::from_millis(800),
            backoff_max: Duration::from_secs(5),
            max_attempts: 2,
            ..fast()
        };
        let mut sup = CameraSupervisor::with_params(factory, params);
        let t0 = Instant::now();
        assert!(
            wait_until(Duration::from_secs(3), || sup.state()
                == CameraState::Paused),
            "never paused: {:?}",
            sup.counters()
        );
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(1400),
            "Paused took {elapsed:?}: a redundant final backoff was slept"
        );
        assert!(
            sup.counters().retries >= 2,
            "budget not spent: {:?}",
            sup.counters()
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);
    }

    #[test]
    fn a_panicking_open_lets_shutdown_complete_as_closed() {
        // The FinishedGuard must set the finished flag on unwind: a panic
        // unwinding through open() still lets shutdown() see the
        // worker finish and report Closed, promptly, not TimedOut.
        let factory: OpenDevice = Box::new(|| panic!("open exploded"));
        let params = Params {
            shutdown_timeout: Duration::from_secs(5),
            ..fast()
        };
        let mut sup = CameraSupervisor::with_params(factory, params);
        let t0 = Instant::now();
        let outcome = sup.shutdown();
        assert_eq!(outcome, Shutdown::Closed);
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "shutdown after the panic took {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn a_manual_on_does_not_clear_the_reason_before_a_frame_flows() {
        // A manual on must not clear the reason from the caller's thread: with
        // no matching state store that could publish `state=Lost` beside an
        // empty reason (the reason is cleared in order by the worker, once a
        // frame flows). Freeze the worker with `shutdown` first so the only
        // clear that could happen is the one under test.
        let events = Arc::new(Events::default());
        let mut sup = CameraSupervisor::with_params(scripted(&events, Script::FailAlways), fast());
        assert!(
            wait_until(Duration::from_millis(500), || sup.last_error().is_some()),
            "no reason surfaced for a device that never yields a frame"
        );
        assert_eq!(sup.shutdown(), Shutdown::Closed);

        // The worker is gone; a manual on now cannot be masked by a fresh
        // failure being recorded, so this reads exactly what `set_enabled` did
        // to the reason.
        sup.set_enabled(false);
        sup.set_enabled(true);
        assert!(
            sup.last_error().is_some(),
            "a manual on cleared the reason before a frame flowed"
        );
    }
}
