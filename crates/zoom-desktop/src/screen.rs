//! The meeting's screen share: a capture source and one H.264 encoder on their
//! own thread, and the small state machine that claims the room's presenter
//! slot, feeds the encoder's access units to the publisher, and gives the slot
//! back.
//!
//! The capture source is opened *on the capture thread that reads it*, not
//! handed a ready one. The Windows Graphics Capture backend holds a COM
//! apartment, a D3D11 device and a capture session, none of which is safe to
//! move between threads; a factory that runs on the thread that reads the
//! frames keeps the source whole on one apartment. The same reasoning the
//! camera supervisor uses.
//!
//! The wire shape is the browser publisher's: one sendonly video m-line with
//! no simulcast (a screen share is a single stream), tagged Screen beside
//! Camera in the offer. The transport half lives in zoom_client_media::publish;
//! this module owns what the screen's frames are and when the slot is held.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use zoom_client_media::capture::Capture;
use zoom_client_media::encode::{OpenH264Encoder, VideoEncoder};
use zoom_client_media::frame::YuvFrame;
use zoom_client_media::scale::scaled_to;
use zoom_client_media::screen::fit_even;
use zoom_client_media::screen_source::{CaptureTarget, ScreenSource};
use zoom_client_media::send::{PacketSink, ScreenPacket};

/// The 1080p screen tier: the box every capture is fitted into, from the
/// encoder's own tier constant.
pub const SCREEN_WIDTH: u32 = zoom_client_media::encode::SCREEN_1080P.0;
/// See SCREEN_WIDTH.
pub const SCREEN_HEIGHT: u32 = zoom_client_media::encode::SCREEN_1080P.1;
/// The share's frame rate: the screen tier's own default, not the camera's.
pub const SCREEN_FPS: u32 = zoom_client_media::encode::SCREEN_FPS_DEFAULT;
/// The screen encoder's target, in bits per second: the 1080p tier's target
/// from the encoder's own constants, so the two cannot drift apart. It sits
/// well inside the SFU's per-share egress budget
/// (zoom_media::sfu::Config::screen_bps), which is the relay's number and not
/// this encoder's to spend.
pub const SCREEN_BPS: u32 = zoom_client_media::encode::SCREEN_1080P_BPS;
/// How many encoded screen access units may wait for the send thread. Bounded:
/// a screen access unit is large, and the sender drains it within a millisecond,
/// so a queue longer than this is the sender falling behind, not a burst.
pub const SCREEN_QUEUE_CAP: usize = 8;

/// How a share ended on its own: the capture session closed mid-share. Carried
/// to the send thread so it can release the floor and report the loss.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScreenEnd {
    Lost(String),
    /// A window share ended because its window was closed. No payload: the
    /// dock has one sentence for it, and it is not an error.
    TargetClosed,
}

/// What the screen thread sends the send thread: an encoded access unit, or the
/// end of the share. One channel carries both, so the send thread has a single
/// drain point and the order is the order the frames were produced.
pub enum ScreenMsg {
    Packet(ScreenPacket),
    End(ScreenEnd),
}

/// The newest frame this client is sharing, for the local Stage.
///
/// The room's presenter slot is "who is presenting *to* this client", which a
/// client can never be, so the subscriber's decoded frames cannot show a local
/// share. The capture thread publishes the frame it is about to encode here and
/// the meeting screen reads it: the same picture the encoder sends, without a
/// decode round trip through the SFU and back.
#[derive(Clone, Debug)]
pub struct PreviewFrame {
    pub generation: u64,
    pub frame: Arc<YuvFrame>,
}

/// Written by the capture thread, read by the UI. `None` when nothing is shared.
pub type PreviewSlot = Arc<std::sync::Mutex<Option<PreviewFrame>>>;

/// Opens a capture source on the thread that will read it, for the display the
/// caller chose. An Arc of a function rather than the source itself, so a source
/// whose backend is not Send (the WGC one) never crosses a thread boundary. It
/// is callable repeatedly, so a stop followed by a start opens a fresh capture.
pub type OpenSource = Arc<dyn Fn(CaptureTarget) -> Result<ScreenSource, String> + Send + Sync>;

/// The screen half of a publisher's setup: the keyframe mask shared with the
/// session, and the factory that opens the capture.
pub struct ScreenOffer {
    pub pli: Arc<AtomicU64>,
    pub open: OpenSource,
}

/// The screen source this run asks for, or `None` when the meeting has no
/// screen to offer.
///
/// An explicit `ZR_SCREEN` always picks the backend through
/// [`ScreenSource::from_env`](zoom_client_media::screen_source::ScreenSource::from_env)
/// (`synthetic`, `fault:open`, `fault:mid`, or `wgc` on a build that has it).
/// Unset opens the real display on a build that can capture - Windows Graphics
/// Capture on `screen-wgc`, the XDG Desktop Portal on `screen-portal` - so an
/// interactive meeting can share without any variable, and no source on a build
/// that cannot capture, where the dock draws the control disabled with
/// `RoomShareUnavailable` rather than offering a test pattern as if it were the
/// desktop.
pub fn source_from_env() -> Option<OpenSource> {
    open_source(std::env::var_os("ZR_SCREEN").is_some())
}

/// The decision behind [`source_from_env`], pure so a test drives both arms
/// without touching the process-global environment.
fn open_source(screen_set: bool) -> Option<OpenSource> {
    if screen_set
        || zoom_client_media::screen_source::SCREEN_WGC
        || zoom_client_media::screen_source::SCREEN_PORTAL
    {
        // `from_target` honours an explicit `ZR_SCREEN` exactly as `from_env`
        // does, so the test and fault backends still ignore the chosen display.
        Some(Arc::new(ScreenSource::from_target))
    } else {
        None
    }
}

/// What the screen thread needs at start-up.
pub struct ScreenSetup {
    pub open: OpenSource,
    /// The display this share captures. Passed to `open` on the capture thread.
    pub target: CaptureTarget,
    /// The screen keyframe mask, shared with the publisher session: the session
    /// sets the low bit on an incoming PLI, this thread takes it with a swap.
    pub pli: Arc<AtomicU64>,
    pub honour_pli: bool,
    /// Where this share's media clock starts, in milliseconds since the meeting
    /// began. A second share resumes the same clock: an RTP timestamp that
    /// restarted at zero on the same m-line would look like a jump backwards to
    /// every receiver, and the depacketizer would drop frames until it caught
    /// up.
    pub base_ms: u64,
    pub tx: SyncSender<ScreenMsg>,
    /// Where the captured frame is published for the local Stage. Cleared by the
    /// runtime when the share ends, so a stale picture cannot outlive it.
    pub preview: PreviewSlot,
}

/// A handle to the screen thread. Dropping it stops the thread and joins it,
/// which drops the capture source and the encoder: the one way a share's
/// capture is released.
pub struct ScreenSend {
    /// Told to the capture thread: the share is over, return. The channel's
    /// own disconnect would also end it, but the runtime owns the receiver and
    /// may outlive this handle, so the end is stated rather than inferred from
    /// a queue that a running source never drains.
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ScreenSend {
    /// Start the capture-and-encode thread. The source is opened inside it.
    pub fn start(setup: ScreenSetup) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("zr-screen-send".into())
            .spawn(move || screen_worker(setup, flag))
            .map_err(|e| format!("cannot start the screen send thread: {e}"))?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }

