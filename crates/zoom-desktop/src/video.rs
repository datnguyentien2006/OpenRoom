//! The video send path: the camera's latest frame -> two H.264 simulcast layers
//! -> the session thread that owns the wire.
//!
//! This thread exists for one reason: the encode must not share a thread with
//! the microphone. H.264 encoding of a 360p layer costs milliseconds; a stall or
//! a scheduling hiccup here is a dropped *video* frame, and the audio path on
//! `zr-audio-send` never waits on it. The two threads meet at one bounded
//! channel: this side `try_send`s encoded access units, the session thread
//! drains them *after* it has written the microphone's frame for that tick, so a
//! full video queue can only ever cost video.
//!
//! # The layers and the governor
//!
//! [`Simulcast`] owns the two encoders and the [`EncodeGovernor`]. The camera's
//! 640x360 frame is the `h` layer unchanged and the `q` layer by nearest-neighbour
//! scaling; a host that cannot encode both inside a frame interval sheds `h`
//! (then halves the rate) rather than queueing behind work it cannot finish.
//!
//! # PLI without a call into the codec
//!
//! A receiver's keyframe request arrives on the session thread (str0m), which
//! folds it into a shared two-bit mask. This thread takes the mask once per
//! frame, rate-limits it through [`KeyframeDebounce`] (300 ms per layer), and
//! forces an IDR on the layer asked for. The session thread never touches an
//! encoder; this thread never touches the socket.
//!
//! # Off means silent, not stale
//!
//! The camera publishes "generation" with every frame. This thread only encodes
//! when the generation advances, and not at all while the camera is `Off`,
//! `Lost` or `Retrying` — so a camera toggle stops video packets (the SFU has
//! nothing to forward) while audio continues on its own thread. On resume the
//! first new frame is encoded fresh; nothing from before the gap is re-sent.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use zoom_client_media::camera_supervisor::{CameraState, FrameReader};
use zoom_client_media::governor::Stage;
use zoom_client_media::send::VideoPacket;
use zoom_client_media::simulcast::{KeyframeDebounce, Layer, Simulcast, VideoConfig};

/// How many encoded access units may wait for the session thread. Four frames
/// of two layers: beyond that the session thread is not draining, and a stale
/// video frame is worth less than the memory.
pub const VIDEO_QUEUE_CAP: usize = 8;

/// The video send rate. ADR-0020's grid rate, the same rate the camera runs at,
/// so one camera frame is one encoded frame at each layer.
pub const VIDEO_FPS: u32 = 30;

/// How often the video path writes its stats line. Short enough that a two-minute
/// manual check shows the governor and the encode cost, long enough not to bloat
/// a meeting log.
const LOG_EVERY: Duration = Duration::from_secs(10);

/// The counters this thread publishes for the meeting log (and the UI, if it ever
/// grows a video panel). Atomics because the owner reads them without joining.
#[derive(Default)]
struct Shared {
    frames: AtomicU64,
    q_us_sum: AtomicU64,
    h_us_sum: AtomicU64,
    q_us_last: AtomicU64,
    h_us_last: AtomicU64,
    stage: AtomicU64,
    demotions: AtomicU64,
    promotions: AtomicU64,
    governor_ema_us: AtomicU64,
    budget_us: AtomicU64,
    encode_errors: AtomicU64,
    governor_skips: AtomicU64,
    queue_dropped: AtomicU64,
    pli_requests: AtomicU64,
    pli_suppressed: AtomicU64,
    pli_keyframes: AtomicU64,
    /// Admitted requests dropped without an IDR: the thread ended with them
    /// still outstanding. (When PLI honouring is off the mask is drained
    /// without being counted, so nothing lands here.)
    pli_ignored: AtomicU64,
    /// Admitted requests currently outstanding, the bits in the thread's
    /// `force` mask. Exposed so the accounting closes exactly:
    /// `requests == keyframes + suppressed + ignored + pending`.
    pli_pending: AtomicU64,
    pli_to_keyframe_us_last: AtomicU64,
    pli_to_keyframe_us_max: AtomicU64,
    camera_off_frames: AtomicU64,
}

/// A snapshot of the video send path, for the log line and a test.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VideoStats {
    pub frames: u64,
    pub q_encode_ms_avg: f64,
    pub h_encode_ms_avg: f64,
    pub q_encode_ms_last: f64,
    pub h_encode_ms_last: f64,
    pub stage: Stage,
    pub demotions: u64,
    pub promotions: u64,
    pub governor_ema_ms: f64,
    pub budget_ms: f64,
    pub encode_errors: u64,
    pub governor_skips: u64,
    pub queue_dropped: u64,
    pub pli_requests: u64,
    pub pli_suppressed: u64,
    pub pli_keyframes: u64,
    pub pli_ignored: u64,
    pub pli_pending: u64,
    pub pli_to_keyframe_ms_last: f64,
    pub pli_to_keyframe_ms_max: f64,
    pub camera_off_frames: u64,
}

