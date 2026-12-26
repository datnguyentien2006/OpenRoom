//! The receive pipeline: one session in, decoded pictures and one speaker out.
//!
//! This is the unit M2 asks for — `session → decoders → mixer` — held together
//! in one place so the meeting screen has exactly one thing to drive and one
//! thing to read. It owns a [`Subscriber`], one decoder per participant per
//! codec, the [`Mixer`], the [`DecodeReport`] and the [`LayerPolicy`], and it is
//! told nothing about windows or threads: [`Pipeline::step`] pumps the network
//! and returns the pictures that came out, [`Pipeline::mix`] fills a device
//! buffer, and [`Pipeline::stats`] is a value the UI can hold.
//!
//! Why the pieces live together rather than in the app:
//!
//! - **The slot index is the join key.** A [`Media`] names a slot; a slot names
//!   a participant id, a decoder, a mixer stream and a policy priority. Keeping
//!   those four in one vector, indexed the same way, is what stops the four from
//!   drifting apart — the bug where participant 3's audio is decoded with
//!   participant 2's Opus history.
//! - **The policy needs the decoder.** Whether to decode a unit is a decision
//!   that only makes sense next to the decoder it is skipping, and the counter
//!   it advances is the report's.
//!
//! What it deliberately is not: a device. [`Pipeline::mix`] produces samples but
//! nothing plays them (M2 has no sound card here — see ADR-0026); the frames it
//! returns are the same [`YuvFrame`] the renderer already draws. Both seams are
//! the traits, so a device backend is a new implementation, not a rewrite.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::audio::{AudioDecoder, OPUS_RATE, OpusPure, Pcm};
use crate::decode::VideoDecoder;
use crate::frame::YuvFrame;
use crate::hw_codec::{AnnexBScan, AutoH264Decoder, scan_annexb};
use crate::jitter::{JitterBuffer, JitterConfig, JitterStats, RATE};
use crate::mixer::{MixError, MixStats, Mixer};
use crate::pacing::{AudioPacer, PaceConfig, PaceStats};
use crate::policy::{DecodeAction, DecodeState, LayerPolicy, Priority};
use crate::record::Recorder;
use crate::report::DecodeReport;
use crate::session::{Event, Kind, Media, Slot, Subscriber};

/// An RTP timestamp jump longer than this starts a new talkspurt. Chrome's
/// marker bit is not exposed by str0m 0.15's `MediaData`, so the timestamp is
/// the signal we have; 200 ms is comfortably longer than any loss burst we
/// conceal (60 ms) and shorter than any silence a person leaves between words.
const TALKSPURT_JUMP_MS: u64 = 200;

/// How many packets of Opus concealment one loss burst gets. Past ~60 ms the
/// extrapolation is a decaying buzz, and playing it only delays the speech that
/// follows; the rest of the gap is skipped, not filled.
const MAX_PLC_PACKETS: usize = 3;

/// A sequence gap larger than this is not loss; it is a discontinuity, and the
/// play-out point resets rather than concealing half a second of nothing.
const MAX_LOSS_PACKETS: usize = 25;

/// The audio block: 20 ms, the same period as one Opus packet. It is the unit
/// the pacer produces and the jitter buffer plays, so a block boundary is a
/// packet boundary and the two stages never disagree about how much time one
/// call moved.
const BLOCK_MS: u32 = 20;

/// How long a packet waits in the reorder stage for an earlier one before the
/// hole is treated as loss. Forty milliseconds is two packets: long enough for
/// the reordering a WiFi queue produces, short enough not to become latency of
/// its own. Past it, the hole is repaired (PLC, then skip) and the waiting
/// packets are decoded.
const REORDER_HOLD_MS: u64 = 40;

/// At most this many packets are held for reordering. Beyond it the stage
/// flushes rather than grow: a reorder buffer that grows is the same defect as
/// an unbounded jitter buffer, one stage earlier.
const MAX_REORDER_PENDING: usize = 32;

/// How many video access units one slot may hand the decoder in a single
/// [`Pipeline::step`]. A software decoder on a 1080p screen cannot take a whole
/// backlog in one step, and a backlog that is decoded every step never shrinks —
/// the live "screen share is laggy" symptom. One is too strict, though: with a
/// 1280x720 share beside two camera thumbnails the native client decoded 10.6
/// fps of 1061 offered units (634 skipped, 114 keyframe requests) while the same
/// window decoded both 320x180 cameras at 20 fps each, so decode cost was not
/// the limit — the one-unit budget was. Two units took that topology to 29.1 fps
/// with 5 skipped and 4 keyframe requests
/// (`docs/perf/raw/step2-hd-screen-2026-11-30.txt`).
///
/// Two is still too small for a 1920x1080 share. Measured on this host at
/// 1080p (`.opencode/zr-cua-loop/step5-1080p/stageview-probe-before1080.json`,
/// 40 s): the screen slot was *offered* 957 units and decoded 423 (10.6 fps)
/// with 515 rejected by this budget and 111 keyframe requests. Every rejection
/// also broke the chain and asked for an IDR, so the drop and the PLI fed each
/// other — the behaviour [`MAX_VIDEO_BACKLOG`] now replaces with a bounded queue.
/// The decoder itself is not the cost: `decode_ms_per_frame_avg` at
/// 1920x1080 is 2.27 ms including the plane copy
/// (`docs/perf/raw/track2a1-screen-codec-2026-11-28.txt`).
///
/// **This cap is now a backstop, not the rule.** The rule is
/// [`STEP_DECODE_BUDGET`]: a step stops at 10 ms of video work, which is what
/// keeps the media thread free to mix audio. The count is kept so a batch with an
/// absurd number of units still ends; at 2.27 ms a frame the 10 ms deadline trips
/// around four units, so nothing reaches 60 except on a host fast enough that the
/// deadline never trips at all.
const MAX_VIDEO_UNITS_PER_STEP: u32 = 60;

/// The shortest gap between two keyframe requests this pipeline makes for one
/// slot. The session throttles its own loss-driven requests at the same 300 ms;
/// the pipeline must not ask a publisher faster than the session would, or a
/// decoder that stays behind turns every dropped (queue-overflow) unit into a PLI.
const RESYNC_INTERVAL: Duration = Duration::from_millis(300);

/// The shortest gap between two keyframe requests the pre-IDR gate makes for
/// one slot. A slot still awaiting its first decodable IDR drops every non-IDR
/// unit before the decoder; the gate asks the publisher for a keyframe, but no
/// faster than this — a 30 fps P-frame stream must not turn into 30 PLIs a
/// second.
const PRE_IDR_PLI_INTERVAL: Duration = Duration::from_millis(500);

/// How long one [`Pipeline::step`] may spend decoding video before it stops and
/// queues the rest of the batch. The media thread is also the audio mixer and
/// the socket reader (`crates/openroom-desktop/src/media.rs`), so a step that blocks
/// for hundreds of milliseconds starves the speaker ring — the `device_ms 60 /
/// xruns=10` signature beside the 500-1000 ms video freezes in Step 6. Ten
/// milliseconds is under one 60 Hz present period: a step that overruns it would
/// miss the very frame it decoded. Bounded here, the loop stays responsive and
/// the next step drains the queue **in order**, so the chain the budget deferred
/// is still intact — a unit is only dropped (and the chain broken) when the queue
/// itself overflows ([`MAX_VIDEO_BACKLOG`]), which is the genuine "behind" case.
const STEP_DECODE_BUDGET: Duration = Duration::from_millis(10);

/// How many units one slot may queue behind the wall budget. A burst the budget
/// cannot finish in a step is drained over the next few instead of dropped, so
/// the picture a slow host could not decode this step still arrives — just later
/// — and the chain the queue preserves costs no keyframe. The bound is
/// [`MAX_VIDEO_UNITS_PER_STEP`], i.e. one second of a 60 fps stream and **two
/// seconds at the 30 fps this share actually runs** (`docs/architecture.md`); that
/// two-second figure is the worst-case queue latency, and only there — past it the
/// slot is genuinely behind and the queue is flushed and resynced rather than
/// grown, so latency cannot build without bound.
const MAX_VIDEO_BACKLOG: usize = MAX_VIDEO_UNITS_PER_STEP as usize;

/// One slot's per-step video budget: this slot's count cap and the step-wide wall
/// deadline. Reset at the top of every `step`, so both bound work per step rather
/// than per stream lifetime.
///
/// The deadline is the load-shedding rule and is shared by every slot of the step
/// (one `Instant` computed once, so N slots do not each get 10 ms); the count cap
/// is per slot and stays as a backstop for a pathological burst. The **first unit**
/// of each slot's step is always admitted, so a host slower than the budget still
/// advances instead of starving — the lesson of the one-unit budget that decoded
/// 10.6 fps of 1061 units. The exception is keyed on the first unit, not on the
/// first decoded picture: a slot whose chain is broken (after a wire gap, or while
/// the decoder is still returning `None`) produces no picture, and keying it on
/// pictures would let a whole 60-unit burst reach the decoder on the thread that
/// must mix audio.
///
/// There is no `Default`: a budget always carries a concrete deadline, and `step`
/// arms every slot at the top of each step. A step that forgot to re-arm would hit
/// the count cap after one step of units — loud (the tile stops and the resync
/// asks for a keyframe), never a silent decode of a whole backlog. That is the
/// intended failure direction: a missed arming must not disable the bound.
#[derive(Clone, Copy, Debug)]
struct StepBudget {
    seen: u32,
    deadline: Instant,
}

impl StepBudget {
    /// A budget already expired at `deadline`: `Pipeline::new` arms each slot
    /// this way, so the first step decodes at most one unit per slot until
    /// [`reset`](Self::reset) arms the real one.
    fn new(deadline: Instant) -> Self {
        Self { seen: 0, deadline }
    }

    fn reset(&mut self, deadline: Instant) {
        self.seen = 0;
        self.deadline = deadline;
    }

    /// Count a unit and say whether it fits. `false` means the unit is queued for
    /// a later step (or, if the slot's queue is already full, dropped and
    /// resynced on a keyframe).
    fn admit(&mut self, now: Instant) -> bool {
        self.seen += 1;
        if self.seen > MAX_VIDEO_UNITS_PER_STEP {
            return false;
        }
        let over_time = self.seen > 1 && now >= self.deadline;
        !over_time
    }
}

/// Queue a unit the wall budget refused. `Err(unit)` hands the unit back when
/// the queue is already full: the caller then flushes, drops and resyncs. `Ok`
/// means it was queued. `at_front` keeps a drained unit ahead of the ones that
/// were already waiting, so a slot's chain stays in order across a deferral.
///
/// Pure over the queue, so the bound and the ordering are pinned by a test
/// without a decoder or a live session.
fn queue_refused(backlog: &mut VecDeque<Media>, m: Media, at_front: bool) -> Result<(), Media> {
    if backlog.len() >= MAX_VIDEO_BACKLOG {
        return Err(m);
    }
    if at_front {
        backlog.push_front(m);
    } else {
        backlog.push_back(m);
    }
    Ok(())
}

/// The slots with a pending resync whose throttle window has expired, each
/// re-armed for another [`RESYNC_INTERVAL`]. Split out of [`Pipeline::step`] so
/// the rate cap is a value that can be tested without a live session: a slot is
/// asked at most once per interval however many steps land inside it, and a
/// slot with nothing pending is never asked.
fn due_resyncs(wanted: &[bool], due: &mut [Option<Instant>], now: Instant) -> Vec<usize> {
    let mut out = Vec::new();
    for slot in 0..wanted.len() {
        if !wanted[slot] {
            continue;
        }
        let ready = match due[slot] {
            None => true,
            Some(t) => now >= t,
        };
        if ready {
            due[slot] = Some(now + RESYNC_INTERVAL);
            out.push(slot);
        }
    }
    out
}

/// What a priority change means for the slot's pending keyframe resync.
///
/// A slot that was Hidden was not decoded, so its decoder chain is broken by
/// construction: unhiding it must arm a resync (the sweep PLIs, respecting the
/// usual RESYNC_INTERVAL cooldown, and the slot resumes on the answering
/// keyframe). The reverse -- demoting to Hidden -- clears any pending resync:
/// asking a publisher for keyframes for a tile nobody is looking at is the
/// PLI storm this demotion exists to stop. Visible <-> Focused changes
/// nothing about the chain, so it leaves the resync state alone. Pure, like
/// due_resyncs, so the transition table is pinned without a live session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PriorityResync {
    /// Unhide: ask for a keyframe now (due immediately, then throttled).
    Arm,
    /// Demote to Hidden: forget any pending keyframe request.
    Clears,
    /// No resync change (same class, or Visible <-> Focused).
    Unchanged,
}

fn priority_transition(old: Priority, new: Priority) -> PriorityResync {
    match (old, new) {
        (Priority::Hidden, Priority::Hidden) => PriorityResync::Unchanged,
        (Priority::Hidden, _) => PriorityResync::Arm,
        (_, Priority::Hidden) => PriorityResync::Clears,
        _ => PriorityResync::Unchanged,
    }
}

/// Whether a backlog-overflow flush arms a keyframe resync for a slot. A
/// Hidden slot's chain break is by design (it is not being decoded), so its
/// flush must not PLI its publisher: the unhide transition in set_priority
/// is the one place that re-arms. Pure, pinned by unit test.
fn backlog_flush_arms_resync(priority: Priority) -> bool {
    priority != Priority::Hidden
}

/// Whether the pre-IDR gate may arm a keyframe request for a slot now.
///
/// A Hidden slot never PLIs from the gate (the unhide transition in
/// [`Pipeline::set_priority`] arms its resync instead), and a visible slot is
/// throttled to one request per [`PRE_IDR_PLI_INTERVAL`]. Pure, so the throttle
/// and the Hidden rule are unit tests with no session.
fn pre_idr_should_arm_pli(priority: Priority, last: Option<Instant>, now: Instant) -> bool {
    priority != Priority::Hidden
        && last.is_none_or(|t| now.saturating_duration_since(t) >= PRE_IDR_PLI_INTERVAL)
}

/// The pre-IDR gate's decision for one scanned access unit: `true` when the
/// unit may reach the decoder (the slot is already past its first IDR, or this
/// unit carries one), `false` when it must be dropped before the decoder.
fn pre_idr_allows(awaiting_idr: bool, scan: &AnnexBScan) -> bool {
    !awaiting_idr || scan.has_idr
}

/// The pre-IDR gate's state transition after one decoder call:
/// `(clear_awaiting_idr, arm_resync)`.
///
/// An IDR the decoder accepted (`Ok`, picture or not) anchors the reference
/// chain: a hardware MFT commonly emits its picture on a later input, so the
/// gate clears and no keyframe is asked. A refused IDR (`Err`) keeps the gate
/// armed AND asks for a keyframe — otherwise a corrupt/parameter-less IDR on a
/// static share would leave the slot waiting forever with no PLI. A picture
/// never asks for a keyframe; a picture-less non-IDR asks (lost reference).
fn gate_transition(has_idr: bool, decoded_ok: bool, picture: bool) -> (bool, bool) {
    let clear_awaiting_idr = decoded_ok && has_idr;
    let arm_resync = !picture && !(has_idr && decoded_ok);
    (clear_awaiting_idr, arm_resync)
}

