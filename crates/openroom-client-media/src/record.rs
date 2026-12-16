//! "Record everything": tap every audio stage to disk so a crackle can be
//! attributed to the stage that introduced it (spec 2.3/2.4).
//!
//! Off by default. `OPENROOM_RECORD=1` turns it on for one meeting; the output lands
//! under `openroom-ear/rec-<stamp>/` (git-ignored) and is never committed. Nothing
//! here runs on a hard real-time thread: the taps are called from the media
//! thread that owns the pipeline — which is also the thread that fills the
//! speaker's ring, so a tap that blocked would underrun the device.
//!
//! # Why the writers do not block
//!
//! Each tap pushes its block into a **lock-free single-producer/single-consumer
//! ring** ([`Ring`], the same shape as `crate::device`'s) and returns; a drainer
//! thread per stage writes the ring to a file. The ring is bounded, so a drainer
//! that cannot keep up drops the *newest* block rather than growing — and every
//! drop is counted, which is what makes "the tap did not change the audio
//! callback's timing" a checkable claim. The push path allocates nothing: every
//! slot is pre-sized and pushing reuses the slot's own `Vec`.
//!
//! # The stages
//!
//! | file | stage | what it is |
//! |---|---|---|
//! | `tap.decode.f32` | after Opus decode | one decoded packet, 48 kHz mono |
//! | `tap.jitter.f32` | after the jitter buffer | one 20 ms play-out block, 48 kHz mono |
//! | `tap.mix.f32` | after the mixer | the summed block the mixer produced |
//! | `tap.device.f32` | at the device write | the block handed to `Playback::write` |
//! | `tap.send.f32` | the send path, before Opus | what the microphone path fed the encoder, 48 kHz mono (silence while muted) |
//! | `tap.reference.f32` | offline reference decode | the captured RTP packets decoded by a fresh decoder, no pipeline |
//! | `tap.rtp.bin` | the wire | the received RTP payloads, in arrival order |
//! | `tap.drops.txt` | — | per-stage samples/bytes/seconds and the dropped and capped block counts |
//!
//! The resampler is **inside** `Mixer::push_mono`, so the mix tap is downstream
//! of it while the jitter tap is upstream; a resampler step therefore shows up
//! as a difference between those two. In this build the mixer already runs at
//! the device's rate and width, so `tap.device.f32` is byte-identical to
//! `tap.mix.f32` — it is recorded at the submission point so that a backend that
//! converts inside `write` would make the two differ.
//!
//! The reference decode is the project's own decoder applied offline — a fresh
//! `OpusPure`, no jitter buffer, no PLC, no reset — because ADR-0025 deliberately
//! links no C libopus. It is an independent *path*, not an independent *codec*;
//! if the reference already carries the crackle, the pipeline is exonerated and
//! the evidence points at the source or the network.

use std::cell::UnsafeCell;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::audio::{AudioDecoder, OPUS_RATE, OpusPure, Pcm};

/// Samples a single PCM block may hold. `MAX_FRAME_SAMPLES` is 5,760 (120 ms at
/// 48 kHz); a device block at 96 kHz stereo would be 3,840. This is the ring
/// slot's pre-allocated capacity, so it is the ceiling, not the usual size.
const BLOCK_MAX: usize = 8192;

/// Blocks a stage ring holds. Bounded memory: `BLOCK_MAX * 4 * BLOCKS` bytes per
/// stage = 2 MB, times four PCM stages = 8 MB, plus the RTP ring.
const RING_BLOCKS: usize = 64;

/// One received RTP payload: an Opus packet is well under this.
const RTP_MAX: usize = 1600;

/// RTP records the ring holds; the payloads are small, so this is ~100 KB.
const RTP_BLOCKS: usize = 64;

/// Per-stage byte cap, in MiB, overridable with `OPENROOM_RECORD_MAX_MB`. Past it the
/// stage stops writing and counts the blocks it refused; the cap is what keeps
/// "bounded disk" true on a long meeting.
const DEFAULT_MAX_MB: u64 = 200;

/// A single-producer/single-consumer ring of pre-sized slots.
///
/// The producer publishes with `Release` after writing the slot and the consumer
/// reads with `Acquire` before touching it, which orders the writes; the indices
/// are free-running and masked by the slot count. Sound for exactly one producer
/// and one consumer, which is the contract the two call sites honour (the media
/// thread produces, one drainer per stage consumes).
struct Ring<T> {
    slots: Box<[UnsafeCell<T>]>,
    head: AtomicUsize,
    tail: AtomicUsize,
}