impl Shared {
    fn snapshot(&self) -> VideoStats {
        let frames = self.frames.load(Ordering::Relaxed);
        let q_sum = self.q_us_sum.load(Ordering::Relaxed);
        let h_sum = self.h_us_sum.load(Ordering::Relaxed);
        let per = frames.max(1) as f64;
        VideoStats {
            frames,
            q_encode_ms_avg: q_sum as f64 / per / 1000.0,
            h_encode_ms_avg: h_sum as f64 / per / 1000.0,
            q_encode_ms_last: self.q_us_last.load(Ordering::Relaxed) as f64 / 1000.0,
            h_encode_ms_last: self.h_us_last.load(Ordering::Relaxed) as f64 / 1000.0,
            stage: stage_of(self.stage.load(Ordering::Relaxed)),
            demotions: self.demotions.load(Ordering::Relaxed),
            promotions: self.promotions.load(Ordering::Relaxed),
            governor_ema_ms: self.governor_ema_us.load(Ordering::Relaxed) as f64 / 1000.0,
            budget_ms: self.budget_us.load(Ordering::Relaxed) as f64 / 1000.0,
            encode_errors: self.encode_errors.load(Ordering::Relaxed),
            governor_skips: self.governor_skips.load(Ordering::Relaxed),
            queue_dropped: self.queue_dropped.load(Ordering::Relaxed),
            pli_requests: self.pli_requests.load(Ordering::Relaxed),
            pli_suppressed: self.pli_suppressed.load(Ordering::Relaxed),
            pli_keyframes: self.pli_keyframes.load(Ordering::Relaxed),
            pli_ignored: self.pli_ignored.load(Ordering::Relaxed),
            pli_pending: self.pli_pending.load(Ordering::Relaxed),
            pli_to_keyframe_ms_last: self.pli_to_keyframe_us_last.load(Ordering::Relaxed) as f64
                / 1000.0,
            pli_to_keyframe_ms_max: self.pli_to_keyframe_us_max.load(Ordering::Relaxed) as f64
                / 1000.0,
            camera_off_frames: self.camera_off_frames.load(Ordering::Relaxed),
        }
    }
}

/// The stage as the small integer the atomics carry.
fn stage_code(stage: Stage) -> u64 {
    match stage {
        Stage::Full => 0,
        Stage::HighShed => 1,
        Stage::LowFrameRate => 2,
    }
}

fn stage_of(code: u64) -> Stage {
    match code {
        0 => Stage::Full,
        1 => Stage::HighShed,
        _ => Stage::LowFrameRate,
    }
}

/// The newest camera frame this client is encoding, for its own self-view.
///
/// The carrier is the local screen share's [`PreviewFrame`](crate::screen::PreviewFrame) —
/// a generation and the frame — so the UI reads both local pictures the same
/// way. The video encode thread publishes here with `try_lock`, so a UI that is
/// mid-frame (cloning the `Arc`) skips one write instead of stalling the 30 fps
/// encode; the same thread and the media loop both empty it when the camera
/// stops producing. The frame is shared by `Arc`, never copied, so the bytes
/// OpenH264 reads on the wire path are never touched.
pub type CameraPreviewSlot = Arc<std::sync::Mutex<Option<crate::screen::PreviewFrame>>>;

/// Publish `frame` as the newest self-view, without blocking.
///
/// `try_lock` only: a contended slot drops this write and the next frame wins.
/// Returns whether the write landed, which is what the unit test pins. The
/// frame is shared by reference — `Arc::clone` of the same allocation the
/// encoder is about to consume — so the outbound picture is provably untouched.
pub(crate) fn publish_camera_preview(
    slot: &CameraPreviewSlot,
    generation: u64,
    frame: &Arc<zoom_client_media::frame::YuvFrame>,
) -> bool {
    match slot.try_lock() {
        Ok(mut held) => {
            *held = Some(crate::screen::PreviewFrame {
                generation,
                frame: Arc::clone(frame),
            });
            true
        }
        Err(_) => false,
    }
}

/// Empty the self-view slot: the camera is not producing, so the UI must drop
/// the last picture rather than freeze it. Clearing across a poisoned lock is
/// deliberate — a UI thread that panicked mid-clone must not leave a stale
/// frame stuck on the grid for the rest of the meeting.
///
/// Both the media loop and the encode thread call this. The media loop clears
/// on the state *transition*; the encode thread clears on every interval it
/// sees the camera not producing, which closes the race where a frame published
/// just after the transition would otherwise stick. A blocking `lock` is fine:
/// the UI holds the slot only for the instant it clones the `Arc`.
pub fn clear_camera_preview(slot: &CameraPreviewSlot) {
    match slot.lock() {
        Ok(mut held) => *held = None,
        Err(poisoned) => *poisoned.into_inner() = None,
    }
}