/// Build the buffer handed to the decoder for one access unit: an IDR that
/// lacks its own SPS or PPS gets both cached parameter sets prepended into
/// `scratch` (cleared and reused); every other unit — and an IDR when the cache
/// is incomplete — is borrowed unchanged, so the P-frame path never copies.
fn idr_decode_buffer<'a>(
    au: &'a [u8],
    scan: &AnnexBScan,
    cached_sps: Option<&[u8]>,
    cached_pps: Option<&[u8]>,
    scratch: &'a mut Vec<u8>,
) -> &'a [u8] {
    if scan.has_idr
        && (!scan.has_sps || !scan.has_pps)
        && let (Some(sps), Some(pps)) = (cached_sps, cached_pps)
    {
        scratch.clear();
        scratch.reserve(sps.len() + pps.len() + au.len());
        scratch.extend_from_slice(sps);
        scratch.extend_from_slice(pps);
        scratch.extend_from_slice(au);
        return &scratch[..];
    }
    au
}

/// A packet waiting for an earlier one. Encoded, with its own arrival instant so
/// the jitter and drift estimates still measure the wire rather than the hold.
struct Pending {
    rtp: u64,
    arrival: Duration,
    data: Vec<u8>,
}

/// One participant's decoded audio, kept between packets so the hot path does
/// not allocate at 50 packets a second.
struct AudioStream {
    decoder: OpusPure,
    pcm: Pcm,
    /// The bounded reorder stage: packets that arrived ahead of a gap, keyed by
    /// sequence number.
    pending: BTreeMap<u64, Pending>,
    /// The next sequence number to decode, or `None` until the first packet.
    next_seq: Option<u64>,
    /// The largest RTP timestamp seen, which is what a talkspurt is a jump from.
    last_rtp: Option<u64>,
    /// The latest arrival among everything received, for the reorder hold.
    newest_arrival: Duration,
    /// The bounded play-out buffer between the decoder and the mixer: the stage
    /// that holds the jitter margin and enforces the latency cap.
    jitter: JitterBuffer,
    packets: u64,
    plc_frames: u64,
    plc_bursts: u64,
    resets: u64,
    duplicates: u64,
    reorder_flushes: u64,
}

/// One participant's audio path, as the probe reports it: every queue on the
/// way from the wire to the speaker, and the counters that say whether any of
/// them is growing.
///
/// The stages are, in order: network → depacketiser → decoder → jitter buffer
/// → resampler → mixer → device ring. Only some of them are queues this crate
/// owns, and the shape says which is which:
///
/// - **Network** is [`jitter.arrival_delay_ms`](JitterStats::arrival_delay_ms),
///   the growth of `arrival - media` over the best this stream has seen. It is
///   the stage that produced the M2 defect, and it is the one no buffer of ours
///   can bound.
/// - **Depacketiser and decoder output** hold nothing: str0m hands up one whole
///   access unit per packet and the decode goes straight into the jitter
///   buffer, so `0` is the honest depth rather than a missing measurement.
/// - **Jitter buffer** is [`jitter_frames`](Self::jitter_frames), held at
///   [`target_frames`](Self::target_frames) and hard-capped at
///   [`JitterConfig::max_depth_frames`].
/// - **Resampler** is stateless in the queue sense; its phase is the
///   [`ratio`](JitterStats::ratio), so a drifting clock is visible without a
///   depth to report.
/// - **Mixer** is [`mixer_frames`](Self::mixer_frames), never past
///   [`crate::mixer::MAX_QUEUED_MS`].
/// - **Device ring** is the pipeline-level `device_queued_frames`, bounded by
///   the pacer at its cap and by the ring at its size.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AudioView {
    /// Opus packets handed to the jitter buffer.
    pub packets: u64,
    /// Frames synthesised by Opus packet-loss concealment.
    pub plc_frames: u64,
    /// Loss bursts that got concealment.
    pub plc_bursts: u64,
    /// Timestamp jumps treated as a new talkspurt.
    pub talkspurts: u64,
    /// Decoder history resets (after a talkspurt or a numbering break).
    pub resets: u64,
    /// Depth of the jitter buffer now, and the target it is held at.
    pub jitter_frames: usize,
    pub target_frames: usize,
    /// Depth of this participant's slice of the mixer, in device frames.
    pub mixer_frames: usize,
    /// Encoded packets held by the reorder stage now, and how many times it gave
    /// up on a hole and repaired it.
    pub reorder_packets: usize,
    pub reorder_flushes: u64,
    /// Duplicates and stragglers the timeline had already passed.
    pub duplicates: u64,
    /// Every jitter-buffer counter: loss, concealment, the drift ratio, resyncs.
    pub jitter: JitterStats,
    /// Estimated mouth-to-ear latency, ms: the arrival-delay trend plus the
    /// held jitter, mixer and device-ring depths. It excludes the network's
    /// base one-way delay, which needs a clock shared with the sender.
    pub mouth_to_ear_ms: f64,
}

/// Per-slot counters the decode report does not carry: how many units were
/// *offered* (including the ones the policy skipped), how many were skipped, how
/// many whole GOPs that cost, and how many ticks a tile showed the picture it
/// already had while new content went past it.
///
/// `skipped` alone does not say whether the governor *acted*: a throttled slot
/// drops whole GOPs, so its unit count is large while its picture changes at
/// half rate, and a `Skip`ped slot's count is large while its picture never
/// changes at all. `skipped_gops` and `frozen_frames` separate those.
#[derive(Clone, Copy, Debug, Default)]
struct Counter {
    offered: u64,
    skipped: u64,
    /// Skips that opened a GOP (a keyframe the policy refused). One per whole
    /// GOP dropped.
    skipped_gops: u64,
    /// Pictures this slot has ever produced, so "frozen" can exclude a tile that
    /// has never had one (a stream that failed to decode is a different fault).
    pictures: u64,
    /// Video units offered in the step being run.
    offered_tick: u64,
    /// Pictures produced in the step being run.
    decoded_tick: u64,
    /// Steps where video was offered, none of it produced a picture, and there
    /// was a picture to keep: the tile was frozen for that step's worth of time.
    frozen_frames: u64,
    /// Units the policy refused because the slot is Hidden. Counted beside
    /// skipped (which it is a subset of) so the demotion's effect is visible
    /// apart from load-driven skips -- and so a hidden slot that starts
    /// decoding again is obvious in the snapshot.
    hidden_decode_skipped: u64,
    /// FnF-6 decode telemetry: calls into the decoder, summed and peak
    /// decode time in ms, units the decoder refused, and the deepest video
    /// backlog sampled at drain points. Accumulated in decode_video / step.
    decode_calls: u64,
    decode_ms_total: f64,
    decode_ms_max: f64,
    errors: u64,
    backlog_max: usize,
    /// Video units dropped before the decoder by the pre-IDR gate: the slot
    /// had not decoded a picture since it (re)started and the unit was not an
    /// IDR. Kept apart from `errors`: these never reached a decoder.
    pre_idr_dropped: u64,
    /// CPU conversion/repack work on this slot's decode path: total ms over
    /// `convert_calls` pictures that reported a conversion (MF hardware decode
    /// only; OpenH264 reports none, so both stay 0).
    convert_ms_total: f64,
    convert_calls: u64,
}

/// What one pump produced. `frames` are the pictures decoded this step; the UI
/// keeps the latest per slot and draws it.
pub struct Step {
    pub frames: Vec<(usize, Arc<YuvFrame>)>,
    /// TRUE once ICE/DTLS are up and media may flow; goes false on a drop.
    pub connected: bool,
    /// False once the session is over and the caller must re-offer or leave.
    pub alive: bool,
}

/// A snapshot of everything the meeting screen shows about the media, as a
/// value. `Clone` so a stats panel can hold one while the pipeline runs on.
#[derive(Clone, Debug)]
pub struct Stats {
    pub report: DecodeReport,
    pub mix: MixStats,
    /// The audio clock's counters: blocks produced, catch-ups, resyncs, and the
    /// calls it refused because the device was at its cap.
    pub pacer: PaceStats,
    /// The device's backlog at the last [`Pipeline::audio_due`] call, in frames.
    pub device_queued_frames: u32,
    /// The device's own health, from [`Pipeline::observe_device`]: callbacks that
    /// starved (device xruns), backend errors, and ring frames dropped because
    /// the producer outran the device. A **device xrun** is not a jitter-buffer
    /// underrun: the first says the ring was drained faster than the pacer
    /// filled it, the second says the held delay in the jitter buffer was too
    /// small. Both are reportable, separately.
    pub device_underruns: u64,
    pub device_errors: u64,
    /// Backend xruns the backend recovered from. Kept beside the errors so a
    /// clean run's report does not read as a fault storm (the `errors=258` on a
    /// run whose audio never stopped).
    pub device_recoveries: u64,
    /// Transient backend position-query failures the stream survived (the
    /// pulse shim's `snd_pcm_avail_delay` EIO while WSLg re-negotiates the
    /// sink). Beside the recoveries and out of the error count, for the same
    /// reason.
    pub device_stalls: u64,
    pub device_dropped_frames: u64,
    pub budget_cores: f32,
    pub load_cores: f32,
    pub pressure: u8,
    pub connected: bool,
    pub slots: Vec<SlotView>,
}

/// One participant's line in the stats panel.
#[derive(Clone, Debug)]
pub struct SlotView {
    pub label: String,
    pub priority: Priority,
    pub action: DecodeAction,
    pub offered: u64,
    /// Pictures this slot's decoder produced — access units that became a frame.
    pub pictures: u64,
    pub skipped: u64,
    /// Of `skipped`, the ones that opened a GOP: whole GOPs the governor dropped.
    pub skipped_gops: u64,
    /// Pump steps this tile kept the picture it already had while video kept
    /// arriving for it — the visible symptom of a governor that went too far, or
    /// of a decoder that stopped. One per step, not per frame, so it does not
    /// depend on the publisher's frame rate.
    pub frozen_frames: u64,
    /// Of skipped, the units refused because this slot is Hidden: the
    /// pagination demotion's count, kept apart from load-driven skips.
    pub hidden_decode_skipped: u64,
    /// FnF-6 decode telemetry: mean and peak decode ms over every decode
    /// call this slot has made (0.0 before the first), units the decoder
    /// refused, the backlog now and the deepest backlog sampled at drain
    /// points, the resolved backend name ('none' until a decoder exists),
    /// and the MF friendly name when one is in force.
    pub decode_ms_avg: f32,
    pub decode_ms_max: f32,
    /// Units dropped before the decoder by the pre-IDR gate (cumulative).
    pub pre_idr_dropped: u64,
    /// Cumulative average ms of the CPU conversion/repack work on this slot's
    /// decode path: 0.0 for the OpenH264 path, the measured NV12→I420 repack
    /// for the MF hardware path.
    pub convert_ms_avg: f32,
    pub errors: u64,
    pub backlog: usize,
    pub backlog_max: usize,
    pub backend: &'static str,
    pub mft_name: Option<String>,
    /// The participant's audio path, `None` until its first packet arrives.
    pub audio: Option<AudioView>,
}

/// The pipeline. Built from a connected [`Subscriber`]; the session owns the
/// socket, this owns everything downstream of it.
pub struct Pipeline {
    subscriber: Subscriber,
    video: Vec<Option<AutoH264Decoder>>,
    audio: Vec<Option<AudioStream>>,
    mixer: Mixer,
    report: DecodeReport,
    policy: LayerPolicy,
    counters: Vec<Counter>,
    /// Per-slot GOP/chain history for the policy's throttle decision: which GOP
    /// is in progress and whether the decoder's chain reaches the last unit.
    states: Vec<DecodeState>,
    priorities: Vec<Priority>,
    /// A reusable device buffer, sized once from the mixer's format.
    mix_buf: Vec<f32>,
    /// The instant arrival times are measured from. str0m's `network_time` is
    /// on the process's monotonic clock, so subtracting this gives a packet's
    /// journey time without a second clock to keep in step.
    start: Instant,
    /// The audio clock. The receive loop wakes on the network; the speaker
    /// consumes on its own clock, and this is what stops production from
    /// running at the loop's rate instead of the device's (the M2 defect).
    pacer: AudioPacer,
    /// Frames in one device block: [`BLOCK_MS`] at the mixer's rate.
    block_frames: usize,
    /// The device clock at the last [`Pipeline::audio_due`] call, measured from
    /// [`Pipeline::start`]. The play-out stage needs a clock that ticks even
    /// when no packet arrives — that is what expires a reorder hold at the end
    /// of a talkspurt — and the pacer already computes it.
    elapsed: Duration,
    /// The device's backlog at the last [`Pipeline::audio_due`] call. The
    /// pipeline cannot ask the device itself; the caller that owns it says.
    device_queued_frames: u32,
    /// The device's own health counters, reported by
    /// [`observe_device`](Self::observe_device) from the caller that owns the
    /// speaker: callbacks that starved (the device xrun), backend errors, and
    /// ring frames the producer could not fit. Kept apart from the jitter
    /// buffer's underruns so the audio line can say *which* stage starved.
    device_underruns: u64,
    device_errors: u64,
    device_recoveries: u64,
    device_stalls: u64,
    device_dropped_frames: u64,
    /// Scratch for pulling one block out of one participant's jitter buffer.
    pull_buf: Vec<f32>,
    /// The jitter-buffer sizing every participant's stream is built with. The
    /// product default; [`with_jitter`](Self::with_jitter) swaps it for a
    /// measurement run.
    jitter_cfg: JitterConfig,
    /// "Record everything" (spec 2.3): the per-stage taps, or `None` when
    /// `OPENROOM_RECORD` is unset. Off costs one `Option` check per tap site.
    recorder: Option<Recorder>,
    /// Per-slot video budget for the current [`step`](Self::step).
    video_seen: Vec<StepBudget>,
    /// How long one step may spend decoding video, shared by every slot. The
    /// product default is [`STEP_DECODE_BUDGET`]; [`with_step_budget`](Self::with_step_budget)
    /// swaps it for a measurement run (or for a test that wants the deferral to
    /// fire on a host whose decoder is faster than the budget).
    step_budget: Duration,
    /// Per-slot video units the wall budget deferred this step, kept in order so
    /// the chain survives into the next step. Bounded by [`MAX_VIDEO_BACKLOG`];
    /// past that the slot is genuinely behind and is flushed and resynced.
    video_backlog: Vec<VecDeque<Media>>,
    /// Slots whose chain a flushed backlog broke and that still need a fresh
    /// keyframe. A persistent flag rather than a per-step list: the request is
    /// throttled, so a step that lands inside the throttle window must not
    /// forget the need — the decoder would stay broken with nothing asking.
    resync_wanted: Vec<bool>,
    /// When each slot may next be asked for a keyframe (see [`RESYNC_INTERVAL`]).
    resync_due: Vec<Option<Instant>>,
    /// Per-slot pre-IDR gate: true until the slot's decoder has produced its
    /// first picture since the slot (re)started. Non-IDR units arriving while
    /// true are dropped before the decoder (counted as `pre_idr_dropped`), so a
    /// decoder with no reference chain is never fed deltas it cannot use.
    awaiting_idr: Vec<bool>,
    /// Per-slot cache of the most recent SPS and PPS NALs (start code
    /// included), refreshed from any AU that carries them. Used to prepend
    /// missing parameter sets to an IDR so a mid-stream joiner can decode it.
    sps: Vec<Option<Vec<u8>>>,
    pps: Vec<Option<Vec<u8>>>,
    /// When the pre-IDR gate last armed a keyframe request for each slot (the
    /// [`PRE_IDR_PLI_INTERVAL`] throttle).
    pre_idr_pli_at: Vec<Option<Instant>>,
    /// Reusable buffer for the SPS+PPS+IDR prepend; used only on an IDR that
    /// lacks its own parameter sets, never on the P-frame path.
    pre_idr_scratch: Vec<u8>,
    connected: bool,
}