    /// Stop the thread and wait for it to release the capture. Idempotent.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for ScreenSend {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Read and clear the screen keyframe-request bit.
///
/// The bit is the seam between the session's thread (which sets it on an
/// incoming RTCP PLI/FIR) and this capture thread (which takes it): reading
/// clears it, so one set bit becomes one forced keyframe and a storm cannot
/// stack. `honour_pli` is false when the meeting had no screen to publish, in
/// which case the bit is left for nobody.
fn take_keyframe_request(pli: &AtomicU64, honour_pli: bool) -> bool {
    honour_pli && pli.swap(0, Ordering::AcqRel) != 0
}

/// The end a source that reports itself closed (or is found closed right after
/// it opened) has reached. A window share ends because the window was closed,
/// which is the user's own act and carries no error; a display share ends for a
/// reason of its own, which the caller supplies as the sentence to show.
fn closed_end(target: CaptureTarget, display_reason: &str) -> ScreenEnd {
    if matches!(target, CaptureTarget::Window(_)) {
        ScreenEnd::TargetClosed
    } else {
        ScreenEnd::Lost(display_reason.to_string())
    }
}

/// The screen thread: open the source, fit every frame into the 1080p box, and
/// encode at the share's rate.
///
/// Opening and encoding happen here, and the frames cross a bounded channel.
/// The pull is paced to a deadline one frame interval apart, not to a sleep
/// after each pull: `WgcScreen::frame` is a non-blocking try, so adding a fixed
/// sleep to its own cost would double the period and halve the share's real
/// rate. The access unit's timestamp is the wall clock of its capture, so a slow
/// encode reports the gap it actually had rather than the rate the loop aimed
/// for. A pull that has no new frame simply waits; a slow encode must drop a
/// stale frame rather than build a backlog, which the bounded channel enforces
/// (a full queue refuses the newest access unit instead of growing).
fn screen_worker(setup: ScreenSetup, stop: Arc<AtomicBool>) {
    let ScreenSetup {
        open,
        target,
        pli,
        honour_pli,
        base_ms,
        tx,
        preview,
    } = setup;
    let mut source = match open(target) {
        Ok(source) => source,
        Err(e) => {
            let _ = tx.send(ScreenMsg::End(ScreenEnd::Lost(e)));
            return;
        }
    };
    if !source.is_open() {
        // Opened and already closed: a window the user destroyed in that
        // instant is the same event as one closed mid-share, not a failure to
        // open, so it gets the same neutral end.
        let _ = tx.send(ScreenMsg::End(closed_end(
            target,
            "the display would not open",
        )));
        return;
    }

    // The encode size is the source's own, fitted into the 1080p box: a 4K or
    // QHD display is sent at 1080p, a 720p one at its own size (never upscaled).
    // The target is given to the source as well, so a capture backend that can
    // convert while the pixels are still BGRA averages the downscale instead of
    // dropping pixels; a source that ignores it is scaled below.
    let (src_w, src_h) = source.dimensions();
    let (w, h) = fit_even(src_w, src_h, SCREEN_WIDTH, SCREEN_HEIGHT);
    source.set_target_size(w, h);
    let mut encoder = match OpenH264Encoder::screen_encoder(w, h, SCREEN_FPS, SCREEN_BPS) {
        Ok(encoder) => encoder,
        Err(e) => {
            let _ = tx.send(ScreenMsg::End(ScreenEnd::Lost(format!(
                "the screen encoder would not build: {e}"
            ))));
            return;
        }
    };

    let interval = Duration::from_secs_f64(1.0 / f64::from(SCREEN_FPS));
    let started = Instant::now();
    let mut next = Instant::now();
    let mut index: u64 = 0;
    while !stop.load(Ordering::Acquire) {
        match source.frame(started.elapsed()) {
            Some(frame) => {
                // The capture clock is read the moment the picture arrives, not
                // when the encoder is done: an access unit is timed by when it
                // was captured, so a slow encode reports the gap it actually
                // had instead of re-dating every frame to its own encode time.
                let captured = started.elapsed();
                // A source that honoured the target (WGC) hands back the box
                // size already; one that did not (the synthetic doubles) is
                // rescaled here.
                let frame = if (frame.width, frame.height) == (w, h) {
                    frame
                } else {
                    scaled_to(&frame, w, h)
                };
                // Publish the frame for the local Stage before encoding it. The
                // encoder reads a borrow and the preview wants the same picture,
                // so one Arc is shared rather than a second copy of the planes;
                // the generation is the capture index, so the UI can tell a new
                // share frame from a redraw of the same one.
                let frame = Arc::new(frame);
                if let Ok(mut slot) = preview.lock() {
                    *slot = Some(PreviewFrame {
                        generation: index,
                        frame: Arc::clone(&frame),
                    });
                }
                // A keyframe request is a bit, not a call: read and clear it, so
                // one PLI produces one IDR and a storm cannot stack them.
                let force = take_keyframe_request(&pli, honour_pli);
                if let Ok(Some(encoded)) = encoder.encode(&frame, force) {
                    let packet = ScreenPacket {
                        bytes: encoded.bytes,
                        // The access unit's time is when it was captured, not
                        // the index times the intended interval and not the
                        // moment its encode finished.
                        rtp_ms: base_ms + captured.as_millis() as u64,
                        keyframe: encoded.keyframe,
                    };
                    match tx.try_send(ScreenMsg::Packet(packet)) {
                        Ok(()) => {}
                        // The send thread dropped the queue: the share is over,
                        // so this thread ends and releases the capture.
                        Err(TrySendError::Disconnected(_)) => return,
                        // Drop the newest rather than block the capture on a
                        // sender that is behind; the next frame repairs it.
                        Err(TrySendError::Full(_)) => {}
                    }
                }
                index += 1;
            }
            None => {
                // A source that reports itself closed has ended the share: the
                // Media Foundation reader's shape on a lost display. Send the
                // end and stop; the send thread releases the floor. A window
                // share ends for its own reason — the window was closed — and
                // is reported as that rather than as a lost display.
                if !source.is_open() {
                    let _ = tx.send(ScreenMsg::End(closed_end(
                        target,
                        "the screen capture session ended",
                    )));
                    return;
                }
            }
        }
        // Pace to an absolute deadline. A slow encode or a stalled display that
        // fell a whole frame behind resyncs here rather than emitting a burst of
        // catch-up frames.
        let (deadline, wait) = pace(next, Instant::now(), interval);
        next = deadline;
        if let Some(wait) = wait {
            thread::sleep(wait);
        }
    }
}

/// Where the pacer stands after one iteration: the deadline the next iteration
/// paces from, and how long to wait for it.
///
/// Pure arithmetic on instants, so the deadline, the wait and the resync are
/// unit-tested without a clock or a sleeping thread. A loop that fell more than
/// a whole interval behind (a slow encode, a stalled display) resyncs to `now`
/// instead of emitting a burst of catch-up frames; a loop a little behind, or
/// exactly on time, ticks at once without stretching the next frame.
fn pace(next: Instant, now: Instant, interval: Duration) -> (Instant, Option<Duration>) {
    let target = next + interval;
    if target > now {
        (target, Some(target - now))
    } else if now.duration_since(target) > interval {
        (now, None)
    } else {
        (target, None)
    }
}

/// The room's presenter slot, as the runtime uses it. Behind a trait so the
/// state machine is testable without a server: the product ties it to the typed
/// HTTP client, a test counts the calls.
pub trait Floor {
    /// Claim the single presenter slot. Err is the server's sentence: someone
    /// else is presenting (409), or the policy forbids this participant (403).
    fn claim(&self) -> Result<(), String>;
    /// Give the slot back. Best-effort at teardown.
    fn release(&self) -> Result<(), String>;
}

/// What the share state machine reports to the meeting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareNotice {
    /// The floor is held and frames are flowing.
    Started,
    /// The share ended by request.
    Stopped,
    /// A live window share ended because its window was closed. Not a user's
    /// stop and not a failure, so it has its own notice and its own sentence.
    TargetClosed,
    /// The share could not start, or died mid-share. The sentence is for the
    /// user.
    Failed(String),
}