/// What the video thread needs to start.
pub struct VideoSetup {
    /// The camera's frames, shared read-only; this thread never owns a device.
    pub reader: FrameReader,
    /// The keyframe mask the session thread sets on RTCP PLI/FIR. `Some` of the
    /// same `Arc` the publisher offered its video m-line with.
    pub pli: Arc<AtomicU64>,
    /// Whether PLI is honoured. False is the `-Native` negative control: the
    /// mask still accumulates, but no forced keyframe is produced from it.
    pub honour_pli: bool,
    /// Whether the encode-cost governor may shed the high layer (`ZR_VIDEO_GOVERNOR`).
    /// False encodes both layers on every frame, which is what the wire-path
    /// tests need — the shedding is host-dependent, so a loaded host sheds `h`
    /// for the whole call and a test asserting "both rids" would be measuring
    /// the host. The shedding itself is unit-tested in `governor.rs` and
    /// `simulcast.rs`.
    pub governed: bool,
    /// Where encoded access units go: the session thread's bounded queue.
    pub tx: SyncSender<VideoPacket>,
    /// The local self-view slot: the frame this thread is encoding, published
    /// for the UI before the encode so the person can see themselves.
    pub camera_preview: CameraPreviewSlot,
}

/// A handle to the video send thread.
pub struct VideoSend {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    shared: Arc<Shared>,
}

impl VideoSend {
    /// Start encoding the camera into the session's video queue.
    ///
    /// The encoders are built on the thread, so a host whose H.264 encoder
    /// cannot be created fails here in the background (logged) rather than
    /// failing the meeting: video is best-effort, audio is not.
    pub fn start(setup: VideoSetup) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared::default());
        let worker_stop = Arc::clone(&stop);
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("zr-video-send".into())
            .spawn(move || run(setup, worker_stop, worker_shared))
            .map_err(|e| format!("cannot start the video send thread: {e}"))?;
        Ok(Self {
            stop,
            worker: Some(worker),
            shared,
        })
    }

    /// Ask the thread to stop and wait for it. Bounded by the encoder's own
    /// per-frame work, never by the camera: this thread never pulls a device.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }

    /// The counters, for the monitor line and a test.
    pub fn stats(&self) -> VideoStats {
        self.shared.snapshot()
    }

    /// Whether the thread is still running.
    pub fn is_alive(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| !w.is_finished())
    }
}

