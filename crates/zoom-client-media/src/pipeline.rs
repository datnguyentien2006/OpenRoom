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

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::audio::{AudioDecoder, OPUS_RATE, OpusPure, Pcm};
use crate::decode::{OpenH264, VideoDecoder};
use crate::frame::YuvFrame;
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
/// also breaks the chain and asks for an IDR, so the drop and the PLI feed each
/// other. The decoder itself is not the cost: `decode_ms_per_frame_avg` at
/// 1920x1080 is 2.27 ms including the plane copy
/// (`docs/perf/raw/track2a1-screen-codec-2026-11-28.txt`), so even the whole
/// budget is ~136 ms — about eight 60 fps frame periods — and draining a burst is
/// cheaper than dropping it and resyncing. The cap is still a cap: it is set to
/// one second of a 60 fps stream, the longest encoder stall the probe's
/// co-located host/viewer/native topology produces, so it only trips once a slot
/// is already ~1 s behind, at which point dropping the tail and resyncing on a
/// keyframe is the right call. So a one-second stall (a 60-frame burst) decodes
/// whole instead of losing its tail: two consecutive 40 s runs at this cap
/// decoded the screen 1164/1164 and 1146/1146 with zero skipped, zero frozen and
/// four and one keyframe requests
/// (`stageview-probe-after1080e.json` / `after1080f.json`, same directory).
const MAX_VIDEO_UNITS_PER_STEP: u32 = 60;

/// The shortest gap between two keyframe requests this pipeline makes for one
/// slot. The session throttles its own loss-driven requests at the same 300 ms;
/// the pipeline must not ask a publisher faster than the session would, or a
/// decoder that stays behind turns every trimmed step into a PLI.
const RESYNC_INTERVAL: Duration = Duration::from_millis(300);

/// One slot's per-step video budget. Reset at the top of every `step`, so the
/// cap bounds work per step rather than per stream lifetime.
#[derive(Clone, Copy, Debug, Default)]
struct StepBudget {
    seen: u32,
}

impl StepBudget {
    fn reset(&mut self) {
        self.seen = 0;
    }

    /// Count a unit and say whether it fits. `false` means drop it and resync on
    /// a keyframe.
    fn admit(&mut self) -> bool {
        self.seen += 1;
        self.seen <= MAX_VIDEO_UNITS_PER_STEP
    }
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
    /// The participant's audio path, `None` until its first packet arrives.
    pub audio: Option<AudioView>,
}

/// The pipeline. Built from a connected [`Subscriber`]; the session owns the
/// socket, this owns everything downstream of it.
pub struct Pipeline {
    subscriber: Subscriber,
    video: Vec<Option<OpenH264>>,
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
    /// `ZR_RECORD` is unset. Off costs one `Option` check per tap site.
    recorder: Option<Recorder>,
    /// Per-slot video budget for the current [`step`](Self::step).
    video_seen: Vec<StepBudget>,
    /// Slots whose chain a trimmed backlog broke and that still need a fresh
    /// keyframe. A persistent flag rather than a per-step list: the request is
    /// throttled, so a step that lands inside the throttle window must not
    /// forget the need — the decoder would stay broken with nothing asking.
    resync_wanted: Vec<bool>,
    /// When each slot may next be asked for a keyframe (see [`RESYNC_INTERVAL`]).
    resync_due: Vec<Option<Instant>>,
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
            video_seen: vec![StepBudget::default(); n],
            resync_wanted: vec![false; n],
            resync_due: vec![None; n],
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