enum Phase {
    Idle,
    /// The claim is in flight on the floor thread. Nothing is captured yet,
    /// so a refusal leaves the room as it was.
    Claiming,
    Sharing,
}

/// One call into the [`Floor`], queued in the order the state machine made
/// it.
///
/// A claim is an HTTP round trip, and the thread that may not wait for one is
/// the send thread: it also pumps audio at a 1 ms tick in MMCSS's "Pro Audio"
/// class, so a slow or hung control plane would stall the microphone. The
/// queue is one thread, so a release can never overtake the claim it gives
/// back — including a cancellation, which is queued behind the claim and so
/// reaches the server only after the grant it undoes.
enum FloorCmd {
    Claim(SyncSender<Result<(), String>>),
    /// The user stopped, or the runtime is being torn down, while a claim was
    /// in flight. Queued behind the claim so it is evaluated against that
    /// claim's real outcome: it gives back a grant, and only a grant.
    CancelClaim,
    Release,
}

fn floor_worker<F: Floor>(floor: Arc<F>, commands: Receiver<FloorCmd>) {
    // Whether this runtime currently holds the slot, so a release is only
    // ever sent for a grant that actually happened (a stale release must not
    // stop whoever really holds it). The one thread sees both the claim's
    // outcome and every release, so it keeps them in order without a lock.
    let mut held = false;
    for command in commands {
        match command {
            FloorCmd::Claim(reply) => match floor.claim() {
                Ok(()) => {
                    held = true;
                    let _ = reply.send(Ok(()));
                }
                Err(e) => {
                    held = false;
                    let _ = reply.send(Err(e));
                }
            },
            // The claim ahead of this command has already run, so `held` is
            // its real outcome. A cancelled start hands its grant straight
            // back here, which is what lets a teardown that never polls again
            // still release the slot.
            FloorCmd::CancelClaim => {
                if held {
                    let _ = floor.release();
                    held = false;
                }
            }
            FloorCmd::Release => {
                if held {
                    let _ = floor.release();
                    held = false;
                }
            }
        }
    }
}

/// The screen-share state machine and the encode thread it owns.
///
/// One instance lives on the send thread. It is the single owner of the share:
/// the floor claim, the capture, the encoder and the frame flow all move
/// together, so "sharing" is never a claim with nothing behind it, and a fault
/// never leaves the slot held.
pub struct ScreenRuntime<F: Floor> {
    /// The floor itself, kept for the tests that read its counters; the
    /// production path reaches it through the queue thread's own handle.
    #[cfg(test)]
    floor: Arc<F>,
    /// Ties the runtime to its floor type. The production build has no field
    /// that names `F` (the floor lives on its own thread), so without this the
    /// type parameter would be unused outside tests.
    _floor: std::marker::PhantomData<fn() -> F>,
    /// Every claim and release, in order, to the one thread that performs
    /// them. See [`FloorCmd`].
    floor_tx: mpsc::Sender<FloorCmd>,
    /// The answer to the claim in flight, if any. Polled by [`poll`](Self::poll),
    /// never waited on.
    claim: Option<Receiver<Result<(), String>>>,
    pli: Arc<AtomicU64>,
    honour_pli: bool,
    /// Whether this meeting offers a screen m-line at all. False means the
    /// publisher never offered one, so a start is refused rather than sending
    /// frames into no track.
    allow: bool,
    open: OpenSource,
    /// The local Stage's preview slot. The capture thread writes the frame it
    /// encodes; this runtime clears it on every return to Idle, so a stopped
    /// share never leaves a picture behind for the Stage to draw.
    preview: PreviewSlot,
    /// The display the next share captures, chosen by the UI and handed to
    /// `open` when the grant arrives.
    pending: CaptureTarget,
    /// When this runtime was built, on the meeting's own monotonic clock. Each
    /// share's media clock starts here plus the time since, so a restart never
    /// rewinds the m-line's RTP timestamps.
    started: Instant,
    phase: Phase,
    send: Option<ScreenSend>,
    rx: Option<Receiver<ScreenMsg>>,
    published: u64,
}