impl Drop for VideoSend {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The thread: one encode per new camera frame, at the camera's cadence.
fn run(setup: VideoSetup, stop: Arc<AtomicBool>, shared: Arc<Shared>) {
    let VideoSetup {
        reader,
        pli,
        honour_pli,
        governed,
        tx,
        camera_preview,
    } = setup;

    let mut simulcast = match if governed {
        Simulcast::new(VIDEO_FPS, VideoConfig::default())
    } else {
        Simulcast::ungoverned(VIDEO_FPS, VideoConfig::default())
    } {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "video: cannot build the H.264 encoders; sending no video");
            return;
        }
    };
    let mut debounce = KeyframeDebounce::new();
    let interval = Duration::from_secs_f64(1.0 / f64::from(VIDEO_FPS));
    let start = Instant::now();
    let mut next = start;
    let mut last_generation = 0u64;
    let mut force = 0u64;
    let mut pending_pli: [Option<Instant>; 2] = [None, None];
    let mut last_log = Instant::now();

    tracing::info!(
        fps = VIDEO_FPS,
        honour_pli,
        "video send started: H.264 q(320x180) + h(640x360)"
    );

    while !stop.load(Ordering::Acquire) {
        // The keyframe request seam. `swap(0)` takes and clears it, so one
        // request produces at most one keyframe and never a storm. Every bit
        // that arrives is accounted exactly once — honoured by an IDR,
        // suppressed by the debounce, or coalesced into a request already in
        // flight (leaving it outstanding, `pli_pending`) — so
        // `requests == keyframes + suppressed + ignored + pending` is a strict
        // invariant and no request disappears.
        if honour_pli {
            let want = pli.swap(0, Ordering::AcqRel);
            if want != 0 {
                let now = Instant::now();
                shared
                    .pli_requests
                    .fetch_add(u64::from(want.count_ones()), Ordering::Relaxed);
                // A bit already outstanding is not a second request: fold it
                // into the suppressed count so the one IDR that follows is not
                // counted against two arrivals.
                let coalesced = want & force;
                let fresh = want & !force;
                let admitted = if fresh == 0 {
                    0
                } else {
                    debounce.admit(fresh, now)
                };
                let suppressed_now = (coalesced | (fresh & !admitted)).count_ones();
                if suppressed_now != 0 {
                    shared
                        .pli_suppressed
                        .fetch_add(u64::from(suppressed_now), Ordering::Relaxed);
                }
                for layer in Layer::ALL {
                    if admitted & layer.bit() != 0 {
                        force |= layer.bit();
                        pending_pli[layer.index()] = Some(now);
                    }
                }
                shared
                    .pli_pending
                    .store(u64::from(force.count_ones()), Ordering::Relaxed);
            }
        } else {
            // The negative control still drains the mask, so it cannot queue up
            // and fire later; it just never becomes a forced keyframe.
            let _ = pli.swap(0, Ordering::AcqRel);
        }

        // Off, Lost and Retrying produce no new picture. Mark the last
        // generation as consumed so a frame published before the gap is not
        // re-encoded when the camera returns.
        //
        // A keyframe request that arrives while the camera is off is *not*
        // stale: the receiver that asked is still waiting for an IDR on that
        // layer, and the SFU holds the route until one arrives, so dropping the
        // request strands it until the 2 s intra period happens to cover the
        // layer. The pending request is therefore kept across the gap and
        // honoured by the first frame after the camera resumes; the
        // request-to-IDR latency it reports then includes the off gap, which is
        // the honest number.
        let state = reader.state();

        // The stats line is written before the state branch so a camera that is
        // off for the whole interval still reports (with `camera=Off`), which is
        // exactly the evidence a camera-off check looks for.
        if last_log.elapsed() >= LOG_EVERY {
            last_log = Instant::now();
            log_send(&shared.snapshot(), state);
        }

        if !matches!(state, CameraState::Running | CameraState::Opening) {
            // The camera is not producing: drop the last self-view frame so a
            // stopped camera shows its name card, never a frozen face. This runs
            // every interval, so it also closes the race where the media loop
            // cleared on the transition and this thread published once more
            // before it observed the state change.
            clear_camera_preview(&camera_preview);
            if let Some((_, generation)) = reader.latest() {
                last_generation = generation.max(last_generation);
            }
            shared.camera_off_frames.fetch_add(1, Ordering::Relaxed);
            next = sleep_to(next, interval);
            continue;
        }

        if let Some((frame, generation)) = reader.latest()
            && generation != last_generation
        {
            last_generation = generation;
            // Publish the frame this thread is about to encode as the local
            // self-view, before the encode. `try_lock`: a UI holding the slot
            // for the instant it clones the `Arc` skips this write and the next
            // frame wins, so the self-view can never add jitter to the wire
            // path. The `Arc` is cloned, not the pixels, so the frame OpenH264
            // reads below is the exact buffer it would have read without this.
            let _ = publish_camera_preview(&camera_preview, generation, &frame);
            // The layers *this* frame was asked to force, so a keyframe can be
            // attributed to the request that caused it and not to the periodic
            // IDR that happens to share the frame.
            let forced_now = force;
            let encoded = simulcast.encode(&frame, force);

            // A request is consumed only when its layer actually produced a
            // keyframe. A layer the governor shed, or one whose picture came
            // back a delta, keeps its bit outstanding and is retried on the
            // next frame instead of vanishing.
            for send in &encoded {
                if send.encoded.keyframe
                    && forced_now & send.layer.bit() != 0
                    && let Some(at) = pending_pli[send.layer.index()].take()
                {
                    force &= !send.layer.bit();
                    let us = at.elapsed().as_micros() as u64;
                    shared.pli_keyframes.fetch_add(1, Ordering::Relaxed);
                    shared.pli_to_keyframe_us_last.store(us, Ordering::Relaxed);
                    shared
                        .pli_to_keyframe_us_max
                        .fetch_max(us, Ordering::Relaxed);
                }
            }
            shared
                .pli_pending
                .store(u64::from(force.count_ones()), Ordering::Relaxed);

            let rtp_ms = start.elapsed().as_millis() as u64;
            for send in encoded {
                let packet = VideoPacket {
                    layer: send.layer,
                    bytes: send.encoded.bytes,
                    rtp_ms,
                    keyframe: send.encoded.keyframe,
                };
                match tx.try_send(packet) {
                    Ok(()) => {}
                    // The session thread is not draining; a stale video frame
                    // is worth less than the memory. The receiver's own loss
                    // detection asks for a keyframe on the far side.
                    Err(TrySendError::Full(_)) => {
                        shared.queue_dropped.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(TrySendError::Disconnected(_)) => return,
                }
            }
            shared.frames.fetch_add(1, Ordering::Relaxed);
            shared.q_us_sum.fetch_add(
                (simulcast.last_encode_ms(Layer::Q) * 1000.0) as u64,
                Ordering::Relaxed,
            );
            shared.h_us_sum.fetch_add(
                (simulcast.last_encode_ms(Layer::H) * 1000.0) as u64,
                Ordering::Relaxed,
            );
            shared.q_us_last.store(
                (simulcast.last_encode_ms(Layer::Q) * 1000.0) as u64,
                Ordering::Relaxed,
            );
            shared.h_us_last.store(
                (simulcast.last_encode_ms(Layer::H) * 1000.0) as u64,
                Ordering::Relaxed,
            );
            shared
                .stage
                .store(stage_code(simulcast.stage()), Ordering::Relaxed);
            shared.governor_ema_us.store(
                (simulcast.governor_ema_ms() * 1000.0) as u64,
                Ordering::Relaxed,
            );
            shared
                .budget_us
                .store((simulcast.budget_ms() * 1000.0) as u64, Ordering::Relaxed);
            shared
                .encode_errors
                .store(simulcast.errors(), Ordering::Relaxed);
            shared
                .governor_skips
                .store(simulcast.skipped(), Ordering::Relaxed);
        }

        if last_log.elapsed() >= LOG_EVERY {
            last_log = Instant::now();
            log_send(&shared.snapshot(), state);
        }

        next = sleep_to(next, interval);
    }

    // Whatever was still outstanding never became an IDR; count it as ignored
    // so the accounting closes on the thread's last read of the counters.
    let outstanding = force.count_ones();
    if outstanding != 0 {
        shared
            .pli_ignored
            .fetch_add(u64::from(outstanding), Ordering::Relaxed);
        shared.pli_pending.store(0, Ordering::Relaxed);
    }

    tracing::info!(
        frames = shared.frames.load(Ordering::Relaxed),
        "video send stopped"
    );
}