impl Pipeline {
    /// Build the pipeline for a subscriber the caller has already connected.
    ///
    /// `mix_rate`/`mix_channels` are the device's, so the mixer resamples once
    /// here rather than the app converting every buffer it plays.
    pub fn new(
        subscriber: Subscriber,
        mix_rate: u32,
        mix_channels: u16,
        budget_cores: f32,
    ) -> Result<Self, MixError> {
        let mixer = Mixer::new(mix_rate, mix_channels)?;
        let block_frames = (mix_rate * BLOCK_MS / 1000).max(1) as usize;
        let n = subscriber.slots().len();
        let now = Instant::now();
        Ok(Self {
            subscriber,
            video: (0..n).map(|_| None).collect(),
            audio: (0..n).map(|_| None).collect(),
            mixer,
            report: DecodeReport::default(),
            policy: LayerPolicy::new(budget_cores),
            counters: vec![Counter::default(); n],
            states: vec![DecodeState::default(); n],
            priorities: vec![Priority::Visible; n],
            mix_buf: Vec::new(),
            start: now,
            pacer: AudioPacer::new(now, PaceConfig::audio(mix_rate, block_frames)),
            block_frames,
            elapsed: Duration::ZERO,
            device_queued_frames: 0,
            device_underruns: 0,
            device_errors: 0,
            device_recoveries: 0,
            device_stalls: 0,
            device_dropped_frames: 0,
            pull_buf: vec![0.0; block_frames],
            jitter_cfg: JitterConfig::lan(),
            recorder: None,
            video_seen: vec![StepBudget::new(now); n],
            step_budget: STEP_DECODE_BUDGET,
            video_backlog: (0..n).map(|_| VecDeque::new()).collect(),
            resync_wanted: vec![false; n],
            resync_due: vec![None; n],
            awaiting_idr: vec![true; n],
            sps: vec![None; n],
            pps: vec![None; n],
            pre_idr_pli_at: vec![None; n],
            pre_idr_scratch: Vec::new(),
            connected: false,
        })
    }

    /// Size every participant's jitter buffer with `cfg` instead of the product
    /// default. The streams are built lazily on their first packet, so this must
    /// be called before the pipeline steps; the sweep applies its policy here.
    pub fn with_jitter(mut self, cfg: JitterConfig) -> Self {
        self.jitter_cfg = cfg;
        self
    }

    /// Measurement override for the per-step video budget: how long one
    /// [`step`](Self::step) may spend decoding before it defers the rest. The
    /// product default is [`STEP_DECODE_BUDGET`]; a measurement run, or a test
    /// that wants the deferral to fire on a host whose decoder is faster than the
    /// budget, sets it explicitly.
    pub fn with_step_budget(mut self, budget: Duration) -> Self {
        self.step_budget = budget;
        self
    }

    /// Attach the "record everything" taps (spec 2.3). The pipeline holds a
    /// clone; the caller keeps the original to [`Recorder::finish`] on the way
    /// out. `None` is the product default.
    pub fn with_recorder(mut self, rec: Option<Recorder>) -> Self {
        self.recorder = rec;
        self
    }

    /// A clone of the recorder, for the device tap at the submission point
    /// (`Playback::write`), which happens outside this crate.
    pub fn recorder(&self) -> Option<Recorder> {
        self.recorder.clone()
    }

    /// Measurement override for the device-side lead: the pacer's backlog cap,
    /// in milliseconds, rounded down to whole 20 ms blocks and clamped to the
    /// 40 ms prefill and the 160 ms ring. The product default is 80 ms
    /// (`PaceConfig::audio`); the ring-depth experiment drives 60 and 100 ms.
    pub fn with_lead_ms(mut self, ms: u64) -> Self {
        let blocks = ((ms / u64::from(BLOCK_MS)) as usize).clamp(2, 8);
        self.pacer.set_cap_blocks(blocks);
        self
    }

    /// The participants being watched, in offer order. Also the index space of
    /// [`Step::frames`].
    pub fn slots(&self) -> &[Slot] {
        self.subscriber.slots()
    }

    /// The decoder's mixer, for a caller that wants the device format.
    pub fn sample_rate(&self) -> u32 {
        self.mixer.sample_rate()
    }

    pub fn channels(&self) -> u16 {
        self.mixer.channels()
    }

    /// Retarget the mixer at a new output device's format.
    ///
    /// A speaker switch swaps the device under a running meeting, and the new
    /// device may run at a different rate or width than the mixer was built for.
    /// Rebuilding the mixer and the block cadence here keeps
    /// [`mix_block`](Self::mix_block) producing exactly what
    /// [`Playback::write`](crate::playback::Playback::write) expects, with no
    /// resampling in the app. Only the mixer and the block size change: the
    /// participants' jitter buffers run at the crate's internal rate and the
    /// mixer resamples on push, so the decode state is untouched.
    pub fn retarget_output(&mut self, mix_rate: u32, mix_channels: u16) -> Result<(), MixError> {
        self.mixer = Mixer::new(mix_rate, mix_channels)?;
        self.block_frames = (mix_rate * BLOCK_MS / 1000).max(1) as usize;
        self.pull_buf = vec![0.0; self.block_frames];
        self.mix_buf.clear();
        // Re-anchor the play-out clock at the new cadence. `start` is left
        // alone, so the device-time estimate keeps running across the switch.
        let now = Instant::now();
        self.pacer = AudioPacer::new(now, PaceConfig::audio(mix_rate, self.block_frames));
        Ok(())
    }
    /// How this stream ranks, for the governor's table.
    ///
    /// The transition also maintains the slot's keyframe resync (see
    /// priority_transition): unhiding arms it so the slot resumes on a
    /// fresh keyframe instead of waiting for the publisher's next IDR, and
    /// demoting to Hidden clears it so a paginated-away tile never PLIs.
    pub fn set_priority(&mut self, slot: usize, priority: Priority) {
        let Some(p) = self.priorities.get_mut(slot) else {
            return;
        };
        let transition = priority_transition(*p, priority);
        *p = priority;
        match transition {
            PriorityResync::Arm => {
                self.resync_wanted[slot] = true;
                self.resync_due[slot] = None;
            }
            PriorityResync::Clears => {
                self.resync_wanted[slot] = false;
                self.resync_due[slot] = None;
            }
            PriorityResync::Unchanged => {}
        }
    }

    /// How many slots are currently Hidden -- paginated away, or screens
    /// nobody is watching. The stats snapshot carries the class per slot in
    /// SlotView::priority; this is the total, for callers that only want
    /// the demotion's size.
    pub fn hidden_slots(&self) -> usize {
        self.priorities
            .iter()
            .filter(|p| **p == Priority::Hidden)
            .count()
    }

    /// Ask the publisher of `slot` for a keyframe now.
    ///
    /// The Stage needs this: a screen route the SFU is holding behind its
    /// first-keyframe gate produces no frames and no sequence hole, so the
    /// decode path never notices the stream is missing and never asks. One
    /// request when the Stage resolves — including on a late join, where the
    /// presenter is already set when this client connects — is what gets the
    /// screen moving.
    pub fn request_keyframe(&mut self, slot: usize) {
        let _ = self.subscriber.request_keyframe(slot);
    }

    /// Move this participant's level, or mute it with `0.0`.
    pub fn set_gain(&mut self, slot: usize, gain: f32) {
        if let Some(s) = self.subscriber.slots().get(slot) {
            self.mixer.set_gain(&s.label, gain);
        }
    }

    /// Report the measured decode load (cores) and how long it has held, so the
    /// governor can step. Returns true if the decision level changed.
    pub fn observe_load(&mut self, load_cores: f32, dt: Duration) -> bool {
        self.policy.observe(load_cores, dt)
    }

    /// Fix the governor's decision level, for a measurement run that has to hold
    /// a state this host cannot reach (see [`LayerPolicy::pin`]). Not called on
    /// the product path.
    pub fn pin_governor(&mut self, pressure: u8) {
        self.policy.pin(pressure);
    }

    /// Pump the session once and decode what arrived.
    pub fn step(&mut self, wait: Duration) -> Step {
        let pump = self.subscriber.pump(wait);
        let mut frames = Vec::new();
        // A fresh step: every slot may hand the decoder up to the budget again, and
        // all slots share one deadline. The deadline is measured from here, after
        // the socket read, so packet parsing cannot eat the decode budget and a
        // step that finds nothing to decode still returns at once.
        let deadline = Instant::now() + self.step_budget;
        for b in &mut self.video_seen {
            b.reset(deadline);
        }
        // Drain what an earlier step deferred first, in order. These units are
        // contiguous with the last picture decoded, so decoding them keeps the
        // chain the budget deferred rather than broke; draining before this
        // step's arrivals preserves per-slot order (older queued units first).
        for slot in 0..self.video_backlog.len() {
            // FnF-6: sample backlog depth at the drain point (before and after
            // this slot's drain) so the peak is on record in SlotView.
            self.counters[slot].backlog_max = self.counters[slot]
                .backlog_max
                .max(self.video_backlog[slot].len());
            while let Some(m) = self.video_backlog[slot].pop_front() {
                if self.video_unit(m, true, &mut frames) {
                    continue;
                }
                // The budget is spent again: `video_unit` put the unit back at
                // the front, so this slot waits for the next step.
                break;
            }
            self.counters[slot].backlog_max = self.counters[slot]
                .backlog_max
                .max(self.video_backlog[slot].len());
        }
        for event in pump.events {
            match event {
                Event::Connected => self.connected = true,
                Event::Disconnected => self.connected = false,
                Event::Media(m) => self.on_media(m, &mut frames),
            }
        }
        // A slot whose chain broke — a policy drop, a unit that decoded to no
        // picture, or a queue that overflowed — is asked for one IDR so the
        // decoder resumes on a frame it still has, but no faster than the
        // session's own loss throttle: a decoder that stays behind must not turn
        // each step into a PLI. The flag stays set until a keyframe is actually
        // decoded, so a throttled step does not forget the need.
        for slot in due_resyncs(&self.resync_wanted, &mut self.resync_due, Instant::now()) {
            let _ = self.subscriber.request_keyframe(slot);
            if self.awaiting_idr[slot] {
                // The pre-IDR gate owns the PLI cadence for a slot still
                // awaiting its first decodable IDR (500 ms, see
                // PRE_IDR_PLI_INTERVAL); the sweep's 300 ms repeat would ask
                // faster than that gate allows. The gate re-arms on the next
                // pre-IDR drop once its interval has passed.
                self.resync_wanted[slot] = false;
            }
        }
        // Keyframe requests the session made on its own (a gap on the wire) are
        // real and belong in the report; the session owns the counter, so sync.
        self.report.keyframe_requests = self
            .subscriber
            .slots()
            .iter()
            .map(|s| s.stats.keyframe_requests)
            .sum();
        // Freeze accounting, once per step: a tile that was offered video, took
        // none of it, and already had a picture to keep was frozen for this
        // step. Counting steps rather than frames keeps it independent of the
        // publisher's frame rate.
        for (i, c) in self.counters.iter_mut().enumerate() {
            c.backlog_max = c.backlog_max.max(self.video_backlog[i].len());
            // A Hidden slot holds its last picture by design, not by fault:
            // counting it frozen would report the pagination demotion as a
            // decode failure. Its ticks still reset.
            if self.priorities[i] != Priority::Hidden
                && c.offered_tick > 0
                && c.decoded_tick == 0
                && c.pictures > 0
            {
                c.frozen_frames += 1;
            }
            c.offered_tick = 0;
            c.decoded_tick = 0;
        }
        Step {
            frames,
            connected: self.connected,
            alive: pump.alive,
        }
    }

    /// How many device blocks may be produced now, from the audio clock.
    ///
    /// `queued_frames` is the speaker's own backlog
    /// ([`Playback::queued_frames`](crate::playback::Playback::queued_frames)).
    /// At most [`MAX_CATCHUP_BLOCKS`](crate::pacing::MAX_CATCHUP_BLOCKS) are due
    /// after a late wake-up, and none while the device is at its cap. A caller
    /// with a null sink passes zero and the wall clock alone paces it.
    pub fn audio_due(&mut self, now: Instant, queued_frames: u32) -> usize {
        self.device_queued_frames = queued_frames;
        self.elapsed = now.saturating_duration_since(self.start);
        self.pacer.due(now, queued_frames)
    }

    /// Record the speaker's own health counters, for the per-minute audio line
    /// and the probe: callbacks that starved (the device xrun), backend errors,
    /// and ring frames the producer could not fit. The pipeline cannot ask the
    /// device; the caller that owns it says, exactly as for
    /// [`audio_due`](Self::audio_due)'s backlog.
    pub fn observe_device(
        &mut self,
        underruns: u64,
        errors: u64,
        recoveries: u64,
        stalls: u64,
        dropped_frames: u64,
    ) {
        self.device_underruns = underruns;
        self.device_errors = errors;
        self.device_recoveries = recoveries;
        self.device_stalls = stalls;
        self.device_dropped_frames = dropped_frames;
    }

    /// Frames in one block [`mix_block`](Self::mix_block) produces.
    pub fn block_frames(&self) -> usize {
        self.block_frames
    }

    /// Produce exactly one device block: pull one block from every participant's
    /// jitter buffer into the mixer, then mix.
    ///
    /// Pulling here rather than pushing at arrival is the fix for the M2 defect.
    /// A network-driven loop decodes faster than real time whenever more than
    /// one packet arrives per device period; a push per decoded packet fills the
    /// mixer (and then the device ring) with audio that has nowhere to go until
    /// the speaker catches up, which is minutes of delay in ten minutes of
    /// speech. Pulling one block per *device* block makes the jitter buffer the
    /// only place audio waits, and it waits a bounded time there.
    pub fn mix_block(&mut self) -> Result<&[f32], MixError> {
        if self.pull_buf.len() != self.block_frames {
            self.pull_buf.resize(self.block_frames, 0.0);
        }
        for i in 0..self.audio.len() {
            let Some(stream) = self.audio[i].as_mut() else {
                continue;
            };
            // The device clock ticks the reorder stage before the pull, so a
            // hole at the end of the last talkspurt is repaired now rather than
            // waiting for a packet that may be seconds away.
            stream.tick(self.elapsed, &mut self.report, self.recorder.as_ref());
            let _ = stream.jitter.play(&mut self.pull_buf);
            if let Some(rec) = &self.recorder {
                // After the jitter buffer, before the mixer's resampler.
                rec.tap_jitter(&self.pull_buf, RATE, 1);
            }
            let label = &self.subscriber.slots()[i].label;
            // A mono 48 kHz block into the device's format. A format error would
            // be a bug in this crate, not in the stream: the jitter buffer is
            // built at `RATE` with one channel.
            let _ = self.mixer.push_mono(label, &self.pull_buf, RATE);
        }
        let want = self.block_frames * usize::from(self.mixer.channels());
        if self.mix_buf.len() != want {
            self.mix_buf.resize(want, 0.0);
        }
        self.mixer.mix(&mut self.mix_buf)?;
        if let Some(rec) = &self.recorder {
            // After the mixer: downstream of the resampler, and the same buffer
            // `Pipeline::mix_block` hands back for the device write.
            rec.tap_mix(
                &self.mix_buf,
                self.mixer.sample_rate(),
                self.mixer.channels(),
            );
        }
        Ok(&self.mix_buf)
    }