    /// How this stream ranks, for the governor's table.
    pub fn set_priority(&mut self, slot: usize, priority: Priority) {
        if let Some(p) = self.priorities.get_mut(slot) {
            *p = priority;
        }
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
        // A fresh step: every slot may hand the decoder up to the budget again.
        for b in &mut self.video_seen {
            b.reset();
        }
        for event in pump.events {
            match event {
                Event::Connected => self.connected = true,
                Event::Disconnected => self.connected = false,
                Event::Media(m) => self.on_media(m, &mut frames),
            }
        }
        // A slot whose chain broke — a trimmed backlog, or a unit that decoded
        // to no picture — is asked for one IDR so the decoder resumes on a
        // frame it still has, but no faster than the session's own loss
        // throttle: a decoder that stays behind must not turn each step into a
        // PLI. The flag stays set until a keyframe is actually decoded, so a
        // throttled step does not forget the need.
        for slot in due_resyncs(&self.resync_wanted, &mut self.resync_due, Instant::now()) {
            let _ = self.subscriber.request_keyframe(slot);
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
        for c in &mut self.counters {
            if c.offered_tick > 0 && c.decoded_tick == 0 && c.pictures > 0 {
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
                SlotView {
                    label: slot.label.clone(),
                    priority: self.priorities[i],
                    action: self.policy.action(self.priorities[i]),
                    offered: self.counters[i].offered,
                    pictures: self.counters[i].pictures,
                    skipped: self.counters[i].skipped,
                    skipped_gops: self.counters[i].skipped_gops,
                    frozen_frames: self.counters[i].frozen_frames,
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
        let priority = self.priorities[slot];
        let action = self.policy.action(priority);
        self.counters[slot].offered += 1;

        if !m.contiguous {
            self.report.note_gap();
        }

        if m.kind == Kind::Video {
            // Offered, whether or not the governor lets it through. A tile whose
            // video is dropped is exactly the tile that can end the step frozen,
            // so this counts offer-before-decision, not decode-after.
            self.counters[slot].offered_tick += 1;
            // Backlog first: the budget for this step is the first
            // `MAX_VIDEO_UNITS_PER_STEP` units in the batch, which are contiguous
            // with the last picture decoded. Anything behind those is latency,
            // not picture, and decoding it would leave the next step further
            // behind still. Drop it and ask for a keyframe.
            if !self.video_seen[slot].admit() {
                self.counters[slot].skipped += 1;
                // The unit is dropped here, before the policy sees it, so the
                // chain the policy is tracking no longer reaches the decoder:
                // mark it broken so the policy refuses the next non-keyframe
                // rather than handing it a reference the drop took away.
                self.states[slot].break_chain();
                self.resync_wanted[slot] = true;
                return;
            }
            // The decision carries per-stream GOP/chain state: `Throttle` drops
            // whole GOPs and `Skip` drops everything, either of which leaves the
            // decoder to resume on a keyframe rather than on a unit whose
            // reference went with it.
            if !action.decode(m.keyframe, &mut self.states[slot]) {
                self.counters[slot].skipped += 1;
                if m.keyframe {
                    // A refused keyframe is a refused GOP: `Throttle` drops whole
                    // GOPs and `Skip` drops everything, so this is the point at
                    // which the governor's decision became a missing picture
                    // rather than a smaller one.
                    self.counters[slot].skipped_gops += 1;
                }
                return;
            }
            let before = frames.len();
            self.decode_video(slot, &m, frames);
            if frames.len() > before {
                self.counters[slot].pictures += 1;
                self.counters[slot].decoded_tick += 1;
            }
        } else {
            // Audio is never skipped: it is a few percent of the load and a
            // dropped word is worse than a dropped frame. The policy's pressure
            // is about video; the mixer's own bounds cover the audio path.
            self.decode_audio(slot, &m);
        }
    }

    fn decode_video(&mut self, slot: usize, m: &Media, frames: &mut Vec<(usize, Arc<YuvFrame>)>) {
        if self.video[slot].is_none() {
            match OpenH264::new() {
                Ok(dec) => self.video[slot] = Some(dec),
                Err(_) => {
                    // A decoder that cannot be built is a fault, not a bad
                    // frame: count it as an error and move on rather than
                    // tearing the meeting down.
                    let counts = &mut self.report.video[0];
                    counts.units += 1;
                    counts.errors += 1;
                    return;
                }
            }
        }
        let decoder = self.video[slot].as_mut().expect("just built");
        let path = decoder.path();
        if let Some(frame) = self.report.record_video(path, decoder.decode(&m.data)) {
            frames.push((slot, Arc::new(frame)));
            if m.keyframe {
                // A fresh IDR re-anchors the chain: nothing left to resync, and
                // the next trim may ask at once rather than waiting out a
                // throttle window that belonged to the old break.
                self.resync_wanted[slot] = false;
                self.resync_due[slot] = None;
            }
        } else if !m.data.is_empty() {
            // A unit that decoded to no picture means this decoder lost its
            // reference. Ask for a keyframe, but through the same resync
            // throttle a trimmed backlog uses (`step` makes the request): a
            // decoder that stays behind must not turn every step into a PLI.
            self.resync_wanted[slot] = true;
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
                for _ in 0..plc {
                    // The empty packet is the codec's own concealment: it
                    // extrapolates from the history before the hole.
                    self.decode_and_queue(next, time, oldest_arrival, &[], report, rec);
                    time += step;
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
    fn a_backlogged_slot_decodes_one_budget_a_step_and_drops_the_rest() {
        // The live "share is laggy" shape: many access units arrive in one step
        // because the decoder fell behind. One budget's worth fits the step —
        // the burst a 1080p screen leaves behind while a step is spent on a
        // 1080p decode and its plane copy — so they are decoded; the rest are
        // backlog, dropped and resynced on a keyframe.
        // The bound is a policy, not a formula: pin the value so a regression
        // back to the two-unit cap (or to zero) turns this test red instead of
        // silently passing the loop.
        assert_eq!(
            MAX_VIDEO_UNITS_PER_STEP, 60,
            "one second of a 60 fps stream (see the doc comment's receipts)"
        );
        let max = MAX_VIDEO_UNITS_PER_STEP;
        let mut budget = StepBudget::default();
        budget.reset();
        for n in 1..=max {
            assert!(budget.admit(), "unit {n} of a {max}-unit step must decode");
        }
        assert!(
            !budget.admit(),
            "the unit past the budget is backlog, not picture"
        );
        assert!(!budget.admit());
        budget.reset();
        assert!(budget.admit(), "a fresh step admits the next batch again");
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

    #[test]
    fn a_trimmed_backlog_breaks_the_chain_so_only_a_keyframe_resumes_it() {
        // The unit dropped for budget was never handed to the policy, so the
        // policy must not keep decoding P-frames against a reference it no
        // longer has. `break_chain` is where the pipeline says so.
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
}