/// Sleep until `next`, then advance the cadence by one frame; if the loop fell
/// more than a frame behind, restart the cadence rather than burst-encode.
fn sleep_to(next: Instant, interval: Duration) -> Instant {
    let now = Instant::now();
    if next > now {
        thread::sleep(next - now);
        next + interval
    } else {
        now + interval
    }
}

/// One line per ten seconds: the encode cost of each layer against the frame
/// budget, what the governor allowed, and the PLI round-trip it honoured.
fn log_send(s: &VideoStats, state: CameraState) {
    tracing::info!(
        "video send q_encode_ms_avg={:.2} q_encode_ms_last={:.2} h_encode_ms_avg={:.2} \
h_encode_ms_last={:.2} budget_ms={:.2} governor={} ema_ms={:.2} demotions={} promotions={} \
frames={} skipped={} encode_errors={} queue_dropped={} pli_requests={} pli_suppressed={} \
pli_keyframes={} pli_ignored={} pli_pending={} pli_to_keyframe_ms_last={:.1} \
pli_to_keyframe_ms_max={:.1} camera={:?}",
        s.q_encode_ms_avg,
        s.q_encode_ms_last,
        s.h_encode_ms_avg,
        s.h_encode_ms_last,
        s.budget_ms,
        stage_name(s.stage),
        s.governor_ema_ms,
        s.demotions,
        s.promotions,
        s.frames,
        s.governor_skips,
        s.encode_errors,
        s.queue_dropped,
        s.pli_requests,
        s.pli_suppressed,
        s.pli_keyframes,
        s.pli_ignored,
        s.pli_pending,
        s.pli_to_keyframe_ms_last,
        s.pli_to_keyframe_ms_max,
        state,
    );
}