    /// Everything the screen shows, as one value.
    pub fn stats(&self) -> Stats {
        let rate = f64::from(self.mixer.sample_rate());
        let device_ms = f64::from(self.device_queued_frames) / rate * 1000.0;
        let slots = self
            .subscriber
            .slots()
            .iter()
            .enumerate()
            .map(|(i, slot)| {
                let audio = self.audio[i].as_ref().map(|stream| {
                    let jitter = stream.jitter.stats();
                    let jitter_frames = stream.jitter.depth();
                    let mixer_frames = self.mixer.queued_frames(&slot.label).unwrap_or(0);
                    AudioView {
                        packets: stream.packets,
                        plc_frames: stream.plc_frames,
                        plc_bursts: stream.plc_bursts,
                        talkspurts: stream.jitter.stats().talkspurts,
                        resets: stream.resets,
                        jitter_frames,
                        target_frames: stream.jitter.target_frames(),
                        mixer_frames,
                        reorder_packets: stream.pending.len(),
                        reorder_flushes: stream.reorder_flushes,
                        duplicates: stream.duplicates,
                        jitter,
                        mouth_to_ear_ms: jitter.arrival_delay_ms
                            + jitter_frames as f64 / f64::from(RATE) * 1000.0
                            + mixer_frames as f64 / rate * 1000.0
                            + device_ms,
                    }
                });
                let counter = &self.counters[i];
                let decoder = self.video[i].as_ref();
                SlotView {
                    label: slot.label.clone(),
                    priority: self.priorities[i],
                    action: self.policy.action(self.priorities[i]),
                    offered: counter.offered,
                    pictures: counter.pictures,
                    skipped: counter.skipped,
                    skipped_gops: counter.skipped_gops,
                    frozen_frames: counter.frozen_frames,
                    hidden_decode_skipped: counter.hidden_decode_skipped,
                    decode_ms_avg: if counter.decode_calls > 0 {
                        (counter.decode_ms_total / counter.decode_calls as f64) as f32
                    } else {
                        0.0
                    },
                    decode_ms_max: counter.decode_ms_max as f32,
                    pre_idr_dropped: counter.pre_idr_dropped,
                    convert_ms_avg: if counter.convert_calls > 0 {
                        (counter.convert_ms_total / counter.convert_calls as f64) as f32
                    } else {
                        0.0
                    },
                    errors: counter.errors,
                    backlog: self.video_backlog[i].len(),
                    backlog_max: counter.backlog_max,
                    backend: decoder
                        .map(|d| d.resolved_backend().name())
                        .unwrap_or("none"),
                    mft_name: decoder.and_then(|d| d.selected_mft_name().map(str::to_string)),
                    audio,
                }
            })
            .collect();
        Stats {
            report: self.report,
            mix: self.mixer.stats(),
            pacer: self.pacer.stats(),
            device_queued_frames: self.device_queued_frames,
            device_underruns: self.device_underruns,
            device_errors: self.device_errors,
            device_recoveries: self.device_recoveries,
            device_stalls: self.device_stalls,
            device_dropped_frames: self.device_dropped_frames,
            budget_cores: self.policy.budget_cores(),
            load_cores: self.policy.load(),
            pressure: self.policy.pressure(),
            connected: self.connected,
            slots,
        }
    }

    /// One access unit: apply the policy, decode if allowed, and account for it.
    fn on_media(&mut self, m: Media, frames: &mut Vec<(usize, Arc<YuvFrame>)>) {
        let slot = m.slot;
        self.counters[slot].offered += 1;

        if !m.contiguous {
            self.report.note_gap();
        }

        if m.kind == Kind::Video {
            // Offered, whether or not the governor lets it through and whether
            // or not the wall budget defers it. A tile whose video is dropped is
            // exactly the tile that can end the step frozen, so this counts
            // offer-before-decision, not decode-after.
            self.counters[slot].offered_tick += 1;
            // Step 6D's arrival stamp: the socket-to-pipeline edge. `ts` is the
            // RTP timestamp, shared with the SFU's `in`/`out` lines, so a frame
            // can be followed from publish to decode.
            crate::trace::emit(
                "arr",
                format_args!(
                    ",\"ts\":{},\"seq\":{},\"contig\":{},\"slot\":{},\"kf\":{},\"net\":{}",
                    m.time.numer(),
                    m.seq,
                    m.contiguous,
                    slot,
                    m.keyframe,
                    crate::trace::UnixMsOf(m.network_time)
                ),
            );
            self.video_unit(m, false, frames);
        } else {
            // Audio is never deferred or skipped: it is a few percent of the
            // load and a dropped word is worse than a dropped frame. The
            // policy's pressure is about video; the mixer's own bounds cover the
            // audio path.
            self.decode_audio(slot, &m);
        }
    }

    /// Apply the per-step wall budget and the governor to one video unit.
    ///
    /// A unit the budget cannot fit is queued — at the front when it is the head
    /// of the slot's backlog being drained this step (`at_front`), at the back
    /// when it is a fresh arrival — so the slot's chain stays contiguous into the
    /// next step and the picture still arrives, just later. Only a queue that is
    /// already full is a genuine drop: the slot is more than [`MAX_VIDEO_BACKLOG`]
    /// behind, so its queue and this unit are discarded and one keyframe is
    /// asked for through the existing throttle.
    ///
    /// Returns true when the unit was consumed (decoded or dropped), false when
    /// it was queued for a later step.
    fn video_unit(
        &mut self,
        m: Media,
        at_front: bool,
        frames: &mut Vec<(usize, Arc<YuvFrame>)>,
    ) -> bool {
        let slot = m.slot;
        if !self.video_seen[slot].admit(Instant::now()) {
            let Err(m) = queue_refused(&mut self.video_backlog[slot], m, at_front) else {
                return false;
            };
            // More than the queue can hold: the slot cannot catch up. Drop the
            // whole queue and this unit, break the chain the drop tore, and ask
            // for a keyframe — the same recovery a trimmed backlog used to need.
            // Every dropped unit is counted, not just the one that overflowed:
            // they were offered and will never become pictures, so leaving them
            // out would make the skip total undercount a flush by the whole
            // queue depth.
            self.counters[slot].skipped += 1;
            if m.keyframe {
                self.counters[slot].skipped_gops += 1;
            }
            let flushed = 1 + self.video_backlog[slot].len();
            for queued in self.video_backlog[slot].drain(..) {
                self.counters[slot].skipped += 1;
                if queued.keyframe {
                    self.counters[slot].skipped_gops += 1;
                }
            }
            self.states[slot].break_chain();
            if backlog_flush_arms_resync(self.priorities[slot]) {
                self.resync_wanted[slot] = true;
            } else {
                // A Hidden slot flushed by overflow: its units were skipped
                // by the same demotion that skips its decode, so count them
                // there and arm nothing (see backlog_flush_arms_resync).
                self.counters[slot].hidden_decode_skipped +=
                    u64::try_from(flushed).unwrap_or(u64::MAX);
            }
            return true;
        }
        // The decision carries per-stream GOP/chain state: `Throttle` drops
        // whole GOPs and `Skip` drops everything, either of which leaves the
        // decoder to resume on a keyframe rather than on a unit whose
        // reference went with it.
        let priority = self.priorities[slot];
        let action = self.policy.action(priority);
        if !action.decode(m.keyframe, &mut self.states[slot]) {
            self.counters[slot].skipped += 1;
            if m.keyframe {
                // A refused keyframe is a refused GOP: `Throttle` drops whole
                // GOPs and `Skip` drops everything, so this is the point at
                // which the governor's decision became a missing picture
                // rather than a smaller one.
                self.counters[slot].skipped_gops += 1;
            }
            if priority == Priority::Hidden {
                // A hidden slot is skipped by design (pagination), not by a
                // broken chain: arming a resync here would PLI the publisher
                // forever for a tile nobody can see (~3.3/s per slot at the
                // 300 ms sweep). The unhide transition in set_priority arms
                // the resync when the tile comes back. No screen-slot special
                // case is needed: the Stage arrives Focused via
                // stage_priorities and is never Hidden, so a Hidden screen
                // is by construction not the Stage.
                self.counters[slot].hidden_decode_skipped += 1;
            } else {
                // A policy-refused unit leaves the slot with no picture (Skip
                // pins it there); keep PLI-ing via the existing resync sweep.
                // Throttle refusals and pressure-driven Skip for Visible or
                // Focused keep this behaviour exactly.
                self.resync_wanted[slot] = true;
            }
            return true;
        }
        let before = frames.len();
        self.decode_video(slot, &m, frames);
        if frames.len() > before {
            self.counters[slot].pictures += 1;
            self.counters[slot].decoded_tick += 1;
        }
        true
    }

    fn decode_video(&mut self, slot: usize, m: &Media, frames: &mut Vec<(usize, Arc<YuvFrame>)>) {
        // Pillar A: pre-IDR gate. Scan the Annex-B unit (only SPS/PPS NALs are
        // ever cloned; a P-frame's slices are only inspected) and refresh the
        // slot's parameter-set cache before deciding anything.
        let mut scan = scan_annexb(&m.data);
        if let Some(sps) = scan.sps.take() {
            self.sps[slot] = Some(sps);
        }
        if let Some(pps) = scan.pps.take() {
            self.pps[slot] = Some(pps);
        }
        if !pre_idr_allows(self.awaiting_idr[slot], &scan) {
            // A slot that has not decoded a picture since it (re)started drops
            // every non-IDR unit before the decoder: a decoder with no
            // reference chain would only turn it into an error. Counted apart
            // from the decode report (`pre_idr_dropped` only) — record_video is
            // deliberately NOT called, so neither `units` nor `errors` moves
            // for a unit the decoder never saw. Ask for a keyframe through the
            // existing resync sweep, throttled to PRE_IDR_PLI_INTERVAL and
            // never for a Hidden slot (the unhide transition arms its resync).
            self.counters[slot].pre_idr_dropped += 1;
            self.report.pre_idr_dropped += 1;
            let now = Instant::now();
            if pre_idr_should_arm_pli(self.priorities[slot], self.pre_idr_pli_at[slot], now) {
                self.pre_idr_pli_at[slot] = Some(now);
                self.resync_wanted[slot] = true;
                self.resync_due[slot] = None;
            }
            return;
        }
        if self.video[slot].is_none() {
            match AutoH264Decoder::new() {
                Ok(dec) => self.video[slot] = Some(dec),
                Err(_) => {
                    // A decoder that cannot be built is a fault, not a bad
                    // frame: count it as an error and move on rather than
                    // tearing the meeting down.
                    let counts = &mut self.report.video[0];
                    counts.units += 1;
                    counts.errors += 1;
                    self.counters[slot].errors += 1;
                    return;
                }
            }
        }
        // On an IDR missing its own parameter sets, prepend the cached SPS+PPS
        // into the reusable scratch buffer; every other unit is borrowed
        // straight from `m.data`.
        let decode_buf = idr_decode_buffer(
            &m.data,
            &scan,
            self.sps[slot].as_deref(),
            self.pps[slot].as_deref(),
            &mut self.pre_idr_scratch,
        );
        let decoder = self.video[slot].as_mut().expect("just built");
        let path = decoder.path();
        let backend_before = decoder.resolved_backend();
        let started = Instant::now();
        let decoded = decoder.decode(decode_buf);
        let decode_ms = started.elapsed().as_secs_f64() * 1000.0;
        let backend_after = decoder.resolved_backend();
        let convert_us = decoder.take_convert_us();
        // Pillar B: a runtime hardware fallback inside the wrapper changed the
        // resolved backend. The fresh software decoder has no reference chain,
        // so re-arm the pre-IDR gate, drop the cached parameter sets (the new
        // decoder needs fresh ones) and ask for a keyframe immediately when the
        // slot is visible.
        let fell_back = backend_before != backend_after;
        // FnF-6: per-slot decode telemetry (SlotView). Recorded for every
        // attempt, picture or not; a refused unit also lands in errors so
        // the per-slot line can attribute DecodeReport errors honestly.
        self.counters[slot].decode_calls += 1;
        self.counters[slot].decode_ms_total += decode_ms;
        self.counters[slot].decode_ms_max = self.counters[slot].decode_ms_max.max(decode_ms);
        if let Some(us) = convert_us {
            self.counters[slot].convert_calls += 1;
            self.counters[slot].convert_ms_total += f64::from(us) / 1000.0;
        }
        if decoded.is_err() {
            self.counters[slot].errors += 1;
        }
        let picture = matches!(&decoded, Ok(Some(_)));
        let (clear_gate, arm_resync) = gate_transition(scan.has_idr, decoded.is_ok(), picture);
        // An IDR the decoder accepted anchors the reference chain even when a
        // hardware MFT has not emitted its picture yet (its output commonly
        // lands on a later input); P-frames after it are valid and drain it.
        // Only an Err (refused IDR) keeps the gate armed — and that case arms
        // the resync below so a bad IDR is retried instead of stalling.
        if clear_gate {
            self.awaiting_idr[slot] = false;
        }
        if let Some(frame) = self.report.record_video(path, decoded) {
            frames.push((slot, Arc::new(frame)));
            // Step 6D's publish stamp: this picture is the one `generation`
            // will carry to the Stage on the same pass. `ts` ties it back to
            // the `arr` line for the same access unit.
            crate::trace::emit(
                "dec",
                format_args!(
                    ",\"slot\":{},\"ts\":{},\"ms\":{decode_ms:.3},\"kf\":{}",
                    slot,
                    m.time.numer(),
                    m.keyframe
                ),
            );
            if m.keyframe {
                // A fresh IDR re-anchors the chain: nothing left to resync, and
                // the next flush may ask at once rather than waiting out a
                // throttle window that belonged to the old break.
                self.resync_wanted[slot] = false;
                self.resync_due[slot] = None;
            }
        } else if !m.data.is_empty() && arm_resync {
            // A unit that decoded to no picture (and was not an accepted IDR,
            // whose picture may simply be delayed by a hardware decoder) means
            // this decoder lost its reference or refused the unit. Ask for a
            // keyframe through the same resync throttle a flushed backlog uses
            // (`step` makes the request).
            self.resync_wanted[slot] = true;
        }
        if fell_back {
            // A backend fallback overrides the keyframe clear above: the new
            // decoder has never seen a picture, so it waits for an IDR and the
            // publisher is asked at once.
            self.awaiting_idr[slot] = true;
            self.sps[slot] = None;
            self.pps[slot] = None;
            self.pre_idr_pli_at[slot] = None;
            if self.priorities[slot] != Priority::Hidden {
                self.resync_wanted[slot] = true;
                self.resync_due[slot] = None;
            }
        }
    }