// SAFETY: the ring hands `&mut T` to one producer and `&T` to one consumer and
// never both at once for a given slot; the atomics fence that. Same argument as
// `device::Ring`.
unsafe impl<T: Send> Sync for Ring<T> {}
unsafe impl<T: Send> Send for Ring<T> {}

impl<T> Ring<T> {
    fn new(n: usize, init: impl Fn() -> T) -> Self {
        let slots = (0..n).map(|_| UnsafeCell::new(init())).collect();
        Self {
            slots,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Producer: fill the head slot if there is room. Returns false when full.
    fn push(&self, write: impl FnOnce(&mut T)) -> bool {
        let n = self.capacity();
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head.wrapping_sub(tail) >= n {
            return false;
        }
        // SAFETY: the producer owns every slot from `head` to the consumer's
        // `tail`, and the consumer does not touch this one until `head` is
        // published below.
        let slot = unsafe { &mut *self.slots[head % n].get() };
        write(slot);
        self.head.store(head.wrapping_add(1), Ordering::Release);
        true
    }

    /// Consumer: read the tail slot if the producer published one.
    fn pop(&self, read: impl FnOnce(&T)) -> bool {
        let n = self.capacity();
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail == head {
            return false;
        }
        // SAFETY: the producer published this slot with `Release` and will not
        // touch it again until `tail` is advanced below.
        let slot = unsafe { &*self.slots[tail % n].get() };
        read(slot);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        true
    }

    fn is_empty(&self) -> bool {
        self.head.load(Ordering::Relaxed) == self.tail.load(Ordering::Relaxed)
    }
}

/// One PCM stage: the ring, the counters, the format the taps reported, and the
/// shared control the drainer reads.
struct PcmStage {
    name: &'static str,
    ring: Ring<Vec<f32>>,
    dropped: AtomicU64,
    capped: AtomicU64,
    bytes: AtomicU64,
    rate: AtomicU32,
    channels: AtomicU16,
    /// Set once by the drainer's owner; read by the drainer.
    stop: Arc<AtomicBool>,
    /// The disk cap and the shared byte counter the drainer checks.
    max_bytes: u64,
}

impl PcmStage {
    fn new(name: &'static str, stop: Arc<AtomicBool>, max_bytes: u64) -> Self {
        Self {
            name,
            ring: Ring::new(RING_BLOCKS, || Vec::with_capacity(BLOCK_MAX)),
            dropped: AtomicU64::new(0),
            capped: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            rate: AtomicU32::new(0),
            channels: AtomicU16::new(0),
            stop,
            max_bytes,
        }
    }

    fn tap(&self, samples: &[f32], rate: u32, channels: u16) {
        if samples.is_empty() {
            return;
        }
        self.rate.store(rate, Ordering::Relaxed);
        self.channels.store(channels, Ordering::Relaxed);
        let ok = self.ring.push(|slot| {
            slot.clear();
            slot.extend_from_slice(samples);
        });
        if !ok {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The wire tap: received RTP payloads, each as `seq u64 | rtp u64 | len u32 |
/// payload`.
struct RtpStage {
    ring: Ring<Vec<u8>>,
    dropped: AtomicU64,
    bytes: AtomicU64,
    packets: AtomicU64,
    stop: Arc<AtomicBool>,
}

impl RtpStage {
    fn new(stop: Arc<AtomicBool>) -> Self {
        Self {
            ring: Ring::new(RTP_BLOCKS, || Vec::with_capacity(RTP_MAX)),
            dropped: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            packets: AtomicU64::new(0),
            stop,
        }
    }

    fn tap(&self, seq: u64, rtp: u64, payload: &[u8]) {
        if payload.is_empty() {
            return;
        }
        let ok = self.ring.push(|slot| {
            slot.clear();
            slot.extend_from_slice(&seq.to_le_bytes());
            slot.extend_from_slice(&rtp.to_le_bytes());
            slot.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            slot.extend_from_slice(payload);
        });
        if ok {
            self.packets.fetch_add(1, Ordering::Relaxed);
        } else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// What one stage recorded, for the meta file and the log line.
#[derive(Clone, Debug, Default)]
pub struct StageSummary {
    pub name: &'static str,
    pub samples: u64,
    pub bytes: u64,
    pub seconds: f64,
    pub rate: u32,
    pub channels: u16,
    pub dropped_blocks: u64,
    pub capped_blocks: u64,
}

/// What the whole run recorded.
#[derive(Clone, Debug, Default)]
pub struct RecordSummary {
    pub dir: PathBuf,
    pub stages: Vec<StageSummary>,
    pub rtp_packets: u64,
    pub rtp_dropped: u64,
    pub reference_samples: u64,
}

struct Inner {
    dir: PathBuf,
    stages: Vec<Arc<PcmStage>>,
    rtp: Arc<RtpStage>,
    stop: Arc<AtomicBool>,
    handles: Mutex<Vec<JoinHandle<()>>>,
    /// `finish` runs at most once: normally from the media thread's way out, and
    /// on the measurement exit path (`process::exit` from the probe) from the
    /// exit hook instead. Whichever wins stores the summary here for the other.
    finished: AtomicBool,
    summary: Mutex<Option<RecordSummary>>,
}

/// The recorder that should be finalized when the process exits abruptly
/// (measurement mode calls `std::process::exit`, which runs neither destructors
/// nor the media thread's tail). Registered by the app when it turns record mode
/// on, taken by [`finish_on_exit`].
static EXIT_HOOK: Mutex<Option<Recorder>> = Mutex::new(None);

/// An action to run when the process is ending abruptly, **before** the
/// recorder's own finalizer. The app registers the meeting's stop so a Ctrl-C
/// closes the camera instead of leaving the device open for the OS to reclaim
/// (the SIGINT arm of F8); record mode keeps using [`install_exit_hook`] for its
/// taps. One slot, replaced on a new registration, so a meeting that restarts
/// does not accumulate stops.
static EXIT_ACTION: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);

/// Register `action` to run from [`finish_on_exit`], replacing any earlier one.
/// Passing an action also arms the signal guard, since the point of registering
/// is to be reached on Ctrl-C.
pub fn set_exit_action(action: Box<dyn Fn() + Send + 'static>) {
    *EXIT_ACTION.lock().unwrap_or_else(|e| e.into_inner()) = Some(action);
    signal_guard::install();
}

/// Arm the SIGINT/SIGTERM guard without registering an action, for a caller that
/// only needs the process to leave through [`finish_on_exit`] on a signal.
pub fn arm_signal_guard() {
    signal_guard::install();
}

/// Register `r` to be finished by [`finish_on_exit`]. Replaces any earlier one.
pub fn install_exit_hook(r: Recorder) {
    *EXIT_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
    // A terminal Ctrl-C (or `timeout`'s SIGTERM) is the ordinary way a
    // measurement ends, and the default action kills the process before the
    // media thread's tail can call `finish` — so the taps are on disk but the
    // `tap.drops.txt` that says how many blocks they lost is not. Arm the
    // self-pipe that turns those signals into an ordinary `finish`.
    signal_guard::install();
}

/// Finish the registered recorder, if any. Safe before an abrupt exit and safe
/// to call when the media thread already finished: `finish` is idempotent.
pub fn finish_on_exit() {
    // The registered action first: it stops the media thread and waits, bounded,
    // for the camera to close, which must happen before the process goes away.
    if let Some(action) = EXIT_ACTION.lock().unwrap_or_else(|e| e.into_inner()).take() {
        action();
    }
    let r = EXIT_HOOK.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(r) = r {
        let s = r.finish();
        eprintln!(
            "record: finalized on exit: {} stage taps, {} RTP packets, {} reference samples",
            s.stages.len(),
            s.rtp_packets,
            s.reference_samples
        );
    }
}

/// Set once so two recorders in one process install one handler, not two.
///
/// Unix and Windows only: each installs a process-wide interruption guard (the
/// unix self-pipe, the Windows console control handler), and only those two
/// builds use the flag. A bare `cfg(not(any(unix, windows)))` build has no
/// handler and would otherwise carry it as dead code.
#[cfg(any(unix, windows))]
static SIGNAL_GUARD_ARMED: AtomicBool = AtomicBool::new(false);

/// Turn SIGINT/SIGTERM into a normal [`finish_on_exit`] instead of an
/// unfinalized kill.
///
/// The handler itself only writes one byte to a pipe — the one piece of work
/// that is async-signal-safe. A waiter thread reads that byte and runs the
/// ordinary `finish`, which locks and joins threads and must never run inside a
/// signal handler. Windows reaches the same `finish_on_exit` through its own
/// console control handler ([`signal_guard`] under `cfg(windows)`); a build that
/// is neither unix nor Windows has no interruption hook and keeps the old
/// behaviour.
#[cfg(unix)]
mod signal_guard {
    use super::{SIGNAL_GUARD_ARMED, finish_on_exit};
    use std::sync::atomic::{AtomicI32, Ordering};

    static PIPE_W: AtomicI32 = AtomicI32::new(-1);

    // Declared here rather than pulled from `libc`: `record` is compiled without
    // the `audio-device`/`camera-v4l` features too, where `libc` is not a
    // dependency, and these three calls are stable Linux ABI.
    unsafe extern "C" {
        fn pipe(fds: *mut i32) -> i32;
        fn read(fd: i32, buf: *mut core::ffi::c_void, count: usize) -> isize;
        fn write(fd: i32, buf: *const core::ffi::c_void, count: usize) -> isize;
        fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
    }

    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;

    extern "C" fn on_signal(_: i32) {
        let fd = PIPE_W.load(Ordering::Relaxed);
        if fd >= 0 {
            let b = 1u8;
            // SAFETY: `write` to a pipe is async-signal-safe, and the read end
            // stays open for the life of the process.
            unsafe { write(fd, &b as *const u8 as *const core::ffi::c_void, 1) };
        }
    }

    pub fn install() {
        if SIGNAL_GUARD_ARMED.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut fds = [0i32; 2];
        // SAFETY: `fds` is the two-element array `pipe` fills.
        if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
            return;
        }
        PIPE_W.store(fds[1], Ordering::Release);
        let read_fd = fds[0];
        let _ = std::thread::Builder::new()
            .name("zr-rec-signal".into())
            .spawn(move || {
                let mut b = [0u8; 1];
                // Blocks until the handler writes; EINTR is retried, EOF exits.
                loop {
                    // SAFETY: `read_fd` is the pipe's read end.
                    let n = unsafe { read(read_fd, b.as_mut_ptr() as *mut core::ffi::c_void, 1) };
                    if n > 0 {
                        break;
                    }
                    if n == 0 {
                        break;
                    }
                }
                finish_on_exit();
                std::process::exit(130);
            });
        // SAFETY: `on_signal` has the `extern "C" fn(i32)` shape `signal` wants.
        unsafe {
            signal(SIGINT, on_signal);
            signal(SIGTERM, on_signal);
        }
    }
}

#[cfg(windows)]
mod signal_guard {
    use super::{SIGNAL_GUARD_ARMED, finish_on_exit};
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::Foundation::TRUE;
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;

    /// Runs on a thread the console subsystem creates when the process receives
    /// Ctrl-C, Ctrl-Break, a console close, a logoff or a shutdown.
    ///
    /// A console control handler is a normal thread context — the system makes
    /// the thread — not a POSIX async-signal context, so it may run the ordinary
    /// [`finish_on_exit`] directly; there is no self-pipe here because there is
    /// no signal-handler restriction to work around. `finish_on_exit` is
    /// idempotent, so a second Ctrl-C while the first is still closing the camera
    /// cannot finalize twice; the exit below ends the process either way.
    unsafe extern "system" fn on_ctrl(_ctrl_type: u32) -> i32 {
        finish_on_exit();
        std::process::exit(130);
    }

    pub fn install() {
        if SIGNAL_GUARD_ARMED.swap(true, Ordering::AcqRel) {
            return;
        }
        // SAFETY: `on_ctrl` has the `PHANDLER_ROUTINE` shape the call expects,
        // and the guard above registers it at most once per process.
        unsafe { SetConsoleCtrlHandler(Some(on_ctrl), TRUE) };
    }
}

#[cfg(not(any(unix, windows)))]
mod signal_guard {
    pub fn install() {}
}

/// A handle to the recorder. Cheap to clone (one `Arc`); the pipeline holds a
/// clone and the media thread keeps the original so it can [`Recorder::finish`]
/// once on the way out.
#[derive(Clone)]
pub struct Recorder {
    inner: Arc<Inner>,
}

impl Recorder {
    /// The recorder if `OPENROOM_RECORD` is set to a truthy value, else `None`.
    ///
    /// Output goes to `OPENROOM_RECORD_DIR`, or `openroom-ear/rec-<epoch-seconds>` beside the
    /// running process (the run scripts set `OPENROOM_RECORD_DIR` to a readable stamp).
    pub fn from_env() -> Option<Recorder> {
        if !truthy(&std::env::var("OPENROOM_RECORD").unwrap_or_default()) {
            return None;
        }
        let dir = std::env::var("OPENROOM_RECORD_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                let secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                PathBuf::from("openroom-ear").join(format!("rec-{secs}"))
            });
        let max_bytes = std::env::var("OPENROOM_RECORD_MAX_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|m| *m > 0)
            .unwrap_or(DEFAULT_MAX_MB)
            * 1024
            * 1024;
        match Recorder::create(dir, max_bytes) {
            Ok(r) => Some(r),
            Err(e) => {
                eprintln!("record: could not start (OPENROOM_RECORD set): {e}");
                None
            }
        }
    }

    /// Start the recorder writing into `dir`. Fails if the directory cannot be
    /// created; the caller logs and continues without taps.
    pub fn create(dir: PathBuf, max_bytes: u64) -> std::io::Result<Recorder> {
        std::fs::create_dir_all(&dir)?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut handles = Vec::new();
        let mut stages = Vec::new();
        for name in ["decode", "jitter", "mix", "device", "send"] {
            let stage = Arc::new(PcmStage::new(name, Arc::clone(&stop), max_bytes));
            let path = dir.join(format!("tap.{name}.f32"));
            handles.push(spawn_pcm_drainer(Arc::clone(&stage), path));
            stages.push(stage);
        }
        let rtp = Arc::new(RtpStage::new(Arc::clone(&stop)));
        handles.push(spawn_rtp_drainer(Arc::clone(&rtp), dir.join("tap.rtp.bin")));

        Ok(Recorder {
            inner: Arc::new(Inner {
                dir,
                stages,
                rtp,
                stop,
                handles: Mutex::new(handles),
                finished: AtomicBool::new(false),
                summary: Mutex::new(None),
            }),
        })
    }

    /// The output directory, for the log line.
    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }

    pub fn tap_decode(&self, samples: &[f32], rate: u32, channels: u16) {
        self.stage("decode").tap(samples, rate, channels);
    }

    pub fn tap_jitter(&self, samples: &[f32], rate: u32, channels: u16) {
        self.stage("jitter").tap(samples, rate, channels);
    }

    pub fn tap_mix(&self, samples: &[f32], rate: u32, channels: u16) {
        self.stage("mix").tap(samples, rate, channels);
    }

    pub fn tap_device(&self, samples: &[f32], rate: u32, channels: u16) {
        self.stage("device").tap(samples, rate, channels);
    }

    /// The send path's pre-encode signal: what the microphone path fed the Opus
    /// encoder, 48 kHz mono, one block per 20 ms frame. Silence while muted, so
    /// the recording shows what the far end actually received. Present so the
    /// sender can be judged from its own side in the ear round; every stage is
    /// created whether or not it is tapped.
    pub fn tap_send(&self, samples: &[f32], rate: u32, channels: u16) {
        self.stage("send").tap(samples, rate, channels);
    }

    pub fn tap_rtp(&self, seq: u64, rtp: u64, payload: &[u8]) {
        self.inner.rtp.tap(seq, rtp, payload);
    }

    fn stage(&self, name: &str) -> &PcmStage {
        self.inner
            .stages
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.as_ref())
            .expect("every stage is created in `create`")
    }

    /// Stop the drainers, write the drops file, and decode the captured RTP
    /// packets with a fresh decoder into `tap.reference.f32`. Called once, on
    /// the media thread's way out.
    pub fn finish(&self) -> RecordSummary {
        // Idempotent: the media thread's tail and the abrupt-exit hook may both
        // reach here. Only the first does the work; the second returns its result.
        if self.inner.finished.swap(true, Ordering::AcqRel) {
            return self
                .inner
                .summary
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .unwrap_or_default();
        }
        self.inner.stop.store(true, Ordering::Release);
        let handles = std::mem::take(&mut *self.inner.handles.lock().unwrap());
        for h in handles {
            let _ = h.join();
        }

        let mut stages = Vec::new();
        for s in &self.inner.stages {
            let bytes = s.bytes.load(Ordering::Relaxed);
            let rate = s.rate.load(Ordering::Relaxed);
            let channels = s.channels.load(Ordering::Relaxed);
            let frames = if channels == 0 {
                0
            } else {
                bytes / 4 / u64::from(channels)
            };
            stages.push(StageSummary {
                name: s.name,
                samples: bytes / 4,
                bytes,
                seconds: if rate == 0 {
                    0.0
                } else {
                    frames as f64 / f64::from(rate)
                },
                rate,
                channels,
                dropped_blocks: s.dropped.load(Ordering::Relaxed),
                capped_blocks: s.capped.load(Ordering::Relaxed),
            });
        }
        let rtp_packets = self.inner.rtp.packets.load(Ordering::Relaxed);
        let rtp_dropped = self.inner.rtp.dropped.load(Ordering::Relaxed);

        // The offline reference: decode the captured payloads with a fresh
        // decoder, no jitter buffer, no concealment, no reset. A decode error is
        // skipped, not fatal.
        let reference_samples = match decode_reference(&self.inner.dir) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("record: offline reference decode failed: {e}");
                0
            }
        };

        let summary = RecordSummary {
            dir: self.inner.dir.clone(),
            stages,
            rtp_packets,
            rtp_dropped,
            reference_samples,
        };
        let _ = write_meta(&summary);
        *self.inner.summary.lock().unwrap_or_else(|e| e.into_inner()) = Some(summary.clone());
        summary
    }
}

/// A drainer: pop blocks and append them to `path` as little-endian f32.
fn spawn_pcm_drainer(stage: Arc<PcmStage>, path: PathBuf) -> JoinHandle<()> {
    thread::Builder::new()
        .name(format!("zr-rec-{}", stage.name))
        .spawn(move || {
            let mut writer = match File::create(&path) {
                Ok(f) => BufWriter::new(f),
                Err(e) => {
                    eprintln!("record: {}: {e}", path.display());
                    return;
                }
            };
            let mut buf: Vec<u8> = Vec::with_capacity(BLOCK_MAX * 4);
            loop {
                let mut wrote = false;
                while stage.ring.pop(|block| {
                    if stage.bytes.load(Ordering::Relaxed) >= stage.max_bytes {
                        stage.capped.fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                    buf.clear();
                    for v in block.iter() {
                        buf.extend_from_slice(&v.to_le_bytes());
                    }
                    if writer.write_all(&buf).is_err() {
                        return;
                    }
                    stage.bytes.fetch_add(buf.len() as u64, Ordering::Relaxed);
                }) {
                    wrote = true;
                }
                if wrote {
                    let _ = writer.flush();
                }
                if stage.stop.load(Ordering::Acquire) && stage.ring.is_empty() {
                    break;
                }
                if !wrote {
                    thread::sleep(Duration::from_micros(200));
                }
            }
            let _ = writer.flush();
        })
        .expect("spawn recorder drainer")
}

/// A drainer for the RTP records: the slot bytes are already the 20-byte header
/// plus the payload, so they are appended verbatim.
fn spawn_rtp_drainer(rtp: Arc<RtpStage>, path: PathBuf) -> JoinHandle<()> {
    thread::Builder::new()
        .name("zr-rec-rtp".to_string())
        .spawn(move || {
            let mut writer = match File::create(&path) {
                Ok(f) => BufWriter::new(f),
                Err(e) => {
                    eprintln!("record: {}: {e}", path.display());
                    return;
                }
            };
            loop {
                let mut wrote = false;
                while rtp.ring.pop(|rec| {
                    if writer.write_all(rec).is_err() {
                        return;
                    }
                    rtp.bytes.fetch_add(rec.len() as u64, Ordering::Relaxed);
                }) {
                    wrote = true;
                }
                if wrote {
                    let _ = writer.flush();
                }
                if rtp.stop.load(Ordering::Acquire) && rtp.ring.is_empty() {
                    break;
                }
                if !wrote {
                    thread::sleep(Duration::from_micros(200));
                }
            }
            let _ = writer.flush();
        })
        .expect("spawn recorder rtp drainer")
}

/// Decode every captured RTP record with a fresh decoder, appending mono f32 at
/// 48 kHz to `tap.reference.f32`. Returns the number of samples written.
///
/// The record format is `seq u64 | rtp u64 | len u32 | payload`, little-endian.
/// A truncated tail (a killed process mid-write) is ignored rather than fatal.
fn decode_reference(dir: &Path) -> std::io::Result<u64> {
    let path = dir.join("tap.rtp.bin");
    let data = match std::fs::read(&path) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut decoder = OpusPure::new(OPUS_RATE, 1)
        .map_err(|e| std::io::Error::other(format!("reference decoder: {e:?}")))?;
    let mut pcm = Pcm::new(OPUS_RATE, 1);
    let mut writer = BufWriter::new(File::create(dir.join("tap.reference.f32"))?);
    let mut buf: Vec<u8> = Vec::with_capacity(BLOCK_MAX * 4);
    let mut written: u64 = 0;
    let mut i = 0usize;
    while i + 20 <= data.len() {
        let len =
            u32::from_le_bytes([data[i + 16], data[i + 17], data[i + 18], data[i + 19]]) as usize;
        let start = i + 20;
        let end = start + len;
        if end > data.len() {
            break;
        }
        let payload = &data[start..end];
        if !payload.is_empty()
            && let Ok(n) = decoder.decode(payload, &mut pcm)
            && n > 0
        {
            buf.clear();
            for v in pcm.samples.iter().take(n) {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            writer.write_all(&buf)?;
            written += n as u64;
        }
        i = end;
    }
    writer.flush()?;
    Ok(written)
}

/// `tap.drops.txt`: the per-stage record, and the counts that make the tap's
/// cost checkable.
pub fn write_meta(summary: &RecordSummary) -> std::io::Result<()> {
    let mut out = String::from(
        "# stage           samples        bytes     seconds   rate  ch   dropped   capped\n",
    );
    for s in &summary.stages {
        out.push_str(&format!(
            "{:<14} {:>10} {:>12} {:>10.1} {:>6} {:>3} {:>9} {:>8}\n",
            format!("tap.{}", s.name),
            s.samples,
            s.bytes,
            s.seconds,
            s.rate,
            s.channels,
            s.dropped_blocks,
            s.capped_blocks,
        ));
    }
    out.push_str(&format!(
        "tap.rtp        packets={} dropped={}\n",
        summary.rtp_packets, summary.rtp_dropped
    ));
    out.push_str(&format!(
        "tap.reference  samples={}  (offline decode, fresh decoder, no pipeline)\n",
        summary.reference_samples
    ));
    std::fs::write(summary.dir.join("tap.drops.txt"), out)
}

fn truthy(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "true" | "yes"
    )
}

/// Encode a known 440 Hz tone as Opus so a test can exercise the reference
/// decode and the RTP record format without a live session.
#[cfg(test)]
fn tone_packets(frames: usize) -> Vec<(u64, u64, Vec<u8>)> {
    use opus_pure::{Application, OpusEncoder};
    let mut enc = OpusEncoder::new(OPUS_RATE as i32, 1, Application::Audio).expect("encoder");
    let mut out = Vec::new();
    let per = OPUS_RATE as usize / 50; // 20 ms
    let mut packet = vec![0u8; 4096];
    for (seq, _) in (0..(frames / per).max(1)).enumerate() {
        let seq = seq as u64;
        let rtp = seq * per as u64;
        let samples: Vec<f32> = (0..per)
            .map(|i| {
                let t = (seq as usize * per + i) as f32 / OPUS_RATE as f32;
                (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.3
            })
            .collect();
        let n = enc.encode(&samples, per, &mut packet).expect("encode");
        out.push((seq, rtp, packet[..n].to_vec()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zr-rec-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_ring_is_fifo_and_reports_full() {
        let ring: Ring<Vec<f32>> = Ring::new(2, Vec::new);
        assert!(ring.push(|s| s.extend_from_slice(&[1.0, 2.0])));
        assert!(ring.push(|s| s.extend_from_slice(&[3.0, 4.0])));
        assert!(
            !ring.push(|s| s.extend_from_slice(&[5.0])),
            "full ring must refuse rather than overwrite"
        );
        let mut got = Vec::new();
        assert!(ring.pop(|s| got.extend_from_slice(s)));
        assert!(ring.pop(|s| got.extend_from_slice(s)));
        assert!(!ring.pop(|_| {}));
        assert_eq!(got, vec![1.0, 2.0, 3.0, 4.0]);
        assert!(ring.push(|s| s.extend_from_slice(&[6.0])));
    }

    #[test]
    fn a_full_tap_counts_a_drop_instead_of_blocking() {
        // No drainer runs here, so once the ring is full every push is a drop.
        let stage = PcmStage::new("decode", Arc::new(AtomicBool::new(false)), 1 << 20);
        let block = vec![0.0f32; 960];
        for _ in 0..(RING_BLOCKS * 2) {
            stage.tap(&block, OPUS_RATE, 1);
        }
        assert_eq!(stage.ring.head.load(Ordering::Relaxed), RING_BLOCKS);
        assert_eq!(stage.dropped.load(Ordering::Relaxed), RING_BLOCKS as u64);
    }

    #[test]
    fn recording_lands_the_stage_files_and_the_meta() {
        let dir = tmp_dir("stages");
        let rec = Recorder::create(dir.clone(), 8 * 1024 * 1024).unwrap();
        for _ in 0..3 {
            rec.tap_decode(&[0.1, 0.2], OPUS_RATE, 1);
            rec.tap_jitter(&[0.3, 0.4], OPUS_RATE, 1);
            rec.tap_mix(&[0.5, 0.6, 0.7, 0.8], 48_000, 2);
            rec.tap_device(&[0.5, 0.6, 0.7, 0.8], 48_000, 2);
        }
        let s = rec.finish();
        let decode = std::fs::read(dir.join("tap.decode.f32")).unwrap();
        assert_eq!(decode.len(), 3 * 2 * 4, "three 2-sample blocks of f32");
        let mix = std::fs::read(dir.join("tap.mix.f32")).unwrap();
        assert_eq!(mix.len(), 3 * 4 * 4);
        assert_eq!(std::fs::read(dir.join("tap.device.f32")).unwrap(), mix);
        let drops = std::fs::read_to_string(dir.join("tap.drops.txt")).unwrap();
        assert!(drops.contains("tap.decode"));
        assert!(drops.contains("dropped"));
        let stage = s.stages.iter().find(|s| s.name == "decode").unwrap();
        assert_eq!(stage.dropped_blocks, 0);
        assert_eq!(stage.rate, OPUS_RATE);
        assert_eq!(stage.channels, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_offline_reference_decodes_the_captured_packets() {
        let dir = tmp_dir("ref");
        let rec = Recorder::create(dir.clone(), 8 * 1024 * 1024).unwrap();
        let packets = tone_packets(OPUS_RATE as usize / 2); // 500 ms
        for (seq, rtp, payload) in &packets {
            rec.tap_rtp(*seq, *rtp, payload);
        }
        let s = rec.finish();
        assert_eq!(s.rtp_packets, packets.len() as u64);
        let reference = std::fs::read(dir.join("tap.reference.f32")).unwrap();
        let samples = reference.len() / 4;
        assert_eq!(samples, OPUS_RATE as usize / 2, "500 ms at 48 kHz");
        assert_eq!(s.reference_samples, samples as u64);
        // The decoded tone is not silence: this is the codec, not the pipeline.
        let peak = reference
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c).abs())
            .fold(0.0f32, f32::max);
        assert!(
            peak > 0.1,
            "the reference decode should carry the tone, peak={peak}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finish_is_idempotent_so_the_exit_hook_can_run_after_the_media_thread() {
        // The measurement path exits via `process::exit`, so the recorder is
        // finalized by the exit hook; a normal run finalizes on the media
        // thread's way out. Both may reach `finish`, and only the first may do
        // the work — the second must return the same summary, not re-decode.
        let dir = tmp_dir("idem");
        let rec = Recorder::create(dir.clone(), 8 * 1024 * 1024).unwrap();
        let packets = tone_packets(OPUS_RATE as usize / 4); // 250 ms
        for (seq, rtp, payload) in &packets {
            rec.tap_rtp(*seq, *rtp, payload);
        }
        rec.tap_decode(&[0.1, 0.2], OPUS_RATE, 1);
        let first = rec.finish();
        let second = rec.finish();
        assert_eq!(first.rtp_packets, second.rtp_packets);
        assert_eq!(first.reference_samples, second.reference_samples);
        assert_eq!(first.stages.len(), second.stages.len());
        let reference = std::fs::read(dir.join("tap.reference.f32")).unwrap();
        assert_eq!(reference.len() / 4, first.reference_samples as usize);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