/// The governor stage as the log spells it.
pub fn stage_name(stage: Stage) -> &'static str {
    match stage {
        Stage::Full => "full",
        Stage::HighShed => "high-shed",
        Stage::LowFrameRate => "low-frame-rate",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, Receiver};

    use zoom_client_media::camera_supervisor::{CameraSupervisor, Params};
    use zoom_client_media::capture::Capture;
    use zoom_client_media::synthetic_send::CounterSource;

    fn a_preview_frame() -> Arc<zoom_client_media::frame::YuvFrame> {
        Arc::new(zoom_client_media::frame::YuvFrame::black(320, 180))
    }

    #[test]
    fn a_contended_self_view_slot_drops_the_write_instead_of_blocking() {
        // The UI holds the slot for the instant it clones the `Arc`. A write that
        // arrived then must be skipped, never waited on: the self-view must not
        // add jitter to the 30 fps encode loop.
        let slot: CameraPreviewSlot = Arc::new(std::sync::Mutex::new(None));
        let frame = a_preview_frame();
        let held = slot.lock().expect("the slot lock");
        assert!(
            !publish_camera_preview(&slot, 1, &frame),
            "a held slot must skip the write, not block on it"
        );
        assert!(
            slot.try_lock().is_err(),
            "the skipped write must leave the held lock untouched"
        );
        drop(held);
        // Once the UI is done, the latest frame lands.
        assert!(publish_camera_preview(&slot, 2, &frame));
        let got = slot
            .lock()
            .expect("the slot lock")
            .clone()
            .expect("a frame");
        assert_eq!(got.generation, 2, "the newest frame must win");
    }

    #[test]
    fn the_self_view_shares_the_encoded_frame_without_copying_or_mutating_it() {
        // The bytes OpenH264 sends must be the exact buffer the self-view shows:
        // the slot clones the `Arc`, never the planes, and never writes into them.
        let slot: CameraPreviewSlot = Arc::new(std::sync::Mutex::new(None));
        let frame = a_preview_frame();
        let before = (*frame).clone();
        assert!(publish_camera_preview(&slot, 7, &frame));
        let got = slot
            .lock()
            .expect("the slot lock")
            .clone()
            .expect("a frame");
        assert!(
            Arc::ptr_eq(&got.frame, &frame),
            "the self-view copied the frame instead of sharing it"
        );
        assert_eq!(
            *got.frame, before,
            "the self-view mutated the frame the encoder reads"
        );
    }

    /// A camera supervisor over the synthetic counter, at test millisecond
    /// timing. The video thread reads it exactly as it reads a real device.
    fn synthetic_camera() -> CameraSupervisor {
        let open: zoom_client_media::camera_supervisor::OpenDevice =
            Box::new(|| Ok(Box::new(CounterSource::new(640, 360, 30, 0x5eed)) as Box<dyn Capture>));
        CameraSupervisor::with_params(
            open,
            Params {
                poll: Duration::from_millis(1),
                ..Params::default()
            },
        )
    }

    /// Wait until `f` holds, or fail after `limit`.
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

    fn drain(rx: &Receiver<VideoPacket>, out: &mut Vec<VideoPacket>) {
        while let Ok(p) = rx.try_recv() {
            out.push(p);
        }
    }

    #[test]
    fn both_layers_are_encoded_and_sent_from_the_camera() {
        let mut cam = synthetic_camera();
        let (tx, rx) = mpsc::sync_channel(VIDEO_QUEUE_CAP);
        let pli = Arc::new(AtomicU64::new(0));
        let mut video = VideoSend::start(VideoSetup {
            reader: cam.reader(),
            pli: Arc::clone(&pli),
            honour_pli: true,
            governed: false,
            tx,
            camera_preview: Arc::new(std::sync::Mutex::new(None)),
        })
        .expect("video thread");

        let mut packets = Vec::new();
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            drain(&rx, &mut packets);
            if packets.iter().any(|p| p.layer == Layer::Q)
                && packets.iter().any(|p| p.layer == Layer::H)
            {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let q = packets
            .iter()
            .find(|p| p.layer == Layer::Q)
            .expect("q layer");
        let h = packets
            .iter()
            .find(|p| p.layer == Layer::H)
            .expect("h layer");
        assert!(!q.bytes.is_empty() && !h.bytes.is_empty());
        // The first picture of each stream is an IDR, so a receiver can start.
        assert!(q.keyframe, "q did not start on a keyframe");
        assert!(h.keyframe, "h did not start on a keyframe");

        video.stop();
        let _ = cam.shutdown_timeout(Duration::from_millis(200));
    }

    #[test]
    fn a_keyframe_request_forces_an_idr_within_a_bounded_latency() {
        let mut cam = synthetic_camera();
        let (tx, rx) = mpsc::sync_channel(VIDEO_QUEUE_CAP);
        let pli = Arc::new(AtomicU64::new(0));
        let mut video = VideoSend::start(VideoSetup {
            reader: cam.reader(),
            pli: Arc::clone(&pli),
            honour_pli: true,
            governed: false,
            tx,
            camera_preview: Arc::new(std::sync::Mutex::new(None)),
        })
        .expect("video thread");

        // Let the first IDRs drain, then a couple of deltas.
        let mut packets = Vec::new();
        thread::sleep(Duration::from_millis(300));
        drain(&rx, &mut packets);
        packets.clear();
        thread::sleep(Duration::from_millis(200));
        drain(&rx, &mut packets);

        // Ask for a keyframe on `h`, then take everything that follows.
        let asked = Instant::now();
        pli.fetch_or(Layer::H.bit(), Ordering::AcqRel);
        let mut forced = None;
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until && forced.is_none() {
            let mut batch = Vec::new();
            drain(&rx, &mut batch);
            forced = batch
                .into_iter()
                .find(|p| p.layer == Layer::H && p.keyframe);
            thread::sleep(Duration::from_millis(3));
        }
        let forced = forced.expect("no keyframe followed the PLI");
        assert!(forced.keyframe);
        assert!(
            asked.elapsed() < Duration::from_secs(1),
            "PLI to keyframe took {:?}",
            asked.elapsed()
        );
        let stats = video.stats();
        assert_eq!(stats.pli_requests, 1, "the PLI was not counted");
        assert_eq!(stats.pli_keyframes, 1);
        assert!(
            stats.pli_to_keyframe_ms_max < 1000.0,
            "recorded latency {:.1} ms",
            stats.pli_to_keyframe_ms_max
        );

        video.stop();
        let _ = cam.shutdown_timeout(Duration::from_millis(200));
    }

    #[test]
    fn a_suppressed_keyframe_request_is_not_counted_against_the_periodic_idr() {
        let mut cam = synthetic_camera();
        let (tx, rx) = mpsc::sync_channel(VIDEO_QUEUE_CAP);
        let pli = Arc::new(AtomicU64::new(0));
        let mut video = VideoSend::start(VideoSetup {
            reader: cam.reader(),
            pli: Arc::clone(&pli),
            honour_pli: true,
            governed: false,
            tx,
            camera_preview: Arc::new(std::sync::Mutex::new(None)),
        })
        .expect("video thread");

        // Wait for the stream to open (the opening IDR pair), then take those
        // packets out of the window.
        let mut packets = Vec::new();
        assert!(
            wait_until(Duration::from_secs(2), || {
                drain(&rx, &mut packets);
                packets.iter().any(|p| p.layer == Layer::Q)
                    && packets.iter().any(|p| p.layer == Layer::H)
            }),
            "the stream never opened"
        );
        packets.clear();

        // Honour one PLI on `h`: it forces an IDR that is attributed to it, and
        // the request is consumed (its `pending_pli` slot is taken).
        pli.fetch_or(Layer::H.bit(), Ordering::AcqRel);
        let mut forced = false;
        let until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < until && !forced {
            drain(&rx, &mut packets);
            forced = packets.iter().any(|p| p.layer == Layer::H && p.keyframe);
            thread::sleep(Duration::from_millis(3));
        }
        assert!(forced, "the first PLI did not force an `h` IDR");
        assert_eq!(video.stats().pli_keyframes, 1);

        // A second request for `h` inside the debounce window is suppressed: it
        // is recorded as a request but forces nothing. It still arms
        // `pending_pli`, which is exactly the state in which the old counting
        // rule blamed the next periodic IDR on a request that was never
        // honoured.
        pli.fetch_or(Layer::H.bit(), Ordering::AcqRel);
        assert!(
            wait_until(Duration::from_millis(150), || video.stats().pli_requests
                == 2),
            "the suppressed request was not recorded"
        );

        // Let the two-second intra boundary pass (frame 60: a periodic IDR). It
        // must not be counted against the suppressed request; without the guard
        // `pli_keyframes` would become 2 with a fabricated ~1.8 s latency.
        let drain_until = Instant::now() + Duration::from_millis(2400);
        while Instant::now() < drain_until {
            drain(&rx, &mut packets);
            thread::sleep(Duration::from_millis(5));
        }
        let stats = video.stats();
        assert_eq!(
            stats.pli_keyframes, 1,
            "a suppressed request was counted as a keyframe answer"
        );
        assert!(
            stats.pli_to_keyframe_ms_max < 1000.0,
            "a fabricated latency was recorded: {:.1} ms",
            stats.pli_to_keyframe_ms_max
        );

        video.stop();
        let _ = cam.shutdown_timeout(Duration::from_millis(200));
    }

    #[test]
    fn camera_off_stops_the_packets_and_on_resumes_them() {
        let mut cam = synthetic_camera();
        let (tx, rx) = mpsc::sync_channel(VIDEO_QUEUE_CAP);
        let pli = Arc::new(AtomicU64::new(0));
        let preview: CameraPreviewSlot = Arc::new(std::sync::Mutex::new(None));
        let mut video = VideoSend::start(VideoSetup {
            reader: cam.reader(),
            pli: Arc::clone(&pli),
            honour_pli: true,
            governed: false,
            tx,
            camera_preview: Arc::clone(&preview),
        })
        .expect("video thread");

        let mut packets = Vec::new();
        assert!(
            wait_until(Duration::from_secs(2), || {
                drain(&rx, &mut packets);
                !packets.is_empty()
            }),
            "no video before camera-off"
        );
        // While the camera runs, the thread publishes the frame it is encoding
        // as the self-view.
        assert!(
            wait_until(Duration::from_secs(1), || preview
                .lock()
                .expect("the slot lock")
                .is_some()),
            "the running camera published no self-view frame"
        );

        // Off: the supervisor releases the device and publishes no new frame, so
        // after one frame interval nothing more may be encoded — and the encode
        // thread must drop the self-view frame, so a stopped camera shows its
        // name card rather than a frozen face.
        cam.set_enabled(false);
        assert!(wait_until(Duration::from_millis(500), || cam.state()
            == CameraState::Off));
        let drain_until = Instant::now() + Duration::from_millis(200);
        while Instant::now() < drain_until {
            let _ = rx.try_recv();
            thread::sleep(Duration::from_millis(2));
        }
        packets.clear();
        thread::sleep(Duration::from_millis(250));
        drain(&rx, &mut packets);
        assert!(
            packets.is_empty(),
            "camera-off still produced {} video packets",
            packets.len()
        );
        assert!(
            preview.lock().expect("the slot lock").is_none(),
            "camera-off left a frozen self-view frame"
        );

        // On: a fresh device and a fresh picture; packets — and the self-view —
        // resume.
        cam.set_enabled(true);
        let mut resumed = Vec::new();
        assert!(
            wait_until(Duration::from_secs(2), || {
                drain(&rx, &mut resumed);
                !resumed.is_empty()
            }),
            "video did not resume after camera-on"
        );
        assert!(
            wait_until(Duration::from_secs(1), || preview
                .lock()
                .expect("the slot lock")
                .is_some()),
            "the resumed camera published no self-view frame"
        );

        video.stop();
        let _ = cam.shutdown_timeout(Duration::from_millis(200));
    }

    #[test]
    fn a_keyframe_request_across_camera_off_is_honoured_on_resume() {
        // The manual check's drop: a PLI arrived between `camera=Off` and the
        // resume (`pli_requests` 1 -> 2, `pli_suppressed=0`) yet `pli_keyframes`
        // stayed put, because the off branch cleared the force mask. The
        // receiver that asked is still waiting for an IDR, so the request has
        // to survive the gap and be answered by the first picture after the
        // camera resumes — and the four counters must close exactly.
        let mut cam = synthetic_camera();
        let (tx, rx) = mpsc::sync_channel(VIDEO_QUEUE_CAP);
        let pli = Arc::new(AtomicU64::new(0));
        let mut video = VideoSend::start(VideoSetup {
            reader: cam.reader(),
            pli: Arc::clone(&pli),
            honour_pli: true,
            governed: false,
            tx,
            camera_preview: Arc::new(std::sync::Mutex::new(None)),
        })
        .expect("video thread");

        // Get the opening IDRs out of the window.
        let mut packets = Vec::new();
        assert!(
            wait_until(Duration::from_secs(2), || {
                drain(&rx, &mut packets);
                packets.iter().any(|p| p.layer == Layer::Q)
                    && packets.iter().any(|p| p.layer == Layer::H)
            }),
            "the stream never opened"
        );
        packets.clear();

        // Camera off, and confirm it is off before the request arrives.
        cam.set_enabled(false);
        assert!(wait_until(Duration::from_millis(500), || cam.state()
            == CameraState::Off));

        // A keyframe request on `h` while nothing can be encoded.
        pli.fetch_or(Layer::H.bit(), Ordering::AcqRel);
        assert!(
            wait_until(Duration::from_millis(300), || video.stats().pli_requests
                == 1),
            "the off-window PLI was not recorded"
        );
        // Nothing was encoded, so it can be neither answered nor suppressed.
        let off = video.stats();
        assert_eq!(off.pli_keyframes, 0);
        assert_eq!(off.pli_suppressed, 0);
        assert_eq!(
            off.pli_pending, 1,
            "the request was not held pending: {off:?}"
        );

        // Camera on: the first `h` picture must be the IDR that was asked for.
        cam.set_enabled(true);
        let mut resumed = Vec::new();
        let mut forced = false;
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until && !forced {
            drain(&rx, &mut resumed);
            forced = resumed.iter().any(|p| p.layer == Layer::H && p.keyframe);
            thread::sleep(Duration::from_millis(3));
        }
        assert!(
            forced,
            "the request held across camera-off never produced an `h` IDR"
        );

        let stats = video.stats();
        assert_eq!(stats.pli_keyframes, 1);
        assert_eq!(
            stats.pli_pending, 0,
            "the request was not consumed: {stats:?}"
        );
        // The accounting closes exactly, with nothing silently dropped.
        assert_eq!(
            stats.pli_requests,
            stats.pli_keyframes + stats.pli_suppressed + stats.pli_ignored + stats.pli_pending,
            "{stats:?}"
        );

        video.stop();
        let _ = cam.shutdown_timeout(Duration::from_millis(200));
    }

    #[test]
    fn the_pli_negative_control_records_requests_but_forces_nothing() {
        let mut cam = synthetic_camera();
        let (tx, rx) = mpsc::sync_channel(VIDEO_QUEUE_CAP);
        let pli = Arc::new(AtomicU64::new(0));
        let mut video = VideoSend::start(VideoSetup {
            reader: cam.reader(),
            pli: Arc::clone(&pli),
            // The `-Native` negative control: PLI arrives, nothing is forced.
            honour_pli: false,
            governed: false,
            tx,
            camera_preview: Arc::new(std::sync::Mutex::new(None)),
        })
        .expect("video thread");

        // Let the stream *start* first: both layers open on an IDR, and that
        // opening pair must be out of the window before it is asserted on. What
        // follows is the two-second intra cadence, and the window below is well
        // inside it.
        let mut packets = Vec::new();
        assert!(
            wait_until(Duration::from_secs(2), || {
                drain(&rx, &mut packets);
                packets.iter().any(|p| p.layer == Layer::Q)
                    && packets.iter().any(|p| p.layer == Layer::H)
            }),
            "the stream never opened"
        );
        packets.clear();
        thread::sleep(Duration::from_millis(100));
        drain(&rx, &mut packets);
        assert!(
            packets.iter().all(|p| !p.keyframe),
            "a keyframe appeared with no request: {:?}",
            packets
                .iter()
                .filter(|p| p.keyframe)
                .map(|p| (p.layer, p.rtp_ms))
                .collect::<Vec<_>>()
        );
        packets.clear();

        pli.fetch_or(Layer::Q.bit() | Layer::H.bit(), Ordering::AcqRel);
        let until = Instant::now() + Duration::from_millis(600);
        while Instant::now() < until {
            drain(&rx, &mut packets);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            packets.iter().all(|p| !p.keyframe),
            "the negative control forced a keyframe: {:?}",
            packets
                .iter()
                .filter(|p| p.keyframe)
                .map(|p| (p.layer, p.rtp_ms))
                .collect::<Vec<_>>()
        );
        assert_eq!(video.stats().pli_keyframes, 0);
        assert_eq!(video.stats().pli_requests, 0, "the mask was not drained");

        video.stop();
        let _ = cam.shutdown_timeout(Duration::from_millis(200));
    }
}