    fn decode_audio(&mut self, slot: usize, m: &Media) {
        if self.audio[slot].is_none() {
            let stream = match OpusPure::new(OPUS_RATE, 1) {
                Ok(decoder) => Some(AudioStream {
                    decoder,
                    pcm: Pcm::new(OPUS_RATE, 1),
                    pending: BTreeMap::new(),
                    next_seq: None,
                    last_rtp: None,
                    newest_arrival: Duration::ZERO,
                    jitter: JitterBuffer::new(self.jitter_cfg),
                    packets: 0,
                    plc_frames: 0,
                    plc_bursts: 0,
                    resets: 0,
                    duplicates: 0,
                    reorder_flushes: 0,
                }),
                Err(_) => None,
            };
            if stream.is_none() {
                let counts = &mut self.report.audio[0];
                counts.units += 1;
                counts.errors += 1;
                return;
            }
            self.audio[slot] = stream;
        }

        let arrival = m.network_time.saturating_duration_since(self.start);
        let rtp = rtp_48k(m);
        let stream = self.audio[slot].as_mut().expect("just built");
        stream.accept(
            m.seq,
            rtp,
            arrival,
            &m.data,
            &mut self.report,
            self.recorder.as_ref(),
        );
    }
}

impl AudioStream {
    /// Accept one received packet: reorder it, decode it, feed the jitter
    /// buffer, and repair a hole once the reorder hold expires.
    ///
    /// This is the stage the M2 defect was missing. Packets arrive on the wire's
    /// order; the decoder needs the sender's, and the jitter buffer needs a
    /// timeline. The hold is bounded ([`REORDER_HOLD_MS`]) and so is the number
    /// of packets in it ([`MAX_REORDER_PENDING`]), so a sender that reorders
    /// more than that costs a counted repair rather than a growing delay.
    fn accept(
        &mut self,
        seq: u64,
        rtp: u64,
        arrival: Duration,
        payload: &[u8],
        report: &mut DecodeReport,
        rec: Option<&Recorder>,
    ) {
        if let Some(r) = rec {
            // The wire tap: what actually arrived, in arrival order, before the
            // reorder stage or any concealment. The offline reference decode is
            // built from exactly these packets.
            r.tap_rtp(seq, rtp, payload);
        }
        // A jump in the sender's own media timeline is a talkspurt: it was
        // silent, and unlike the sequence number, the RTP timestamp includes the
        // silence it did not send packets for. The residue queued before the
        // silence must not be played in front of the speech, and the codec must
        // not extrapolate its pre-silence history across the gap — that is the
        // buzz the operator heard when speech resumed.
        let talkspurt = self
            .last_rtp
            .is_some_and(|last| rtp > last + TALKSPURT_JUMP_MS * u64::from(RATE) / 1000);
        if talkspurt {
            self.reset_timeline();
            self.next_seq = Some(seq);
        }

        // A packet the timeline has already passed, or one already waiting: a
        // duplicate, not audio. Dropping it is the bounded choice; queueing it
        // would add a packet of delay for no audio.
        if let Some(next) = self.next_seq
            && (seq < next || self.pending.contains_key(&seq))
        {
            self.duplicates += 1;
            return;
        }
        if self.next_seq.is_none() {
            self.next_seq = Some(seq);
        }

        self.last_rtp = Some(self.last_rtp.map_or(rtp, |last| last.max(rtp)));
        self.newest_arrival = self.newest_arrival.max(arrival);
        self.pending.insert(
            seq,
            Pending {
                rtp,
                arrival,
                data: payload.to_vec(),
            },
        );

        self.flush_holes(report, rec);
    }

    /// Advance the reorder stage's clock.
    ///
    /// [`accept`](Self::accept) runs the same repair on every arrival, so a hole
    /// whose packet arrives inside [`REORDER_HOLD_MS`] is filled by the drain and
    /// nothing is repaired. But a hole at the *end* of a talkspurt — the last
    /// packet lost, or the burst simply stopping — has no later arrival to
    /// trigger the repair, and without this it would sit in `pending` until the
    /// next talkspurt, seconds later. The device clock is what says the hold has
    /// expired, exactly as it is what clocks the jitter buffer's play-out.
    fn tick(&mut self, now: Duration, report: &mut DecodeReport, rec: Option<&Recorder>) {
        self.newest_arrival = self.newest_arrival.max(now);
        self.flush_holes(report, rec);
    }

    /// Decode everything contiguous, then repair a hole the reorder hold has
    /// given up on. The loop is bounded: the first branch makes progress, and the
    /// repair branch either drops the pending packet (a numbering jump) or
    /// advances `next_seq` past the hole, so `pending` shrinks every pass.
    fn flush_holes(&mut self, report: &mut DecodeReport, rec: Option<&Recorder>) {
        loop {
            // Everything contiguous can be decoded now.
            while let Some(next) = self.next_seq
                && let Some(p) = self.pending.remove(&next)
            {
                self.decode_and_queue(next, p.rtp, p.arrival, &p.data, report, rec);
                self.next_seq = Some(next + 1);
            }
            let Some((&first, oldest)) = self.pending.first_key_value() else {
                break;
            };
            let oldest_arrival = oldest.arrival;
            // A packet ahead of a hole is held for the reorder window. If the
            // hole's packet arrives inside it, the drain above will pick it up on
            // that arrival and nothing is repaired.
            if self.newest_arrival.saturating_sub(oldest_arrival)
                < Duration::from_millis(REORDER_HOLD_MS)
                && self.pending.len() <= MAX_REORDER_PENDING
            {
                break;
            }
            // The hole is loss now. Opus PLC for the first few missing slots —
            // a real extrapolation where silence would be a hole — and the rest
            // is left to the jitter buffer's own bounded concealment, which
            // skips past it rather than synthesising a tone. The hold's expiry is
            // the concealment's arrival instant, so its delay trend stays honest
            // and monotone.
            let next = self.next_seq.expect("a pending packet implies a cursor");
            let missing = (first - next) as usize;
            self.reorder_flushes += 1;
            if missing > MAX_LOSS_PACKETS {
                // Not loss: the numbering itself jumped. Reset both histories
                // rather than conceal a half-second hole; the packet that proved
                // it is the new timeline's first.
                let p = self.pending.remove(&first).expect("first key was read");
                self.reset_timeline();
                self.next_seq = Some(first + 1);
                self.decode_and_queue(first, p.rtp, p.arrival, &p.data, report, rec);
            } else {
                let plc = missing.min(MAX_PLC_PACKETS);
                let step = u64::from(RATE) / 50; // one 20 ms packet
                let mut time = oldest.rtp.saturating_sub(missing as u64 * step);
                if missing == 1 {
                    // Single-packet loss (Phase 2 FEC recovery): `first` is
                    // the next received packet and is already stored in
                    // `pending`; it may carry an in-band FEC copy of exactly
                    // the lost frame (`next`). Recover it with `decode_fec`
                    // from the decoder state directly after the last good
                    // packet, before concealment is considered; the drain
                    // below then decodes `first` for its own frame. Only a
                    // single-packet hole qualifies: LBRR recovers solely the
                    // packet immediately before `first`, and attempting it
                    // after PLC-synthesised slots would run from extrapolated
                    // state. Multi-packet holes keep the bounded PLC loop.
                    // The clone is loss-path only: `decode_fec_and_queue`
                    // needs `&mut self` while `first` stays in `pending`.
                    let fec_packet = self
                        .pending
                        .get(&first)
                        .map(|p| p.data.clone())
                        .unwrap_or_default();
                    self.decode_fec_and_queue(next, time, oldest_arrival, &fec_packet, report, rec);
                } else {
                    for _ in 0..plc {
                        // The empty packet is the codec's own concealment: it
                        // extrapolates from the history before the hole.
                        self.decode_and_queue(next, time, oldest_arrival, &[], report, rec);
                        time += step;
                    }
                }
                self.plc_bursts += 1;
                // Only the first few slots are synthesised. The cursor jumps to
                // the packet that proved the hole, so the rest of the gap is the
                // jitter buffer's own bounded concealment — silence it skips
                // past — rather than hundreds of milliseconds of decaying tone.
                self.next_seq = Some(first);
            }
            // If PLC covered less than the hole, the remaining sequence gap is
            // real: the jitter buffer conceals its bounded share and skips the
            // rest, so the play-out point stays on the sender's timeline.
        }
    }

    /// Reset the jitter buffer and the codec's history at a discontinuity.
    fn reset_timeline(&mut self) {
        self.pending.clear();
        self.jitter.discontinuity();
        let _ = self.decoder.reset();
        self.resets += 1;
    }

    /// Decode one packet — empty for PLC — and push it into the jitter buffer.
    fn decode_and_queue(
        &mut self,
        seq: u64,
        rtp: u64,
        arrival: Duration,
        payload: &[u8],
        report: &mut DecodeReport,
        rec: Option<&Recorder>,
    ) {
        let path = self.decoder.path();
        let decoded = self.decoder.decode(payload, &mut self.pcm);
        if report.record_audio(path, decoded).is_some() {
            if payload.is_empty() {
                self.plc_frames += self.pcm.samples.len() as u64;
            } else {
                self.packets += 1;
            }
            if let Some(r) = rec {
                // After Opus decode: the decoder's own output, concealment
                // included (an empty packet is a PLC frame).
                r.tap_decode(&self.pcm.samples, self.pcm.sample_rate, self.pcm.channels);
            }
            // Into the jitter buffer, not the mixer: the mixer is fed one block
            // per device block by `mix_block`, and a packet pushed here would be
            // audio with no clock.
            self.jitter.push(seq, rtp, arrival, &self.pcm.samples);
        }
    }

    /// Recover one lost frame from the next packet's in-band FEC and queue
    /// it (Phase 2). `packet` is the first received packet after the loss
    /// (`pending[first]` in the caller), never the lost packet itself.
    /// The codec falls back to concealment inside `decode_fec` when the
    /// packet carries no redundant copy, so an `Ok` here may be a
    /// recovered frame or a concealed one; only an outright decode
    /// error falls back to the explicit empty-packet PLC below (and is
    /// counted in `plc_frames`). A frame queued here is counted by the
    /// report (through `record_audio`) but in neither `packets` (it was
    /// not received) nor `plc_frames` (on the recovered path it was not
    /// synthesised from an empty packet).
    fn decode_fec_and_queue(
        &mut self,
        seq: u64,
        rtp: u64,
        arrival: Duration,
        packet: &[u8],
        report: &mut DecodeReport,
        rec: Option<&Recorder>,
    ) {
        let path = self.decoder.path();
        let mut plc = false;
        let mut decoded = self.decoder.decode_fec(packet, &mut self.pcm);
        if decoded.is_err() {
            plc = true;
            decoded = self.decoder.decode(&[], &mut self.pcm);
        }
        if report.record_audio(path, decoded).is_some() {
            if plc {
                self.plc_frames += self.pcm.samples.len() as u64;
            }
            if let Some(r) = rec {
                r.tap_decode(&self.pcm.samples, self.pcm.sample_rate, self.pcm.channels);
            }
            self.jitter.push(seq, rtp, arrival, &self.pcm.samples);
        }
    }
}