impl<F: Floor + Send + Sync + 'static> ScreenRuntime<F> {
    pub fn new(
        floor: F,
        pli: Arc<AtomicU64>,
        honour_pli: bool,
        allow: bool,
        open: OpenSource,
        preview: PreviewSlot,
    ) -> Self {
        let floor = Arc::new(floor);
        #[cfg(test)]
        let test_floor = Arc::clone(&floor);
        let (floor_tx, floor_rx) = mpsc::channel();
        // A failed spawn leaves no reader: every send then fails and a claim
        // is reported as unavailable, rather than panicking here where there
        // is no caller to tell.
        let _ = thread::Builder::new()
            .name("zr-screen-floor".into())
            .spawn(move || floor_worker(floor, floor_rx));
        Self {
            #[cfg(test)]
            floor: test_floor,
            _floor: std::marker::PhantomData,
            floor_tx,
            claim: None,
            pli,
            honour_pli,
            allow,
            open,
            preview,
            pending: CaptureTarget::Primary,
            started: Instant::now(),
            phase: Phase::Idle,
            send: None,
            rx: None,
            published: 0,
        }
    }

    /// Whether a share is currently held. The send loop reads this to gate the
    /// system-audio capture: it runs only while a share is actually up, not
    /// while a claim is still in flight.
    pub fn is_sharing(&self) -> bool {
        matches!(self.phase, Phase::Sharing)
    }

    /// Whether a claim is still in flight. Tests pump [`poll`](Self::poll)
    /// until this is false, which is what the send loop does on its ticks.
    #[cfg(test)]
    pub fn is_claiming(&self) -> bool {
        matches!(self.phase, Phase::Claiming)
    }

    /// Encoded screen access units handed to the wire so far.
    #[cfg(test)]
    pub fn published(&self) -> u64 {
        self.published
    }

    /// Ask for the floor and start capturing `target` once it is granted. The
    /// claim runs on the floor thread and [`poll`](Self::poll) opens the capture
    /// when the answer arrives, so a claim cannot lengthen a send tick. The floor
    /// is released when the capture will not open, so a start that fails leaves
    /// the room exactly as it was.
    pub fn start(&mut self, target: CaptureTarget, notify: &mut dyn FnMut(ShareNotice)) {
        if !self.allow {
            notify(ShareNotice::Failed(
                "this meeting was not started with a screen source (set ZR_SCREEN)".to_string(),
            ));
            return;
        }
        if !matches!(self.phase, Phase::Idle) {
            return;
        }
        // A fresh claim must not draw the last share's picture while it waits:
        // the slot is cleared here as well as on the way out.
        self.clear_preview();
        self.pending = target;
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if self.floor_tx.send(FloorCmd::Claim(reply_tx)).is_err() {
            notify(ShareNotice::Failed(
                "the share controller is not running".to_string(),
            ));
            return;
        }
        self.claim = Some(reply_rx);
        self.phase = Phase::Claiming;
        tracing::info!("screen share claim sent");
    }

    /// Take the claim's answer, if it has arrived, and open the capture on a
    /// grant. Called from the send loop; never blocks.
    pub fn poll(&mut self, notify: &mut dyn FnMut(ShareNotice)) {
        if !matches!(self.phase, Phase::Claiming) {
            return;
        }
        let result = match self.claim.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(result)) => result,
            Some(Err(mpsc::TryRecvError::Empty)) | None => return,
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                Err("the share controller stopped before it answered".to_string())
            }
        };
        self.claim = None;
        match result {
            Ok(()) => self.open_capture(notify),
            Err(e) => {
                self.phase = Phase::Idle;
                // Belt and braces: a refused claim is another way back to Idle,
                // and no picture should survive one.
                self.clear_preview();
                notify(ShareNotice::Failed(e));
            }
        }
    }

    /// Open the source and the encoder once the floor is held. The source is
    /// opened inside the capture thread, so neither this call nor a send tick
    /// waits for the display.
    fn open_capture(&mut self, notify: &mut dyn FnMut(ShareNotice)) {
        let (tx, rx) = mpsc::sync_channel::<ScreenMsg>(SCREEN_QUEUE_CAP);
        let setup = ScreenSetup {
            open: Arc::clone(&self.open),
            target: self.pending,
            pli: Arc::clone(&self.pli),
            honour_pli: self.honour_pli,
            base_ms: self.started.elapsed().as_millis() as u64,
            tx,
            preview: Arc::clone(&self.preview),
        };
        match ScreenSend::start(setup) {
            Ok(send) => {
                self.send = Some(send);
                self.rx = Some(rx);
                self.phase = Phase::Sharing;
                tracing::info!("screen share started");
                notify(ShareNotice::Started);
            }
            Err(e) => {
                self.phase = Phase::Idle;
                self.clear_preview();
                let _ = self.floor_tx.send(FloorCmd::Release);
                notify(ShareNotice::Failed(e));
            }
        }
    }

    /// Forget the local preview. Called on every transition back to Idle, so a
    /// frame the capture thread wrote can never be drawn over a share that has
    /// ended; a poisoned lock is ignored because there is nothing to do but
    /// leave it empty.
    fn clear_preview(&self) {
        if let Ok(mut slot) = self.preview.lock() {
            *slot = None;
        }
    }

    /// End the share: stop the capture and encoder, then give the floor back.
    pub fn stop(&mut self, notify: &mut dyn FnMut(ShareNotice)) {
        match self.phase {
            Phase::Sharing => {
                // Release the queue first, then drop the handle: joining the
                // thread releases the capture and the encoder before the floor
                // is given back.
                self.rx = None;
                self.send = None;
                self.phase = Phase::Idle;
                // The capture thread is joined (its handle dropped above), so no
                // further frame can be written; clearing now cannot race it.
                self.clear_preview();
                // Queued, not waited on: the send thread keeps its tick, and
                // the release still lands after anything ahead of it.
                let _ = self.floor_tx.send(FloorCmd::Release);
                tracing::info!("screen share stopped");
                notify(ShareNotice::Stopped);
            }
            Phase::Claiming => {
                // The claim is still in flight. Hand its cancellation to the
                // floor thread, queued behind the claim itself: the thread
                // gives the grant back iff it lands, so a teardown that never
                // polls again still cannot leave the slot held.
                self.phase = Phase::Idle;
                self.claim = None;
                self.clear_preview();
                let _ = self.floor_tx.send(FloorCmd::CancelClaim);
                tracing::info!("screen share stopped while the claim was in flight");
                notify(ShareNotice::Stopped);
            }
            Phase::Idle => {}
        }
    }

    /// Write whatever the screen thread produced, bounded to one queue's worth
    /// so the pass cannot be lengthened by a share burst. A mid-share end
    /// releases the floor and reports the loss.
    pub fn drain<S: PacketSink + ?Sized>(
        &mut self,
        session: &mut S,
        notify: &mut dyn FnMut(ShareNotice),
    ) {
        if !matches!(self.phase, Phase::Sharing) {
            return;
        }
        for _ in 0..SCREEN_QUEUE_CAP {
            let msg = self.rx.as_ref().and_then(|rx| rx.try_recv().ok());
            match msg {
                Some(ScreenMsg::Packet(packet)) => {
                    if session.write_screen(&packet) {
                        self.published += 1;
                    }
                }
                Some(ScreenMsg::End(ScreenEnd::Lost(reason))) => {
                    // A capture that died mid-share is not a user's stop: drop
                    // the source, give the floor back, and say why.
                    self.rx = None;
                    self.send = None;
                    self.phase = Phase::Idle;
                    self.clear_preview();
                    let _ = self.floor_tx.send(FloorCmd::Release);
                    tracing::warn!(error = %reason, "screen share lost mid-share");
                    notify(ShareNotice::Failed(reason));
                    break;
                }
                Some(ScreenMsg::End(ScreenEnd::TargetClosed)) => {
                    // The same teardown as a lost capture, but a window closing
                    // is neither a user's stop nor a failure: report it as its
                    // own end so the dock names the cause without an error.
                    self.rx = None;
                    self.send = None;
                    self.phase = Phase::Idle;
                    self.clear_preview();
                    let _ = self.floor_tx.send(FloorCmd::Release);
                    tracing::info!("screen share ended: the shared window closed");
                    notify(ShareNotice::TargetClosed);
                    break;
                }
                None => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn a_meeting_opens_a_screen_only_where_the_build_can_capture() {
        // An explicit `ZR_SCREEN` always offers a source, whatever the build.
        assert!(
            open_source(true).is_some(),
            "an explicit ZR_SCREEN must offer a source"
        );
        // Unset: the real display on a `screen-wgc` or `screen-portal` build and
        // nothing elsewhere, so a build that cannot capture draws the control
        // disabled instead of offering a picture it cannot produce.
        assert_eq!(
            open_source(false).is_some(),
            zoom_client_media::screen_source::SCREEN_WGC
                || zoom_client_media::screen_source::SCREEN_PORTAL,
            "an unset ZR_SCREEN must open a source exactly when the build can capture"
        );
    }

    /// A floor that records its calls and can refuse a claim, so the state
    /// machine is tested without a server.
    struct FakeFloor {
        refuse: Option<String>,
        claims: AtomicUsize,
        releases: AtomicUsize,
    }

    impl FakeFloor {
        fn new() -> Self {
            Self {
                refuse: None,
                claims: AtomicUsize::new(0),
                releases: AtomicUsize::new(0),
            }
        }

        fn refusing(reason: &str) -> Self {
            Self {
                refuse: Some(reason.to_string()),
                claims: AtomicUsize::new(0),
                releases: AtomicUsize::new(0),
            }
        }
    }

    impl Floor for FakeFloor {
        fn claim(&self) -> Result<(), String> {
            self.claims.fetch_add(1, Ordering::SeqCst);
            match &self.refuse {
                Some(reason) => Err(reason.clone()),
                None => Ok(()),
            }
        }

        fn release(&self) -> Result<(), String> {
            self.releases.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    /// A floor whose claim takes real time, so a test can observe the window
    /// the state machine spends waiting for it.
    struct SlowFloor {
        delay: Duration,
        refuse: Option<String>,
        claims: AtomicUsize,
        releases: AtomicUsize,
    }

    impl SlowFloor {
        fn new(delay: Duration) -> Self {
            Self {
                delay,
                refuse: None,
                claims: AtomicUsize::new(0),
                releases: AtomicUsize::new(0),
            }
        }

        fn refusing(delay: Duration, reason: &str) -> Self {
            Self {
                delay,
                refuse: Some(reason.to_string()),
                claims: AtomicUsize::new(0),
                releases: AtomicUsize::new(0),
            }
        }
    }

    impl Floor for SlowFloor {
        fn claim(&self) -> Result<(), String> {
            self.claims.fetch_add(1, Ordering::SeqCst);
            thread::sleep(self.delay);
            match &self.refuse {
                Some(reason) => Err(reason.clone()),
                None => Ok(()),
            }
        }

        fn release(&self) -> Result<(), String> {
            self.releases.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    /// A sink that counts screen access units.
    #[derive(Default)]
    struct CountingSink {
        written: usize,
        keyframes: usize,
    }

    impl PacketSink for CountingSink {
        fn write_audio(&mut self, _packet: &[u8], _rtp_ms: u64) -> bool {
            false
        }

        fn write_screen(&mut self, packet: &ScreenPacket) -> bool {
            self.written += 1;
            if packet.keyframe {
                self.keyframes += 1;
            }
            true
        }
    }

    /// A fresh, empty preview slot, the shape the media thread hands a runtime.
    fn preview() -> PreviewSlot {
        Arc::new(Mutex::new(None))
    }

    /// A factory whose source is born closed: the state the post-open
    /// `is_open` check reads, when the target dies in the instant between
    /// `open` and the first pull.
    fn open_failure() -> OpenSource {
        Arc::new(|_target: CaptureTarget| {
            Ok(ScreenSource::Fault(
                zoom_client_media::screen_source::FaultScreen::open_failure(),
            ))
        })
    }

    /// A factory over the fault double, so the share's frames and its death are
    /// deterministic (the fault double counts pulls, not the clock).
    fn fault(after: u32) -> OpenSource {
        Arc::new(move |_target: CaptureTarget| {
            Ok(ScreenSource::Fault(
                zoom_client_media::screen_source::FaultScreen::mid_share(after),
            ))
        })
    }

    /// A factory over the deterministic animated source.
    fn synthetic() -> OpenSource {
        Arc::new(|_target: CaptureTarget| {
            Ok(ScreenSource::Synthetic(
                zoom_client_media::synthetic::SyntheticSource::new(
                    SCREEN_WIDTH,
                    SCREEN_HEIGHT,
                    30,
                    1,
                ),
            ))
        })
    }

    /// Pump `poll` until an in-flight claim has been answered, so a test sees
    /// the state the send loop reaches on its ticks. The claim itself runs on
    /// the floor thread; nothing here waits for HTTP on the caller.
    fn settle<F: Floor + Send + Sync + 'static>(
        runtime: &mut ScreenRuntime<F>,
        notices: &mut Vec<ShareNotice>,
    ) {
        let until = Instant::now() + Duration::from_secs(2);
        while runtime.is_claiming() && Instant::now() < until {
            runtime.poll(&mut |n| notices.push(n));
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Wait until the capture factory has been called `want` times.
    ///
    /// `ScreenSend::start` spawns the thread and returns, and the thread calls
    /// `open` on it, so an assertion straight after a start races that spawn.
    /// This waits for the factory's own record rather than for a wall clock.
    fn wait_for_opens(seen: &Mutex<Vec<CaptureTarget>>, want: usize) {
        let until = Instant::now() + Duration::from_secs(2);
        while seen
            .lock()
            .expect("the open recorder is not poisoned")
            .len()
            < want
            && Instant::now() < until
        {
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Ask for a share and pump until the claim is answered.
    fn start_now<F: Floor + Send + Sync + 'static>(
        runtime: &mut ScreenRuntime<F>,
        notices: &mut Vec<ShareNotice>,
    ) {
        runtime.start(CaptureTarget::Primary, &mut |n| notices.push(n));
        settle(runtime, notices);
    }

    /// A release is queued to the floor thread, so its counter lands a moment
    /// after `stop` returns.
    fn wait_count(count: &AtomicUsize, want: usize) {
        let until = Instant::now() + Duration::from_secs(2);
        while count.load(Ordering::SeqCst) < want && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Drain until the runtime stops sharing or the deadline passes, collecting
    /// every notice. The screen thread runs in real time, so the test waits for
    /// it rather than asserting on a single pump.
    fn drain_until_done<F: Floor + Send + Sync + 'static>(
        runtime: &mut ScreenRuntime<F>,
        sink: &mut CountingSink,
    ) -> Vec<ShareNotice> {
        let notices = Arc::new(Mutex::new(Vec::new()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while runtime.is_sharing() && Instant::now() < deadline {
            let seen = Arc::clone(&notices);
            runtime.drain(sink, &mut |n| seen.lock().unwrap().push(n));
            thread::sleep(Duration::from_millis(5));
        }
        let seen = Arc::clone(&notices);
        runtime.drain(sink, &mut |n| seen.lock().unwrap().push(n));
        notices.lock().unwrap().clone()
    }

    #[test]
    fn a_refused_floor_starts_no_encoder_and_releases_nothing() {
        let floor = FakeFloor::refusing("the room refused the share: conflict");
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            preview(),
        );
        let mut notices = Vec::new();
        start_now(&mut runtime, &mut notices);
        assert_eq!(
            notices,
            vec![ShareNotice::Failed(
                "the room refused the share: conflict".to_string()
            )]
        );
        assert!(!runtime.is_sharing(), "a refused claim left the share up");
        // The claim was made, but nothing opened, so the slot was never held
        // and must not be released: releasing a slot never claimed would stop
        // whoever actually holds it.
        assert_eq!(runtime.floor.claims.load(Ordering::SeqCst), 1);
        assert_eq!(runtime.floor.releases.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_screen_missing_its_m_line_is_refused() {
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            false,
            synthetic(),
            preview(),
        );
        let mut notices = Vec::new();
        runtime.start(CaptureTarget::Primary, &mut |n| notices.push(n));
        assert!(matches!(notices.as_slice(), [ShareNotice::Failed(_)]));
        assert_eq!(
            runtime.floor.claims.load(Ordering::SeqCst),
            0,
            "a start without a screen m-line claimed the floor"
        );
    }

    #[test]
    fn a_mid_share_loss_releases_the_floor_and_reports_it() {
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            fault(2),
            preview(),
        );
        let mut ignored = Vec::new();
        start_now(&mut runtime, &mut ignored);
        assert!(
            runtime.is_sharing(),
            "the claim was granted but no share ran"
        );
        let mut sink = CountingSink::default();
        // The loss is reported through `drain`, so it is the drained notices
        // that must carry it - not the start's own `Started`.
        let notices = drain_until_done(&mut runtime, &mut sink);
        assert!(!runtime.is_sharing(), "a dead capture left the share up");
        wait_count(&runtime.floor.releases, 1);
        assert_eq!(
            runtime.floor.releases.load(Ordering::SeqCst),
            1,
            "a mid-share loss did not give the floor back"
        );
        assert!(
            notices.iter().any(|n| matches!(n, ShareNotice::Failed(_))),
            "the loss was not reported: {notices:?}"
        );
        // The negative control for the frame flow: the two frames the double
        // promised were the only ones published, and no frame after the death.
        assert_eq!(
            sink.written,
            2,
            "the fault double published {written} frames",
            written = sink.written
        );
    }

    #[test]
    fn a_closed_window_share_ends_as_target_closed_and_releases_the_floor() {
        // A window share whose source reports itself closed is the window
        // closing, not a lost display. The runtime must tear it down exactly as
        // it does a lost capture — release the floor, clear the preview — but
        // report `TargetClosed` instead of a `Failed` sentence, so the dock can
        // name the cause rather than paint an error.
        let slot = preview();
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            fault(2),
            Arc::clone(&slot),
        );
        let mut ignored = Vec::new();
        // The window target is what makes the end a closure rather than a loss.
        runtime.start(CaptureTarget::Window(42), &mut |n| ignored.push(n));
        settle(&mut runtime, &mut ignored);
        assert!(
            runtime.is_sharing(),
            "the claim was granted but no share ran"
        );
        let mut sink = CountingSink::default();
        // The end is reported through `drain`, so the drained notices are what
        // must carry it — not the start's own `Started`.
        let notices = drain_until_done(&mut runtime, &mut sink);
        assert!(!runtime.is_sharing(), "a closed window left the share up");
        wait_count(&runtime.floor.releases, 1);
        assert_eq!(
            runtime.floor.releases.load(Ordering::SeqCst),
            1,
            "a closed window did not give the floor back"
        );
        assert!(
            notices.contains(&ShareNotice::TargetClosed),
            "a closed window was not reported as TargetClosed: {notices:?}"
        );
        assert!(
            !notices.iter().any(|n| matches!(n, ShareNotice::Failed(_))),
            "a closed window was reported as a failure: {notices:?}"
        );
        assert!(
            slot.lock().unwrap().is_none(),
            "a closed window's preview was left behind"
        );
    }

    #[test]
    fn a_window_closed_as_it_opens_ends_target_closed_not_a_failure() {
        // The same window closure, one instant earlier: the source is closed
        // the moment it opens, before any frame. The post-open `is_open` check
        // must reach the same neutral end as the mid-share one, so a target
        // destroyed in that window is not painted as a start failure.
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            open_failure(),
            preview(),
        );
        let mut ignored = Vec::new();
        runtime.start(CaptureTarget::Window(7), &mut |n| ignored.push(n));
        settle(&mut runtime, &mut ignored);
        let mut sink = CountingSink::default();
        let notices = drain_until_done(&mut runtime, &mut sink);
        assert!(notices.contains(&ShareNotice::TargetClosed), "{notices:?}");
        assert!(
            !notices.iter().any(|n| matches!(n, ShareNotice::Failed(_))),
            "a window closed as it opened was painted as a failure: {notices:?}"
        );
    }

    #[test]
    fn a_display_that_never_opened_is_still_a_failure() {
        // The other arm of `closed_end`: a display that is closed on arrival is
        // a real open failure with a sentence, not a silent `TargetClosed`.
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            open_failure(),
            preview(),
        );
        let mut ignored = Vec::new();
        runtime.start(CaptureTarget::Primary, &mut |n| ignored.push(n));
        settle(&mut runtime, &mut ignored);
        let mut sink = CountingSink::default();
        let notices = drain_until_done(&mut runtime, &mut sink);
        assert!(
            notices.iter().any(|n| matches!(
                n,
                ShareNotice::Failed(sentence) if sentence == "the display would not open"
            )),
            "a display that never opened was not reported as a failure: {notices:?}"
        );
    }

    #[test]
    fn a_claim_in_flight_does_not_block_the_caller_and_a_stop_still_releases() {
        // The send thread that owns this runtime also pumps audio at a 1 ms
        // tick, so `start` must return while the claim is still in flight;
        // the answer is taken on a later tick. A stop in that window must
        // still give the slot back once the claim is granted.
        let floor = SlowFloor::new(Duration::from_millis(250));
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            preview(),
        );
        let mut notices = Vec::new();
        let began = Instant::now();
        runtime.start(CaptureTarget::Primary, &mut |n| notices.push(n));
        assert!(
            began.elapsed() < Duration::from_millis(100),
            "start waited for the claim: {:?}",
            began.elapsed()
        );
        assert!(
            runtime.is_claiming() && !runtime.is_sharing(),
            "the share opened before the claim was answered"
        );
        runtime.stop(&mut |n| notices.push(n));
        assert!(notices.contains(&ShareNotice::Stopped));
        // The answer arrives after the stop: the slot is released, and no
        // capture is ever opened for a share the user already ended.
        settle(&mut runtime, &mut notices);
        assert!(
            !runtime.is_sharing(),
            "a cancelled claim opened the capture"
        );
        assert!(
            !notices.contains(&ShareNotice::Started),
            "a cancelled claim reported Started: {notices:?}"
        );
        wait_count(&runtime.floor.releases, 1);
        assert_eq!(
            runtime.floor.releases.load(Ordering::SeqCst),
            1,
            "the granted slot was not given back"
        );
        assert_eq!(runtime.floor.claims.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_teardown_during_a_claim_still_releases_the_granted_slot() {
        // Production teardown calls `stop` once and then drops the runtime; it
        // never pumps `poll` again. A claim still in flight at that moment
        // must therefore hand its grant back from the floor thread itself - if
        // it does not, the room keeps this participant as the presenter and
        // every other would-be sharer gets 409 until this client leaves.
        let floor = SlowFloor::new(Duration::from_millis(150));
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            preview(),
        );
        // The runtime owns the floor; keep a handle so the counters are still
        // readable after the runtime is dropped.
        let floor = Arc::clone(&runtime.floor);
        let mut notices = Vec::new();
        runtime.start(CaptureTarget::Primary, &mut |n| notices.push(n));
        assert!(runtime.is_claiming());
        runtime.stop(&mut |n| notices.push(n));
        assert!(notices.contains(&ShareNotice::Stopped));
        // The teardown: drop without a later poll. The grant arrives after the
        // drop and must still be given back.
        drop(runtime);
        wait_count(&floor.releases, 1);
        assert_eq!(floor.claims.load(Ordering::SeqCst), 1);
        assert_eq!(
            floor.releases.load(Ordering::SeqCst),
            1,
            "a claim cancelled by teardown did not give its grant back"
        );
    }

    #[test]
    fn a_teardown_during_a_refused_claim_releases_nothing() {
        // The mirror of the granted case, and the whole reason the floor
        // thread tracks whether it holds the slot: a claim still in flight
        // when the runtime is torn down, but one the server would refuse.
        // The queued cancellation runs right after the refusal and must stay
        // silent - a release here would stop whoever really holds the
        // presenter slot, which is exactly the bug the guard prevents.
        let delay = Duration::from_millis(150);
        let floor = SlowFloor::refusing(delay, "the room refused the share: conflict");
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            preview(),
        );
        let floor = Arc::clone(&runtime.floor);
        let mut notices = Vec::new();
        runtime.start(CaptureTarget::Primary, &mut |n| notices.push(n));
        assert!(runtime.is_claiming());
        runtime.stop(&mut |n| notices.push(n));
        assert!(notices.contains(&ShareNotice::Stopped));
        // Drop without a later poll: the refusal and the queued cancellation
        // both land after this point, on the floor thread.
        drop(runtime);
        // Give the floor thread well past its claim delay to run the queued
        // cancellation, then assert it never released. `claims == 1` proves
        // the claim did run, so the deadline is the only race left and it is
        // many times the delay.
        thread::sleep(delay + Duration::from_millis(400));
        assert_eq!(floor.claims.load(Ordering::SeqCst), 1);
        assert_eq!(
            floor.releases.load(Ordering::SeqCst),
            0,
            "a refused claim cancelled by teardown released a slot it never held"
        );
    }

    #[test]
    fn a_stop_releases_the_floor() {
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            preview(),
        );
        let mut notices = Vec::new();
        start_now(&mut runtime, &mut notices);
        assert!(runtime.is_sharing());
        runtime.stop(&mut |n| notices.push(n));
        assert!(!runtime.is_sharing());
        assert!(notices.contains(&ShareNotice::Stopped));
        wait_count(&runtime.floor.releases, 1);
        assert_eq!(runtime.floor.releases.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_synthetic_share_publishes_frames() {
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            preview(),
        );
        let mut notices = Vec::new();
        start_now(&mut runtime, &mut notices);
        assert!(
            runtime.is_sharing(),
            "the claim was granted but no share ran"
        );
        let mut sink = CountingSink::default();
        // The synthetic source paces on the wall clock, so wait a few frame
        // intervals for the first access unit.
        let deadline = Instant::now() + Duration::from_secs(2);
        while sink.written == 0 && Instant::now() < deadline {
            runtime.drain(&mut sink, &mut |n| notices.push(n));
            thread::sleep(Duration::from_millis(10));
        }
        runtime.stop(&mut |n| notices.push(n));
        assert!(sink.written > 0, "the synthetic share published no frames");
        assert_eq!(runtime.published(), sink.written as u64);
    }

    #[test]
    fn dropping_a_sharing_runtime_ends_its_capture_thread() {
        // The runtime's fields drop `send` before `rx`, so a thread that only
        // noticed a dropped queue would never be joined. Dropping a runtime
        // that is mid-share must therefore terminate rather than hang.
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            preview(),
        );
        let mut ignored = Vec::new();
        start_now(&mut runtime, &mut ignored);
        assert!(runtime.is_sharing());
        let began = Instant::now();
        drop(runtime);
        // A guard against a *slow* teardown, not a latency target: a thread
        // that truly hung would block `drop` and never reach this assert. The
        // bound is generous because the test harness runs every runtime test
        // in parallel, each with its own encoder thread, and a loaded machine
        // can stretch a correct teardown past a tight bound.
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "stopping a share took {:?}",
            began.elapsed()
        );
    }

    #[test]
    fn a_pli_bit_becomes_one_forced_keyframe() {
        // The bit is the seam between the session's thread and this one: the
        // session sets it, the capture thread takes it. Reading must clear it,
        // so one set bit becomes exactly one forced keyframe and a storm cannot
        // stack; a meeting with no screen must not honour it at all.
        let pli = AtomicU64::new(0);
        assert!(
            !take_keyframe_request(&pli, true),
            "an unset bit forced a keyframe"
        );
        pli.fetch_or(1, Ordering::SeqCst);
        assert!(
            take_keyframe_request(&pli, true),
            "a set bit did not force a keyframe"
        );
        assert_eq!(pli.load(Ordering::SeqCst), 0, "the bit outlived its frame");
        assert!(
            !take_keyframe_request(&pli, true),
            "one set bit forced two keyframes"
        );
        // A storm: several sets before a read still yield one keyframe, and the
        // read after them is clear.
        pli.fetch_or(1, Ordering::SeqCst);
        pli.fetch_or(1, Ordering::SeqCst);
        assert!(
            take_keyframe_request(&pli, true),
            "a storm did not force one"
        );
        assert!(
            !take_keyframe_request(&pli, true),
            "the storm left the bit set"
        );
        // A meeting with no screen ignores the bit rather than consuming it.
        pli.fetch_or(1, Ordering::SeqCst);
        assert!(
            !take_keyframe_request(&pli, false),
            "a screen-less meeting forced a keyframe"
        );
        assert_eq!(
            pli.load(Ordering::SeqCst),
            1,
            "a screen-less meeting consumed the bit"
        );
    }

    /// A sink that records each screen access unit's timestamp, so a test can
    /// assert the clock the worker stamped.
    #[derive(Default)]
    struct TimestampSink {
        rtp: Vec<u64>,
    }

    impl PacketSink for TimestampSink {
        fn write_audio(&mut self, _packet: &[u8], _rtp_ms: u64) -> bool {
            false
        }

        fn write_screen(&mut self, packet: &ScreenPacket) -> bool {
            self.rtp.push(packet.rtp_ms);
            true
        }
    }

    #[test]
    fn the_requested_capture_target_reaches_the_open_factory() {
        // The dock picks a display; the runtime must hand that exact target to
        // the factory that opens the capture. The factory is a recording fake,
        // so no display is touched and both a default and a numbered choice are
        // covered.
        for target in [CaptureTarget::Primary, CaptureTarget::Monitor(1)] {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let recorder = Arc::clone(&seen);
            let open: OpenSource = Arc::new(move |requested: CaptureTarget| {
                recorder.lock().unwrap().push(requested);
                Ok(ScreenSource::Synthetic(
                    zoom_client_media::synthetic::SyntheticSource::new(
                        SCREEN_WIDTH,
                        SCREEN_HEIGHT,
                        30,
                        1,
                    ),
                ))
            });
            let floor = FakeFloor::new();
            let mut runtime = ScreenRuntime::new(
                floor,
                Arc::new(AtomicU64::new(0)),
                true,
                true,
                open,
                preview(),
            );
            let mut notices = Vec::new();
            runtime.start(target, &mut |n| notices.push(n));
            settle(&mut runtime, &mut notices);
            wait_for_opens(&seen, 1);
            assert_eq!(
                seen.lock()
                    .expect("the open recorder is not poisoned")
                    .as_slice(),
                &[target],
                "the runtime did not pass {target:?} to the open factory"
            );
            runtime.stop(&mut |n| notices.push(n));
        }
    }

    #[test]
    fn a_second_share_opens_the_display_chosen_for_it() {
        // A restart must not reuse the first share's display: the picker hands
        // the runtime a target on every start, and a runtime that kept the old
        // one would capture a monitor the person did not choose for the new
        // share. One runtime, two starts, so the second `start` is the only
        // thing that can update the target.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&seen);
        let open: OpenSource = Arc::new(move |requested: CaptureTarget| {
            recorder.lock().unwrap().push(requested);
            Ok(ScreenSource::Synthetic(
                zoom_client_media::synthetic::SyntheticSource::new(
                    SCREEN_WIDTH,
                    SCREEN_HEIGHT,
                    30,
                    1,
                ),
            ))
        });
        let mut runtime = ScreenRuntime::new(
            FakeFloor::new(),
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            open,
            preview(),
        );
        let mut notices = Vec::new();
        for target in [CaptureTarget::Primary, CaptureTarget::Monitor(1)] {
            runtime.start(target, &mut |n| notices.push(n));
            settle(&mut runtime, &mut notices);
            assert!(runtime.is_sharing(), "the {target:?} share did not start");
            runtime.stop(&mut |n| notices.push(n));
        }
        assert_eq!(
            seen.lock()
                .expect("the open recorder is not poisoned")
                .as_slice(),
            &[CaptureTarget::Primary, CaptureTarget::Monitor(1)],
            "a restarted share opened the display from the first share"
        );
    }

    #[test]
    fn a_share_publishes_a_preview_frame_and_a_stop_clears_it() {
        // Defect A: the encoded frame was dropped, so nothing reached the UI and
        // a local presenter's Stage was the camera grid. The capture thread
        // publishes the frame it encodes; a stop must clear it so a stale picture
        // cannot outlive the share.
        let slot = preview();
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            synthetic(),
            Arc::clone(&slot),
        );
        let mut notices = Vec::new();
        start_now(&mut runtime, &mut notices);
        assert!(runtime.is_sharing());
        // The synthetic source paces on the wall clock, so wait a couple of
        // frame intervals. The first frame is generation zero, so a non-zero
        // generation also proves the slot keeps being replaced.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let generation = slot.lock().unwrap().as_ref().map(|frame| frame.generation);
            if generation.is_some_and(|generation| generation > 0) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "no preview frame was published during the share"
            );
            thread::sleep(Duration::from_millis(5));
        }
        runtime.stop(&mut |n| notices.push(n));
        assert!(
            slot.lock().unwrap().is_none(),
            "a stopped share left a preview frame for the Stage to draw"
        );
    }

    #[test]
    fn the_pacer_waits_out_the_rest_of_the_interval_when_it_is_early() {
        // Defect C was a sleep *after* the work, so the period was work + interval.
        // Absolute-deadline pacing plans from the previous deadline instead: an
        // iteration that finished early waits only the remainder.
        let interval = Duration::from_millis(33);
        let now = Instant::now();
        let next = now - Duration::from_millis(10);
        let (deadline, wait) = pace(next, now, interval);
        assert_eq!(deadline, next + interval, "the deadline must not slide");
        assert_eq!(
            wait,
            Some(Duration::from_millis(23)),
            "an early loop must wait the remainder of the interval, not the whole one"
        );
    }

    #[test]
    fn the_pacer_ticks_at_once_when_it_is_on_time_or_slightly_late() {
        // A loop a few milliseconds behind must not stretch the next frame: it
        // runs now and keeps the original cadence, so the error never compounds.
        let interval = Duration::from_millis(33);
        let now = Instant::now();

        let on_time = now - interval;
        let (deadline, wait) = pace(on_time, now, interval);
        assert_eq!(deadline, now, "an on-time loop keeps its deadline");
        assert_eq!(wait, None, "an on-time loop must not sleep");

        let slightly_late = now - Duration::from_millis(40);
        let (deadline, wait) = pace(slightly_late, now, interval);
        assert_eq!(
            deadline,
            slightly_late + interval,
            "being a few milliseconds late must not move the deadline"
        );
        assert_eq!(wait, None, "a slightly late loop must not sleep");
    }

    #[test]
    fn the_pacer_resyncs_instead_of_bursting_after_a_whole_interval_behind() {
        // A slow encode or a stalled display can fall far behind. Emitting a
        // catch-up burst would stamp a run of frames with near-identical times,
        // so the pacer drops the backlog and re-bases the deadline on now.
        let interval = Duration::from_millis(33);
        let now = Instant::now();
        let next = now - Duration::from_millis(200);
        let (deadline, wait) = pace(next, now, interval);
        assert_eq!(deadline, now, "a whole interval behind must resync to now");
        assert_eq!(wait, None, "the resync ticks immediately");
    }

    #[test]
    fn a_paced_share_stamps_each_access_unit_with_its_capture_clock() {
        // The wire clock must reflect when the picture was captured, not a frame
        // index: encode jitter and a dropped pull would otherwise make rtp_ms
        // drift away from the media. The fault double yields a frame on every
        // poll, so this pins the timestamp source without asserting a rate (a
        // wall-clock rate check is load-flaky on a busy builder; the `pace` unit
        // tests above cover the cadence arithmetic exactly).
        let floor = FakeFloor::new();
        let mut runtime = ScreenRuntime::new(
            floor,
            Arc::new(AtomicU64::new(0)),
            true,
            true,
            fault(u32::MAX),
            preview(),
        );
        let mut notices = Vec::new();
        let began = Instant::now();
        start_now(&mut runtime, &mut notices);
        let mut sink = TimestampSink::default();
        let deadline = began + Duration::from_secs(30);
        while sink.rtp.len() < 4 && Instant::now() < deadline {
            runtime.drain(&mut sink, &mut |n| notices.push(n));
            thread::sleep(Duration::from_millis(5));
        }
        runtime.stop(&mut |n| notices.push(n));
        assert!(
            sink.rtp.len() >= 4,
            "the share published {} access units, wanted 4",
            sink.rtp.len()
        );
        assert!(
            sink.rtp.windows(2).all(|pair| pair[1] > pair[0]),
            "rtp_ms did not strictly increase: {:?}",
            sink.rtp
        );
        // The first stamp is the share's base plus a capture time, not a
        // hardcoded zero, and it is measured on the same clock that started the
        // share.
        let wall = began.elapsed().as_millis() as u64;
        assert!(
            sink.rtp[0] <= wall,
            "rtp_ms {} claims a capture in the future (wall {wall})",
            sink.rtp[0]
        );
    }
}