/// An audio unit's RTP timestamp on the 48 kHz media clock the jitter buffer
/// works in, whatever clock rate the payload declared.
fn rtp_48k(m: &Media) -> u64 {
    let freq = u64::from(m.time.frequency().get()).max(1);
    (u128::from(m.time.numer()) * u128::from(RATE) / u128::from(freq)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pipeline_with_no_slots_is_still_a_valid_value() {
        // Construction is gated on a real session, so this only checks the
        // shaping: the policy and report start empty and claim nothing.
        let p = LayerPolicy::default();
        assert_eq!(p.pressure(), 0);
        let r = DecodeReport::default();
        assert_eq!(r.frames(), 0);
        assert_eq!(r.hardware_share(), 0.0);
    }

    #[test]
    fn a_backlogged_slot_admits_one_budget_a_step_and_the_cap_is_a_backstop() {
        // The live "share is laggy" shape: many access units arrive in one step
        // because the decoder fell behind. One budget's worth fits the step —
        // the burst a 1080p screen leaves behind while a step is spent on a
        // 1080p decode and its plane copy — and the rest are deferred to the
        // next step (see `MAX_VIDEO_BACKLOG`), not silently dropped. Past the
        // count cap the budget refuses too; that is the pathological backstop.
        // The bound is a policy, not a formula: pin the value so a regression
        // back to the two-unit cap (or to zero) turns this test red instead of
        // silently passing the loop.
        assert_eq!(
            MAX_VIDEO_UNITS_PER_STEP, 60,
            "the count cap is a backstop; the wall budget is the rule"
        );
        let max = MAX_VIDEO_UNITS_PER_STEP;
        let base = Instant::now();
        let deadline = base + Duration::from_secs(3_600);
        let mut budget = StepBudget::new(deadline);
        for n in 1..=max {
            assert!(
                budget.admit(base),
                "unit {n} of a {max}-unit step must decode"
            );
        }
        assert!(
            !budget.admit(base),
            "the unit past the budget is backlog, not picture"
        );
        assert!(!budget.admit(base));
        budget.reset(deadline);
        assert!(
            budget.admit(base),
            "a fresh step admits the next batch again"
        );
    }

    #[test]
    fn the_step_wall_budget_sheds_backlog_but_never_starves_a_slot() {
        // The stall fix: a step must not spend more than `STEP_DECODE_BUDGET`
        // decoding video, because the same thread mixes audio below it. Past the
        // deadline the unit is queued for the next step (see `MAX_VIDEO_BACKLOG`);
        // the first unit of a step is always admitted so a host slower than the
        // budget still advances instead of starving.
        let base = Instant::now();
        let deadline = base + STEP_DECODE_BUDGET;
        // Inside the deadline: admit.
        let mut budget = StepBudget::new(deadline);
        assert!(
            budget.admit(base),
            "a unit inside the wall budget must decode"
        );
        // At the deadline, past the first unit: refuse.
        assert!(
            !budget.admit(deadline),
            "a unit at the deadline is backlog, not picture"
        );
        // Past the deadline with nothing admitted yet this step: admit one, so a
        // host slower than the budget still advances instead of starving.
        budget.reset(deadline);
        assert!(
            budget.admit(deadline + Duration::from_millis(1)),
            "the first unit of a step is admitted even when the host is slow"
        );
        // ... and only that one: the unit after it waits for the next step.
        assert!(
            !budget.admit(deadline + Duration::from_millis(2)),
            "after the first unit the deadline applies"
        );
        // The exception is keyed on the first *unit*, not the first decoded
        // picture. A slot with a broken chain (a wire gap, or a decoder still one
        // unit behind) produces no picture at all, and a picture-keyed exception
        // would then hand a whole 60-unit burst to the decoder on the thread that
        // mixes audio — the exact stall this budget exists to prevent.
        budget.reset(deadline);
        let mut admitted = 0;
        for i in 0..MAX_VIDEO_UNITS_PER_STEP {
            if budget.admit(deadline + Duration::from_millis(u64::from(i))) {
                admitted += 1;
            }
        }
        assert_eq!(
            admitted, 1,
            "a slot that never produces a picture must still stop at one unit per step"
        );
        // Pinned so a regression to a zero budget (or none at all) is red.
        assert_eq!(STEP_DECODE_BUDGET, Duration::from_millis(10));
    }

    #[test]
    fn a_resync_is_asked_once_per_interval_until_a_keyframe_clears_it() {
        // `step` turns a broken chain into keyframe requests. The throttle is
        // what keeps a decoder that stays behind from becoming a PLI storm, so
        // it is asserted directly: at most one request per slot per interval,
        // and none once the slot is cleared.
        let now = Instant::now();
        let mut due = vec![None, None];
        // Nothing pending: nothing asked.
        assert!(due_resyncs(&[false, false], &mut due, now).is_empty());
        // Pending: asked at once, then throttled for the whole interval.
        assert_eq!(due_resyncs(&[true, false], &mut due, now), vec![0]);
        assert!(
            due_resyncs(&[true, false], &mut due, now).is_empty(),
            "a second step inside the interval asked again"
        );
        assert_eq!(
            due_resyncs(&[true, false], &mut due, now + RESYNC_INTERVAL),
            vec![0],
            "the slot was never asked again after the interval"
        );
        // Cleared (a keyframe decoded): never asked again.
        assert!(
            due_resyncs(&[false, false], &mut due, now + 2 * RESYNC_INTERVAL).is_empty(),
            "a cleared slot was asked for a keyframe"
        );
    }

    /// A test harness around the pre-IDR gate's pure helpers and a real
    /// OpenH264 decoder, mirroring `Pipeline::decode_video`'s scan → cache →
    /// gate → prepend → decode sequence without needing a live str0m session.
    struct GateHarness {
        decoder: crate::decode::OpenH264,
        awaiting_idr: bool,
        sps: Option<Vec<u8>>,
        pps: Option<Vec<u8>>,
        scratch: Vec<u8>,
        pre_idr_dropped: u64,
        errors: u64,
        pictures: u64,
        resyncs: u64,
    }

    impl GateHarness {
        fn new() -> Self {
            Self {
                decoder: crate::decode::OpenH264::new().expect("decoder"),
                awaiting_idr: true,
                sps: None,
                pps: None,
                scratch: Vec::new(),
                pre_idr_dropped: 0,
                errors: 0,
                pictures: 0,
                resyncs: 0,
            }
        }

        fn feed(&mut self, au: &[u8]) {
            let mut scan = scan_annexb(au);
            if let Some(sps) = scan.sps.take() {
                self.sps = Some(sps);
            }
            if let Some(pps) = scan.pps.take() {
                self.pps = Some(pps);
            }
            if !pre_idr_allows(self.awaiting_idr, &scan) {
                self.pre_idr_dropped += 1;
                return;
            }
            let buf = idr_decode_buffer(
                au,
                &scan,
                self.sps.as_deref(),
                self.pps.as_deref(),
                &mut self.scratch,
            );
            let decoded = self.decoder.decode(buf);
            let decoded_ok = decoded.is_ok();
            let picture = matches!(&decoded, Ok(Some(_)));
            let (clear_gate, arm_resync) = gate_transition(scan.has_idr, decoded_ok, picture);
            if clear_gate {
                self.awaiting_idr = false;
            }
            if picture {
                self.pictures += 1;
            }
            if decoded.is_err() {
                self.errors += 1;
            }
            if !picture && !au.is_empty() && arm_resync {
                self.resyncs += 1;
            }
        }
    }

    /// Encode one IDR followed by P frames with the product's own encoder:
    /// (the IDR access unit, up to ten P-frame access units).
    fn encode_gate_clip() -> (Vec<u8>, Vec<Vec<u8>>) {
        use crate::encode::{OpenH264Encoder, VideoEncoder};
        let mut enc = OpenH264Encoder::new(64, 36, 30, 400_000).expect("encoder");
        let mut idr: Option<Vec<u8>> = None;
        let mut p_frames: Vec<Vec<u8>> = Vec::new();
        for i in 0..60u32 {
            let mut frame = YuvFrame::black(64, 36);
            for (p, b) in frame.y.iter_mut().enumerate() {
                *b = (16 + ((p as u32 + i * 3) % 200)) as u8;
            }
            let Some(au) = enc.encode(&frame, i == 0).expect("encode") else {
                continue;
            };
            if au.keyframe && idr.is_none() {
                idr = Some(au.bytes);
            } else if idr.is_some() && !au.keyframe {
                p_frames.push(au.bytes);
                if p_frames.len() == 10 {
                    break;
                }
            }
        }
        (idr.expect("an IDR access unit"), p_frames)
    }

    /// Strip the leading SPS/PPS NALs from an Annex-B access unit, returning
    /// the slice from the first non-parameter-set NAL onward.
    fn strip_parameter_sets(au: &[u8]) -> &[u8] {
        let mut i = 0usize;
        while i + 2 < au.len() {
            let code_len = if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
                3
            } else if i + 3 < au.len()
                && au[i] == 0
                && au[i + 1] == 0
                && au[i + 2] == 0
                && au[i + 3] == 1
            {
                4
            } else {
                i += 1;
                continue;
            };
            let header = i + code_len;
            if header >= au.len() {
                break;
            }
            let nal_type = au[header] & 0x1f;
            if nal_type != 7 && nal_type != 8 {
                return &au[i..];
            }
            i = header + 1;
        }
        au
    }

    #[test]
    fn pre_idr_p_frames_are_dropped_without_errors_until_an_idr_arrives() {
        let (idr, p_frames) = encode_gate_clip();
        assert!(p_frames.len() >= 3, "clip produced too few P frames");
        let mut h = GateHarness::new();
        for p in &p_frames {
            h.feed(p);
        }
        assert_eq!(h.pre_idr_dropped, p_frames.len() as u64);
        assert_eq!(h.errors, 0, "a pre-IDR drop reached the decoder");
        assert_eq!(h.pictures, 0);
        assert!(h.awaiting_idr, "P frames cleared the pre-IDR gate");

        // The IDR opens the gate and decodes a picture.
        h.feed(&idr);
        assert_eq!(h.pictures, 1, "the IDR did not decode");
        assert_eq!(h.errors, 0);
        assert!(!h.awaiting_idr, "a decoded IDR did not clear the gate");

        // P frames after the IDR decode cleanly: no errors, no more drops.
        for p in &p_frames {
            h.feed(p);
        }
        assert_eq!(h.errors, 0, "a P frame after the IDR failed to decode");
        assert_eq!(h.pre_idr_dropped, p_frames.len() as u64);
        assert!(
            h.pictures > 1,
            "P frames after the IDR produced no pictures"
        );
    }

    #[test]
    fn pre_idr_pli_is_throttled_and_hidden_slots_never_pli() {
        let t0 = Instant::now();
        // Visible/Focused: the first drop arms, then throttled for 500 ms.
        for priority in [Priority::Visible, Priority::Focused] {
            assert!(pre_idr_should_arm_pli(priority, None, t0));
            assert!(
                !pre_idr_should_arm_pli(priority, Some(t0), t0 + Duration::from_millis(499)),
                "pre-IDR PLI armed inside the 500 ms window"
            );
            assert!(pre_idr_should_arm_pli(
                priority,
                Some(t0),
                t0 + PRE_IDR_PLI_INTERVAL
            ));
        }
        // Hidden slots never PLI from the gate, however long it has been.
        assert!(!pre_idr_should_arm_pli(Priority::Hidden, None, t0));
        assert!(!pre_idr_should_arm_pli(
            Priority::Hidden,
            Some(t0),
            t0 + Duration::from_secs(60)
        ));
        // The gate's decision: only an IDR opens a fresh slot.
        let scan_p = scan_annexb(&[0, 0, 0, 1, 0x41, 0x9a]);
        let scan_idr = scan_annexb(&[0, 0, 0, 1, 0x65, 0x88]);
        assert!(!pre_idr_allows(true, &scan_p));
        assert!(pre_idr_allows(true, &scan_idr));
        assert!(pre_idr_allows(false, &scan_p));
        assert!(pre_idr_allows(false, &scan_idr));
    }

    #[test]
    fn an_idr_without_parameter_sets_gets_cached_sps_pps_prepended() {
        let (idr, _p_frames) = encode_gate_clip();
        let scan = scan_annexb(&idr);
        assert!(scan.has_idr, "encoder IDR AU carries no IDR NAL");
        let (sps, pps) = match (scan.sps.clone(), scan.pps.clone()) {
            (Some(sps), Some(pps)) => (sps, pps),
            _ => panic!("encoder IDR AU carries no inline SPS/PPS to split"),
        };
        let bare_idr = strip_parameter_sets(&idr);
        let bare_scan = scan_annexb(bare_idr);
        assert!(
            bare_scan.has_idr && !bare_scan.has_sps && !bare_scan.has_pps,
            "stripping the leading parameter sets left a bare IDR"
        );

        let mut h = GateHarness::new();
        // A parameter-set-only AU refreshes the cache; the gate still drops it
        // (it carries no IDR), then the bare IDR gets the cache prepended.
        let mut params_only = Vec::new();
        params_only.extend_from_slice(&sps);
        params_only.extend_from_slice(&pps);
        h.feed(&params_only);
        assert_eq!(h.sps.as_deref(), Some(&sps[..]));
        assert_eq!(h.pps.as_deref(), Some(&pps[..]));
        assert_eq!(
            h.pre_idr_dropped, 1,
            "a parameter-set-only AU is not an IDR"
        );

        h.feed(bare_idr);
        assert_eq!(h.errors, 0, "the bare IDR failed even with cached SPS/PPS");
        assert_eq!(h.pictures, 1, "the bare IDR did not decode");
        assert!(!h.awaiting_idr);
    }

    #[test]
    fn the_gate_rearms_on_a_refused_idr_and_clears_on_an_accepted_one() {
        // Accepted IDR with a picture, or accepted IDR whose picture a hardware
        // decoder delays (Ok(None)): the gate clears and no keyframe is asked.
        assert_eq!(gate_transition(true, true, true), (true, false));
        assert_eq!(gate_transition(true, true, false), (true, false));
        // Refused IDR (Err): the gate stays armed AND asks for a keyframe — a
        // corrupt IDR on a static share must not wait forever with no PLI.
        assert_eq!(gate_transition(true, false, false), (false, true));
        // A picture-less non-IDR (lost reference) asks; a picture never does.
        assert_eq!(gate_transition(false, true, false), (false, true));
        assert_eq!(gate_transition(false, false, false), (false, true));
        assert_eq!(gate_transition(false, true, true), (false, false));
        assert_eq!(gate_transition(true, false, true), (false, false));
    }

    #[test]
    fn a_refused_idr_keeps_the_gate_armed_and_arms_a_keyframe_request() {
        let (idr, _p_frames) = encode_gate_clip();
        let bare_idr = strip_parameter_sets(&idr);
        let mut h = GateHarness::new();
        // A bare IDR with no SPS/PPS cached yet is refused by the decoder.
        h.feed(bare_idr);
        assert!(h.errors >= 1, "a parameter-less IDR unexpectedly decoded");
        assert_eq!(h.pictures, 0);
        assert!(h.awaiting_idr, "a refused IDR cleared the pre-IDR gate");
        assert!(
            h.resyncs >= 1,
            "a refused IDR did not arm a keyframe request"
        );
        // The full IDR (SPS+PPS+IDR) still opens the gate cleanly.
        h.feed(&idr);
        assert_eq!(h.pictures, 1, "the full IDR did not decode");
        assert!(!h.awaiting_idr);
        assert_eq!(h.errors, 1, "the earlier refusal was miscounted");
    }

    #[test]
    fn a_broken_chain_resumes_only_on_a_keyframe() {
        // A unit the pipeline drops — a queue overflow, or a decode that lost
        // its reference — leaves the policy with a chain it can no longer
        // continue. `break_chain` is where the pipeline says so, and only a
        // keyframe resumes it.
        let mut state = DecodeState::default();
        // A keyframe starts the chain, then a P-frame is kept.
        assert!(DecodeAction::Full.decode(true, &mut state));
        assert!(DecodeAction::Full.decode(false, &mut state));
        state.break_chain();
        assert!(
            !DecodeAction::Full.decode(false, &mut state),
            "a P-frame was handed to the decoder after the chain broke"
        );
        assert!(
            DecodeAction::Full.decode(true, &mut state),
            "a keyframe did not resume the broken chain"
        );
    }

    #[test]
    fn audio_is_never_skipped_even_under_full_pressure() {
        // The policy's table has no `Skip` for audio because audio does not go
        // through it; this pins the intent in a test rather than a comment.
        let mut p = LayerPolicy::new(1.0);
        for _ in 0..8 {
            p.observe(9.0, Duration::from_secs(3));
        }
        assert_eq!(p.pressure(), 4);
        // Video is fully skipped at this pressure...
        assert_eq!(p.action(Priority::Focused), DecodeAction::Skip);
        // ...which is the whole squeeze the policy can apply.
        assert_eq!(p.action(Priority::Hidden), DecodeAction::Skip);
    }

    #[test]
    fn priority_transitions_arm_and_clear_resyncs() {
        // Unhiding arms: the skip broke the chain, so the slot resumes on a
        // fresh keyframe rather than on an orphaned P-frame.
        assert_eq!(
            priority_transition(Priority::Hidden, Priority::Visible),
            PriorityResync::Arm
        );
        assert_eq!(
            priority_transition(Priority::Hidden, Priority::Focused),
            PriorityResync::Arm
        );
        // Demoting clears: a hidden tile must never PLI (W2-L13 diag verdict 2).
        assert_eq!(
            priority_transition(Priority::Visible, Priority::Hidden),
            PriorityResync::Clears
        );
        assert_eq!(
            priority_transition(Priority::Focused, Priority::Hidden),
            PriorityResync::Clears
        );
        // Visible <-> Focused never touches the chain.
        assert_eq!(
            priority_transition(Priority::Visible, Priority::Focused),
            PriorityResync::Unchanged
        );
        assert_eq!(
            priority_transition(Priority::Focused, Priority::Visible),
            PriorityResync::Unchanged
        );
        // Same to same: nothing, Hidden included.
        for p in [Priority::Hidden, Priority::Visible, Priority::Focused] {
            assert_eq!(priority_transition(p, p), PriorityResync::Unchanged);
        }
    }

    /// W2-L13 benchmark, deterministic in counts and loose in time: the
    /// paginated shape (9 visible + 16 hidden of 25 slots) must do strictly
    /// less decode work than all-visible, because a Hidden slot's units are
    /// gated by the policy action *before* the decoder call -- exactly the
    /// pipeline's refused branch. One IDR+P chain is encoded once (64x36) and
    /// fed to 25 fresh decoders, one per slot, mirroring how the pipeline
    /// holds one decoder per slot. Decoder creation and encoding happen
    /// outside the timed region; the only timing assert is (b) under 70% of
    /// (a), and both millisecond readings are printed for capture.
    #[test]
    fn backlog_flush_never_arms_a_resync_for_hidden_slots() {
        // The overflow-flush arm, pinned: Hidden slots never PLI from a
        // flush (their unhide transition arms instead); Visible and
        // Focused keep the recovery a trimmed backlog has always needed.
        assert!(!backlog_flush_arms_resync(Priority::Hidden));
        assert!(backlog_flush_arms_resync(Priority::Visible));
        assert!(backlog_flush_arms_resync(Priority::Focused));
    }

    #[test]
    fn hidden_slots_never_reach_the_decoder_benchmark() {
        use crate::decode::OpenH264;
        use openh264::OpenH264API;
        use openh264::encoder::{Encoder, EncoderConfig, IntraFramePeriod, RateControlMode};

        const W: u32 = 64;
        const H: u32 = 36;
        const FRAMES: usize = 60;
        const SLOTS: usize = 25;
        const VISIBLE: usize = 9;

        fn carries_idr(au: &[u8]) -> bool {
            // An Annex-B start code (3 or 4 bytes) before a NAL type 5 header.
            for i in 0..au.len().saturating_sub(3) {
                if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 && (au[i + 3] & 0x1f) == 5 {
                    return true;
                }
                if i + 4 < au.len()
                    && au[i] == 0
                    && au[i + 1] == 0
                    && au[i + 2] == 0
                    && au[i + 3] == 1
                    && (au[i + 4] & 0x1f) == 5
                {
                    return true;
                }
            }
            false
        }

        let config = EncoderConfig::new()
            .skip_frames(false)
            .scene_change_detect(false)
            .rate_control_mode(RateControlMode::Off)
            .intra_frame_period(IntraFramePeriod::from_num_frames(FRAMES as u32));
        let mut enc =
            Encoder::with_api_config(OpenH264API::from_source(), config).expect("encoder");
        let mut clip: Vec<(Vec<u8>, bool)> = Vec::with_capacity(FRAMES);
        for t in 0..FRAMES {
            let mut f = YuvFrame::black(W, H);
            let w = W as usize;
            for row in 0..H as usize {
                for col in 0..w {
                    f.y[row * w + col] = ((col + t * 3 + row) % 200 + 16) as u8;
                }
            }
            let au = enc.encode(&f).expect("encode").to_vec();
            let key = carries_idr(&au);
            clip.push((au, key));
        }
        assert!(clip[0].1, "the first access unit must be an IDR");
        assert_eq!(clip.len(), FRAMES);

        // Gate each unit through the policy action first, as video_unit does:
        // a refused unit never reaches the decoder.
        let run = |priorities: &[Priority]| -> (Duration, Vec<u64>) {
            let policy = LayerPolicy::default();
            let mut decoders: Vec<OpenH264> = priorities
                .iter()
                .map(|_| OpenH264::new().expect("decoder"))
                .collect();
            let mut states = vec![DecodeState::default(); priorities.len()];
            let mut counts = vec![0u64; priorities.len()];
            let started = Instant::now();
            for (au, key) in &clip {
                for s in 0..priorities.len() {
                    let action = policy.action(priorities[s]);
                    if !action.decode(*key, &mut states[s]) {
                        continue;
                    }
                    match decoders[s].decode(au) {
                        Ok(Some(_)) => counts[s] += 1,
                        Ok(None) => {}
                        Err(_) => panic!("decoder {s} refused a kept unit"),
                    }
                }
            }
            (started.elapsed(), counts)
        };

        let all_visible = vec![Priority::Visible; SLOTS];
        let (a_ms, counts_a) = run(&all_visible);
        let mut paginated = vec![Priority::Hidden; SLOTS];
        for p in &mut paginated[..VISIBLE] {
            *p = Priority::Visible;
        }
        let (b_ms, counts_b) = run(&paginated);

        eprintln!(
            "W2-L13-BENCH all-visible slots={SLOTS} frames_per_slot={FRAMES} decoded={} elapsed_ms={:.1}",
            counts_a.iter().sum::<u64>(),
            a_ms.as_secs_f64() * 1000.0
        );
        eprintln!(
            "W2-L13-BENCH paginated visible={VISIBLE} hidden={} decoded={} elapsed_ms={:.1}",
            SLOTS - VISIBLE,
            counts_b.iter().sum::<u64>(),
            b_ms.as_secs_f64() * 1000.0
        );

        assert!(
            counts_a.iter().all(|c| *c == FRAMES as u64),
            "all-visible decoded {counts_a:?} per slot, want {FRAMES} each"
        );
        assert!(
            counts_b[..VISIBLE].iter().all(|c| *c == FRAMES as u64),
            "visible slots decoded {:?}, want {FRAMES} each",
            &counts_b[..VISIBLE]
        );
        assert!(
            counts_b[VISIBLE..].iter().all(|c| *c == 0),
            "a hidden slot reached its decoder: {:?}",
            &counts_b[VISIBLE..]
        );
        assert!(
            b_ms < a_ms.mul_f64(0.7),
            "paginated decode ({b_ms:?}) is not under 70% of all-visible ({a_ms:?})"
        );
    }

    #[test]
    fn the_step_budget_starts_each_step_fresh_so_a_slow_host_still_advances() {
        // `step` resets every slot's budget at the top of each step, which is
        // what makes the first unit of every step admissible even when the host
        // is slower than `STEP_DECODE_BUDGET`. The count is kept inside
        // `StepBudget` and `admit` takes no caller-supplied number, so a stale or
        // cumulative count cannot be passed in silently; the count cap is what
        // makes a missed `reset` loud rather than silent. The deadline is in the
        // past throughout — the slow-host shape.
        let base = Instant::now();
        let deadline = base + STEP_DECODE_BUDGET;
        let now = deadline + Duration::from_millis(50);

        // A missed `reset` is loud: `seen` keeps growing, so after one step's
        // worth of units the slot refuses everything — the tile freezes and the
        // resync asks for a keyframe (which `step` reports), rather than the
        // budget quietly decoding an unbounded backlog.
        let mut unarmed = StepBudget::new(now);
        let mut admitted = 0;
        for _ in 0..=MAX_VIDEO_UNITS_PER_STEP {
            if unarmed.admit(now) {
                admitted += 1;
            }
        }
        assert_eq!(
            admitted, 1,
            "an unarmed budget admits one unit and then stops, never a whole backlog"
        );

        let mut budget = StepBudget::new(now);
        for step in 0..3 {
            budget.reset(deadline);
            assert!(
                budget.admit(now),
                "step {step}: the first unit of a step must be admitted on a slow host"
            );
            // A second unit, past the deadline, waits for the next step.
            assert!(
                !budget.admit(now),
                "step {step}: past the deadline a trailing unit waits for the next step"
            );
        }
        assert_eq!(
            budget.seen, 2,
            "the count is per step, not cumulative: the reset is what refreshes it"
        );
    }

    fn test_unit(seq: u64) -> Media {
        Media {
            slot: 0,
            kind: Kind::Video,
            rid: None,
            keyframe: false,
            contiguous: true,
            seq,
            time: Duration::from_millis(seq * 33).into(),
            network_time: Instant::now(),
            data: Vec::new(),
        }
    }

    #[test]
    fn a_refused_unit_queues_in_order_and_only_a_full_queue_overflows() {
        // The wall budget defers to a bounded, ordered queue: a unit refused this
        // step is decoded next step, in the order it arrived, so the chain
        // survives. Only a queue past its bound is a genuine drop.
        let mut q: VecDeque<Media> = VecDeque::new();
        assert!(queue_refused(&mut q, test_unit(1), false).is_ok());
        assert!(queue_refused(&mut q, test_unit(2), false).is_ok());
        assert!(queue_refused(&mut q, test_unit(3), false).is_ok());
        let seqs: Vec<u64> = q.iter().map(|m| m.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3], "fresh arrivals queue at the back");
        // A drained head that is refused again goes back to the FRONT, so the
        // slot's order survives the deferral.
        let head = q.pop_front().expect("head");
        assert_eq!(head.seq, 1);
        assert!(queue_refused(&mut q, head, true).is_ok());
        let seqs: Vec<u64> = q.iter().map(|m| m.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3], "a re-deferred head stays at the front");
        // The bound: 60 units — one second of a 60 fps stream, two at the 30 fps this
        // share runs. The unit past it is handed back for the caller to flush and
        // resync — it does not grow the queue and is not silently dropped here.
        while q.len() < MAX_VIDEO_BACKLOG {
            let n = q.back().map(|m| m.seq).unwrap_or(0) + 1;
            assert!(queue_refused(&mut q, test_unit(n), false).is_ok());
        }
        assert_eq!(q.len(), MAX_VIDEO_BACKLOG);
        assert!(
            queue_refused(&mut q, test_unit(9_999), false).is_err(),
            "a unit past the bound must be handed back, not queued"
        );
        assert_eq!(
            q.len(),
            MAX_VIDEO_BACKLOG,
            "an overflow must not mutate the queue"
        );
        assert_eq!(
            MAX_VIDEO_BACKLOG, 60,
            "the queue bound is 60 units: one second of 60 fps, two of the 30 fps share"
        );
    }

    /// What a bursty run measured. Shared by the reading-length run and the
    /// three-hour soak, so both assert on the same traffic and the same stages.
    struct Bursty {
        media_s: f64,
        sent_frames: u64,
        played_frames: u64,
        injected_dups: u64,
        injected_lates: u64,
        injected_losses: u64,
        silences: u64,
        peak_latency_ms: f64,
        p95_latency_ms: f64,
        peak_pending: usize,
        peak_arrival_ms: f64,
        resets: u64,
        duplicates: u64,
        plc_frames: u64,
        plc_bursts: u64,
        jitter_talkspurts: u64,
    }

    /// What may wait ahead of the speaker, in ms. The reorder hold (40 ms), the
    /// adaptive jitter target (capped at 120 ms) and one block of priming sum to
    /// well under this; the old defect put five to six *minutes* here, so the
    /// bound is written to be impossible to satisfy by accident.
    const LATENCY_BOUND_MS: f64 = 200.0;

    /// The tail bound. A defect that accumulates a little on every talkspurt —
    /// the M2 shape — can hide under a max that never quite spikes, so the 95th
    /// percentile of the *active* ticks (those with audio buffered) is asserted
    /// too. Silence is not latency, so a tick with nothing queued is excluded
    /// rather than counted as a zero.
    const P95_LATENCY_BOUND_MS: f64 = 150.0;

    /// The bound on the network stage's trend. The trend is `arrival - media`
    /// against the best this stream has seen, and the traffic injects a 65 ms
    /// late copy every so often to force reordering, so the trend reaches that
    /// and no further. It must not grow past the injected jitter.
    const ARRIVAL_BOUND_MS: f64 = 80.0;

    /// Drive the whole audio path — the reorder stage, the Opus decoder, the
    /// adaptive jitter buffer — with the traffic the interop test and the old
    /// virtual-time test both lacked: speech bursts separated by silences from
    /// two to thirty seconds, with the sender's RTP timestamp carrying the
    /// silence it sent no packets for (the talkspurt signal a marker bit would
    /// also give), plus loss, jitter, reordering and duplicates already folded
    /// into each arrival instant.
    ///
    /// `cycles` bursts are sent and the run is clocked at `tick_ms`; the caller
    /// picks both, so the reading-length run and the three-hour soak share this
    /// traffic rather than each inventing its own.
    fn bursty_speech(cycles: u64, tick_ms: f64) -> Bursty {
        use opus_pure::{Application, MAX_PACKET_BYTES, OpusEncoder};

        const BLOCK: usize = 960;
        const RATE_F: f64 = 48_000.0;
        const BASE_DELAY_MS: f64 = 12.0;
        const JITTER_MS: f64 = 40.0;
        // Loss by count, so the run is reproducible; one packet in forty-seven.
        const LOSS_EVERY: u64 = 47;
        // A duplicate every so often, delivered just after its original.
        const DUP_EVERY: u64 = 131;
        // A late copy every so often, delivered after its successor: reordering.
        const LATE_EVERY: u64 = 97;
        const BURST_MS: f64 = 2_000.0;
        // Silences from two to thirty seconds — the operator's own range —
        // cycled so every length appears and the last burst follows the longest.
        const SILENCES_MS: [f64; 6] = [2_000.0, 5_000.0, 12_000.0, 30_000.0, 2_500.0, 9_000.0];

        // One 20 ms packet of speech-like audio, encoded once and sent every
        // burst: the codec's own history carries across bursts the way a real
        // stream's does, which is what makes concealment across a silence buzz.
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).expect("encoder");
        let tone: Vec<f32> = (0..BLOCK)
            .map(|i| {
                let t = i as f32 / RATE_F as f32;
                (2.0 * std::f32::consts::PI * 320.0 * t).sin() * 0.3
                    + (2.0 * std::f32::consts::PI * 640.0 * t).sin() * 0.1
            })
            .collect();
        let mut packet = vec![0u8; MAX_PACKET_BYTES];
        let n = encoder.encode(&tone, BLOCK, &mut packet).expect("encode");
        let speech = packet[..n].to_vec();

        let mut stream = AudioStream {
            decoder: OpusPure::new(OPUS_RATE, 1).expect("decoder"),
            pcm: Pcm::new(OPUS_RATE, 1),
            pending: BTreeMap::new(),
            next_seq: None,
            last_rtp: None,
            newest_arrival: Duration::ZERO,
            jitter: JitterBuffer::new(JitterConfig::lan()),
            packets: 0,
            plc_frames: 0,
            plc_bursts: 0,
            resets: 0,
            duplicates: 0,
            reorder_flushes: 0,
        };
        let mut report = DecodeReport::default();

        // The sender's timeline: bursts of packets and the silences between
        // them. `(arrival_ms, seq, rtp)`.
        let mut arrivals: Vec<(f64, u64, u64)> = Vec::new();
        let mut seq = 0u64;
        let mut send_ms = 0.0f64;
        let mut injected_dups = 0u64;
        let mut injected_lates = 0u64;
        let mut injected_losses = 0u64;
        for cycle in 0..cycles {
            let burst_packets = (BURST_MS / 20.0) as u64;
            for _ in 0..burst_packets {
                let rtp = (send_ms / 1000.0 * RATE_F) as u64;
                // A deterministic pseudo-jitter, plus a much later copy every
                // LATE_EVERY packets so a packet routinely arrives after its
                // successor.
                let base = ((seq.wrapping_mul(2_654_435_761)) % 100) as f64 / 100.0 * JITTER_MS;
                let jitter = if seq.is_multiple_of(LATE_EVERY) {
                    injected_lates += 1;
                    JITTER_MS + 25.0
                } else {
                    base
                };
                if seq.is_multiple_of(LOSS_EVERY) {
                    injected_losses += 1;
                } else {
                    arrivals.push((send_ms + BASE_DELAY_MS + jitter, seq, rtp));
                    if seq.is_multiple_of(DUP_EVERY) {
                        arrivals.push((send_ms + BASE_DELAY_MS + jitter + 0.5, seq, rtp));
                        injected_dups += 1;
                    }
                }
                seq += 1;
                send_ms += 20.0;
            }
            // The silence: no packets, but the media clock runs on, so the next
            // burst's timestamp jumps by the length of the silence.
            send_ms += SILENCES_MS[(cycle as usize) % SILENCES_MS.len()];
        }
        // Delivery is in arrival order, which is not sequence order.
        arrivals.sort_by(|a, b| {
            a.0.partial_cmp(&b.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.1.cmp(&b.1))
        });
        let end_ms = send_ms;

        let mut out = vec![0.0f32; BLOCK];
        let mut index = 0usize;
        let mut played_frames = 0u64;
        let mut latencies_ms: Vec<f64> = Vec::new();
        let mut peak_pending = 0usize;
        let mut peak_arrival_ms = 0.0f64;
        let ticks = (end_ms / tick_ms) as u64;
        for tick in 0..ticks {
            let now_ms = tick as f64 * tick_ms;
            while index < arrivals.len() && arrivals[index].0 <= now_ms {
                let (arrival_ms, s, rtp) = arrivals[index];
                index += 1;
                let arrival = Duration::from_secs_f64(arrival_ms / 1000.0);
                stream.accept(s, rtp, arrival, &speech, &mut report, None);
            }
            let now = Duration::from_secs_f64(now_ms / 1000.0);
            stream.tick(now, &mut report, None);
            played_frames += stream.jitter.play(&mut out).real_frames as u64;

            // What is buffered ahead of the speaker right now: the packets held
            // by the reorder stage plus the frames in the jitter buffer. This is
            // the mouth-to-ear latency the client owns (the base one-way delay
            // and the pacer's device ring are bounded elsewhere).
            let latency_ms =
                (stream.pending.len() * BLOCK + stream.jitter.depth()) as f64 / RATE_F * 1000.0;
            // Only ticks with audio waiting are a latency; a silence between
            // talkspurts has nothing queued and would drag the p95 to zero.
            if latency_ms > 0.0 {
                latencies_ms.push(latency_ms);
            }
            peak_pending = peak_pending.max(stream.pending.len());
            peak_arrival_ms = peak_arrival_ms.max(stream.jitter.stats().arrival_delay_ms);
        }
        latencies_ms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let p95_index = latencies_ms.len() * 95 / 100;
        let p95_latency_ms = latencies_ms[p95_index.min(latencies_ms.len() - 1)];
        let peak_latency_ms = *latencies_ms.last().expect("the run had ticks");
        let sent_frames = seq * BLOCK as u64 - injected_losses * BLOCK as u64;

        Bursty {
            media_s: end_ms / 1000.0,
            sent_frames,
            played_frames,
            injected_dups,
            injected_lates,
            injected_losses,
            silences: cycles,
            peak_latency_ms,
            p95_latency_ms,
            peak_pending,
            peak_arrival_ms,
            resets: stream.resets,
            duplicates: stream.duplicates,
            plc_frames: stream.plc_frames,
            plc_bursts: stream.plc_bursts,
            jitter_talkspurts: stream.jitter.stats().talkspurts,
        }
    }

    /// The M2 defect as traffic. The old evidence failed exactly here and the
    /// report said so: the interop test used continuous fake audio and the
    /// virtual-time test had no silence, gap or timestamp-jump traffic, so
    /// neither could see the minutes of delay the operator heard. This drives
    /// the missing traffic and asserts the mouth-to-ear latency stays inside its
    /// bound through every talkspurt, including the first syllable after a
    /// thirty second silence, at both the max and the 95th percentile.
    #[test]
    fn speech_bursts_over_silences_never_accumulate_latency() {
        let r = bursty_speech(24, 5.0);
        eprintln!(
            "audio-latency: reading {:.0}s media, peak {:.0}ms, p95 {:.0}ms, \
             peak arrival {:.0}ms, {} resets, {} duplicate packets",
            r.media_s,
            r.peak_latency_ms,
            r.p95_latency_ms,
            r.peak_arrival_ms,
            r.resets,
            r.duplicates
        );
        assert!(
            r.media_s > 200.0,
            "the run is too short to be evidence: {:.1} s",
            r.media_s
        );
        assert!(
            r.peak_latency_ms < LATENCY_BOUND_MS,
            "latency grew to {:.0} ms over {:.0} s of media \
             (bound {} ms, peak reorder {} packets)",
            r.peak_latency_ms,
            r.media_s,
            LATENCY_BOUND_MS,
            r.peak_pending
        );
        assert!(
            r.p95_latency_ms < P95_LATENCY_BOUND_MS,
            "p95 latency {:.0} ms over {:.0} s of media (bound {} ms)",
            r.p95_latency_ms,
            r.media_s,
            P95_LATENCY_BOUND_MS
        );
        // The network stage: the trend of `arrival - media` is the upstream
        // queue. With bounded jitter it must not grow at all.
        assert!(
            r.peak_arrival_ms < ARRIVAL_BOUND_MS,
            "upstream arrival delay grew to {:.0} ms",
            r.peak_arrival_ms
        );
        // Every silence but the last is followed by a talkspurt, and each one
        // resets the timeline rather than concealing the silence.
        assert_eq!(
            r.resets,
            r.silences - 1,
            "one talkspurt reset per silence that a burst follows"
        );
        assert_eq!(r.jitter_talkspurts, r.resets);
        // The duplicates were dropped, not queued. The count is at least the
        // injected duplicates and at most those plus the late arrivals whose slot
        // the reorder hold had already repaired: both are stragglers the timeline
        // passed, and the field counts both.
        assert!(
            r.duplicates >= r.injected_dups && r.duplicates <= r.injected_dups + r.injected_lates,
            "duplicates {} outside [{}, {}]",
            r.duplicates,
            r.injected_dups,
            r.injected_dups + r.injected_lates
        );
        assert!(r.injected_dups > 0, "the run never exercised a duplicate");
        // Reordering never blew the pending bound.
        assert!(r.peak_pending <= MAX_REORDER_PENDING, "reorder stage grew");
        // Concealment is bounded by the codec's own limit, one burst per loss.
        assert!(
            r.plc_frames <= (MAX_PLC_PACKETS * 960) as u64 * r.plc_bursts,
            "PLC {} frames over {} bursts exceeds the per-burst bound",
            r.plc_frames,
            r.plc_bursts
        );
        assert!(
            r.plc_bursts >= r.injected_losses / 4,
            "losses were not repaired"
        );
        // And the audio actually came out: the play-out is within a hair of what
        // was sent, so nothing was silently dropped past the jitter cap either.
        assert!(
            r.played_frames as f64 >= 0.97 * r.sent_frames as f64,
            "played {} of {} sent frames",
            r.played_frames,
            r.sent_frames
        );
    }

    /// The same traffic for three hours, because the acceptance run is three
    /// hours and a defect that leaks a millisecond a talkspurt only becomes
    /// minutes after enough of them. The virtual clock makes it cost seconds;
    /// the max and the p95 are both asserted, so a slow accumulation cannot hide
    /// under a mean.
    #[test]
    fn three_hours_of_bursty_speech_stay_inside_the_latency_bound() {
        let r = bursty_speech(900, 20.0);
        eprintln!(
            "audio-latency: soak {:.0}s media, peak {:.0}ms, p95 {:.0}ms, \
             peak arrival {:.0}ms, {} resets",
            r.media_s, r.peak_latency_ms, r.p95_latency_ms, r.peak_arrival_ms, r.resets
        );
        assert!(
            r.media_s > 10_000.0,
            "the soak is not three hours: {:.0} s",
            r.media_s
        );
        assert!(
            r.peak_latency_ms < LATENCY_BOUND_MS,
            "soak: latency grew to {:.0} ms over {:.0} s (bound {} ms)",
            r.peak_latency_ms,
            r.media_s,
            LATENCY_BOUND_MS
        );
        assert!(
            r.p95_latency_ms < P95_LATENCY_BOUND_MS,
            "soak: p95 latency {:.0} ms over {:.0} s (bound {} ms)",
            r.p95_latency_ms,
            r.media_s,
            P95_LATENCY_BOUND_MS
        );
        assert!(
            r.peak_arrival_ms < ARRIVAL_BOUND_MS,
            "soak: upstream arrival delay grew to {:.0} ms",
            r.peak_arrival_ms
        );
        assert!(
            r.peak_pending <= MAX_REORDER_PENDING,
            "soak: the reorder stage grew"
        );
        assert_eq!(r.resets, r.silences - 1, "soak: one reset per talkspurt");
    }

    /// A deterministic fuzz over what the wire can hand the reorder stage and
    /// the jitter buffer: timestamp jumps (talkspurts), reordering, duplicates,
    /// sequence-number jumps, loss and an occasionally undecodable payload, in
    /// random order. It asserts the properties that must hold for *any* input —
    /// no panic, and no queue that grows — rather than a specific outcome,
    /// because a fuzz's value is the inputs nobody imagined.
    #[test]
    fn a_fuzzed_wire_never_panics_and_never_grows_a_queue() {
        use opus_pure::{Application, MAX_PACKET_BYTES, OpusEncoder};

        /// SplitMix64, so a failure is reproducible byte for byte.
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = self.0;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^ (z >> 31)
            }
            fn below(&mut self, n: u64) -> u64 {
                if n == 0 { 0 } else { self.next() % n }
            }
        }

        const BLOCK: usize = 960;
        let cfg = JitterConfig::lan();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).expect("encoder");
        let tone: Vec<f32> = (0..BLOCK).map(|i| (i as f32 * 0.1).sin() * 0.3).collect();
        let mut buf = vec![0u8; MAX_PACKET_BYTES];
        let n = encoder.encode(&tone, BLOCK, &mut buf).expect("encode");
        let speech = buf[..n].to_vec();

        let mut stream = AudioStream {
            decoder: OpusPure::new(OPUS_RATE, 1).expect("decoder"),
            pcm: Pcm::new(OPUS_RATE, 1),
            pending: BTreeMap::new(),
            next_seq: None,
            last_rtp: None,
            newest_arrival: Duration::ZERO,
            jitter: JitterBuffer::new(cfg),
            packets: 0,
            plc_frames: 0,
            plc_bursts: 0,
            resets: 0,
            duplicates: 0,
            reorder_flushes: 0,
        };
        let mut report = DecodeReport::default();
        let mut out = vec![0.0f32; BLOCK];
        let mut rng = Rng(0xC0FF_EE00_1234_5678);
        let mut now = Duration::ZERO;
        let mut seq = 0u64;
        let mut rtp = 0u64;
        for step in 0..20_000u64 {
            // The device clock advances a little, or a lot for a stall.
            now += Duration::from_millis(if rng.below(50) == 0 {
                rng.below(5_000)
            } else {
                rng.below(25)
            });
            for _ in 0..rng.below(4) {
                // The sequence number either continues, jumps forward (a
                // numbering break), or goes backwards (a duplicate).
                seq = match rng.below(10) {
                    0 => seq.saturating_sub(rng.below(5)),
                    1 => seq + rng.below(80),
                    _ => seq + rng.below(2),
                };
                // The timestamp repeats (jitter), advances one packet, or jumps
                // forward up to a minute (a talkspurt after silence).
                rtp = match rng.below(10) {
                    0 => rtp,
                    1 => rtp + rng.below(60) * u64::from(RATE),
                    _ => rtp + u64::from(RATE) / 50,
                };
                let payload: &[u8] = match rng.below(20) {
                    0 => &[],
                    1 => &buf[..rng.below(n as u64 + 1) as usize],
                    _ => &speech,
                };
                let arrival = now + Duration::from_millis(rng.below(60));
                stream.accept(seq, rtp, arrival, payload, &mut report, None);
                seq += 1;
                // Bounded, always: the reorder stage never grows past its cap and
                // the jitter buffer resyncs rather than accumulating.
                assert!(
                    stream.pending.len() <= MAX_REORDER_PENDING,
                    "the reorder stage grew to {} at step {step}",
                    stream.pending.len()
                );
                assert!(
                    stream.jitter.depth() <= cfg.max_depth_frames,
                    "the jitter buffer grew to {} at step {step}",
                    stream.jitter.depth()
                );
            }
            stream.tick(now, &mut report, None);
            let _ = stream.jitter.play(&mut out);
            assert!(stream.pending.len() <= MAX_REORDER_PENDING);
            assert!(stream.jitter.depth() <= cfg.max_depth_frames);
        }
        assert!(stream.packets > 0, "the fuzz never decoded a packet");
    }

    /// Phase 2 FEC recovery in the loss path: one dropped packet in an
    /// otherwise clean stream must be repaired from the next packet's
    /// in-band FEC copy, not by empty-packet concealment. The wiring is
    /// observable in the counters: every received packet decoded exactly
    /// once (19), no PLC frame synthesised for the hole, one repair
    /// burst, and the recovered frame queued in the jitter buffer.
    #[test]
    fn a_single_packet_loss_is_recovered_via_fec_not_plc() {
        use crate::audio::{AudioEncoder as _, EncodeConfig, OpusPureEncoder};

        // Twenty frames of a changing speech-like tone, encoded with the
        // product default (FEC on), so packet 11 carries a copy of 10.
        let mut encoder =
            OpusPureEncoder::new(OPUS_RATE, 1, EncodeConfig::default()).expect("encoder");
        let mut packet_buf = vec![0u8; crate::audio::MAX_PACKET_BYTES];
        let mut packets: Vec<Vec<u8>> = Vec::new();
        let mut phase = 0.0f32;
        for frame in 0..20u32 {
            let mut pcm = vec![0.0f32; 960];
            for s in pcm.iter_mut() {
                phase +=
                    2.0 * std::f32::consts::PI * (180.0 + 10.0 * frame as f32) / OPUS_RATE as f32;
                *s = 0.3 * phase.sin() + 0.1 * (2.0 * phase).sin();
            }
            let n = encoder.encode(&pcm, &mut packet_buf).expect("encode");
            assert!(n > 0, "frame {frame} encoded to nothing");
            packets.push(packet_buf[..n].to_vec());
        }

        let mut stream = AudioStream {
            decoder: OpusPure::new(OPUS_RATE, 1).expect("decoder"),
            pcm: Pcm::new(OPUS_RATE, 1),
            pending: BTreeMap::new(),
            next_seq: None,
            last_rtp: None,
            newest_arrival: Duration::ZERO,
            jitter: JitterBuffer::new(JitterConfig::lan()),
            packets: 0,
            plc_frames: 0,
            plc_bursts: 0,
            resets: 0,
            duplicates: 0,
            reorder_flushes: 0,
        };
        let mut report = DecodeReport::default();
        for seq in 0..20u64 {
            if seq == 10 {
                continue; // the single loss
            }
            let arrival = Duration::from_millis(seq * 20 + 12);
            stream.accept(
                seq,
                seq * 960,
                arrival,
                &packets[seq as usize],
                &mut report,
                None,
            );
        }
        assert_eq!(stream.packets, 19, "every received packet decoded once");
        assert_eq!(
            stream.plc_frames, 0,
            "the single-packet hole was concealed instead of FEC-recovered"
        );
        assert_eq!(stream.plc_bursts, 1, "exactly one loss burst");
        assert!(
            stream.jitter.depth() > 0,
            "the recovered frame was not queued for play-out"
        );
    }
}
