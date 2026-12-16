//! Adaptive jitter buffer, clock-drift compensation and lip-sync skew.
//!
//! The receive path in [`crate::pipeline`] hands decoded audio straight to the
//! [`crate::mixer`], which is correct on a loopback dev stack and wrong on a
//! real call. Three things that a real network does and a loopback does not sit
//! between "a packet arrived" and "the speaker heard it":
//!
//! - **Jitter.** Packets do not arrive every 20 ms; they arrive in pairs and
//!   gaps. A decoder that plays each packet the instant it arrives underruns on
//!   the next gap and grows a backlog on the burst. The fix is to hold a target
//!   depth, chosen from the *observed* jitter rather than a constant, and play
//!   out of that delay — an adaptive jitter buffer.
//! - **Drift.** Two crystals never agree. A publisher's 48 kHz is not this
//!   machine's 48 kHz; at ±200 ppm the publisher produces roughly 2.2 s more
//!   audio than the speaker plays over a three-hour meeting. Uncompensated, that
//!   is either an ever-growing delay (the buffer fills) or constant underruns
//!   (the buffer drains). The fix is the same phase-carrying resampler the mixer
//!   already uses, with its ratio set from the observed ratio of the producer's
//!   media clock to the device's clock — the inverse of the crystal mismatch.
//! - **Loss.** A packet that never arrives leaves a 20 ms hole. A sequence gap
//!   says so even though the audio is gone. When the decoder is in the path it
//!   has already filled the gap from its own history — Opus packet-loss
//!   concealment, an empty packet to [`AudioDecoder::decode`](crate::audio::AudioDecoder::decode)
//!   — and hands this stage a real frame for the slot. This stage's own
//!   concealment is the backstop for the case the decoder did not see: it keeps
//!   the *timeline* (the slot's 20 ms of play-out) rather than letting play-out
//!   stall and drift behind the sender.
//!
//! [`LipSync`] is the measurement the operator asked for: given each stream's
//! RTCP sender-report mapping (NTP ↔ RTP), the audio and video play-out instants
//! can be compared, and the skew between them is what a person hears as
//! "the mouths are out of sync".
//!
//! # Why this is a value and not a thread
//!
//! [`JitterBuffer`] takes an arrival time and a play-out request and returns
//! samples; it owns no clock and does not sleep. That is what lets the
//! three-hour test below run in milliseconds of wall time against a *virtual*
//! clock — the same design rule the rest of this crate follows (see
//! [`crate::capture`]: the caller decides when to pull).

use std::collections::VecDeque;
use std::time::Duration;

use crate::conceal::decay_tail;
use crate::resample::Resampler;

/// The device frame rate every stream is handled at. Opus decodes at 48 kHz and
/// so does every speaker this product targets, so the buffer does not resample
/// for format — only for drift.
pub const RATE: u32 = 48_000;

/// A jitter buffer far past this depth is a bug, not a network: at 48 kHz this
/// is five seconds.
pub const ABSOLUTE_MAX_DEPTH_FRAMES: usize = 5 * RATE as usize;

/// Media seconds the drift estimate waits for before it is trusted. Below this
/// the window is too short for arrival jitter to average away, so the ratio
/// stays at nominal rather than chasing noise.
const MIN_DRIFT_WINDOW_S: f64 = 2.0;

/// The most packets one sequence gap will conceal. A larger jump is a
/// discontinuity — a new stream, or a long silence — and synthesising seconds of
/// audio for it would be worse than a hole.
const MAX_CONCEAL_PACKETS: usize = 25;

/// The longest span of concealment that is played at all, in frames. Past 60 ms
/// the codec's extrapolation is a buzz, not a word, so the rest of a gap is
/// silence; the pipeline enforces the same bound on the decoder side.
pub const MAX_CONCEAL_FRAMES: usize = 3 * 960;

/// How fast the play-out ratio follows its estimate, per packet. One percent is
/// a time constant of about a second: the ratio is *slowly adjusted* so a single
/// noisy measurement cannot step it and modulate the pitch.
const RATIO_SLEW: f64 = 0.01;

/// The proportional gain that steers the play-out depth back to its target, in
/// ratio units per unit of relative depth error. It is the restoring force: it
/// stops the queue's random walk from drifting off before the slow trim below
/// completes a lap. Kept small so the proportional term on its own never reaches
/// the drift clamp even at a fully empty queue.
const DEPTH_GAIN: f64 = 6e-4;

/// The gain of the slow depth trim, in ratio units per unit of relative depth
/// error per packet. A proportional term alone holds the depth at its balance
/// point, not at the setpoint: the queue's random walk spends more time near the
/// empty floor than above the target, so the *mean* held depth settles tens of
/// percent short, and how far short depends on the phase between arrivals and
/// device pulls — the bistability this controller exists to remove. This
/// integral term accumulates the (deadbanded) depth error slowly and trims the
/// ratio until the mean held depth is the setpoint, whichever phase the run
/// started on. It is a bounded-rate integrator, which is what keeps it from
/// winding up across a talkspurt discontinuity.
const DEPTH_TRIM_SLEW: f64 = 1e-6;
/// The per-packet leak of the slow trim. It bounds the integrator's DC authority
/// (`DEPTH_TRIM_SLEW / DEPTH_TRIM_DECAY`) so a start-up transient that drains the
/// queue cannot wind it up and freeze the ratio off the producer's clock, and it
/// makes the trim a *finite-DC-gain* term: the loop still reaches zero mean depth
/// error (the plant itself is an integrator, so the loop gain is unbounded at
/// DC), but a transient cannot be stored as a permanent bias. 5e-4/packet at 50
/// packets/s is a ~40 s time constant: long against the buffer's dynamics, short
/// against a run.
const DEPTH_TRIM_DECAY: f64 = 5e-4;
/// The most the slow trim may contribute, in ratio units (200 ppm). Bounded well
/// under the drift clamp so the trim alone cannot drag the ratio into it, and so
/// the trim's own limit cycle (a bounded-rate integrator on a bounded plant)
/// stays inside the deadband.
const DEPTH_TRIM_MAX: f64 = 2e-4;

/// The low-pass time constant for the fill level the depth term reads, in
/// device blocks of 20 ms. The device pulls in bursts — a 10 ms callback drains
/// a 20 ms block at an irregular cadence, and the pacer produces zero, one or
/// two blocks in a pass — so the instantaneous queue depth is a packet-wide
/// sawtooth. A proportional term on the raw depth turns that swing into ratio
/// chatter: measured on the operator's 40 ms-buffer run, the controller sat at
/// its ±1000 ppm clamp in **79 %** of blocks. Forty blocks is ~0.8 s: long
/// enough to see the queue's trend, short enough to still correct a real offset.
const DEPTH_SMOOTH_BLOCKS: f64 = 40.0;

/// The deadband around the target depth, as a fraction of the target. Inside it
/// the depth error reads as zero, so a queue that is merely wobbling about its
/// target does not steer the ratio at all. It is what keeps the steady-state
/// clamped fraction near zero instead of the depth term crossing the clamp on
/// every device-pull swing. Kept small (5 % of the target, a couple of
/// milliseconds) so the restoring force still catches the queue's random walk
/// before it empties: the three-hour soak's underrun bound is what fixes it.
const DEPTH_DEADBAND: f64 = 0.05;

/// How many times the smoothed arrival deviation the buffer holds, on top of
/// [`JitterConfig::min_target_frames`]. Three times a *mean* deviation does not
/// cover the tail of a uniform jitter distribution (the worst gap is four times
/// the mean), and the acceptance run showed it: 45 underruns in three hours at
/// ±30 ms jitter. Five times covers that tail inside the 120 ms ceiling.
const JITTER_TARGET_MULTIPLE: f64 = 5.0;

/// The rolling window, in packets, over which the inter-arrival deviation's
/// p50/p95/p99 are reported. Six hundred packets is 12 s at 20 ms: long enough
/// that the tail is a tail and not the last hiccup, short enough to track a
/// network that changes within a minute.
const JITTER_WINDOW: usize = 600;

/// How the adaptive depth target is chosen from the observed jitter.
///
/// The product default is [`Mean`](TargetPolicy::Mean). The sweep
/// (`scripts/audio-latency-sweep.sh`) measures the alternative — hold the
/// observed **tail** rather than the mean — against it, so the default is a
/// measured choice rather than an assumption.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetPolicy {
    /// `min_target + mean × JITTER_TARGET_MULTIPLE`. The multiple covers the
    /// tail of a uniform distribution, but not necessarily a bursty one.
    Mean,
    /// The larger of the mean-based target and `p95 + margin`: hold the depth
    /// the 95th-percentile inter-arrival actually needs, which is the number the
    /// underrun question is about.
    P95PlusMargin,
}

/// How the buffer is sized. The defaults are LAN-real: one packet of delay to
/// start, a cap at the mixer's own bound, and a drift trim of a few thousand
/// parts per million so a host whose clocks are badly mismatched can still lock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JitterConfig {
    /// Frames per channel in one packet. 20 ms of Opus is 960.
    pub packet_frames: usize,
    /// The smallest depth the buffer holds back, in frames. Zero means "play
    /// whatever is there", which is only right for a loopback test.
    pub min_target_frames: usize,
    /// The largest adaptive target, in frames.
    pub max_target_frames: usize,
    /// The hard cap: past this the oldest frames are dropped and counted.
    pub max_depth_frames: usize,
    /// The most the play-out ratio may deviate from 1.0, in parts per million.
    pub max_drift_ppm: f64,
    /// Length of the fade applied when play-out starts, after a resync, or at a
    /// new talkspurt, in frames. A step from silence to speech is a click.
    pub fade_frames: usize,
    /// How the adaptive target is derived from the observed jitter.
    pub target_policy: TargetPolicy,
    /// Extra frames added to the p95 floor under
    /// [`TargetPolicy::P95PlusMargin`]. Two packets of margin absorbs the packet
    /// that lands just past the observed tail.
    pub p95_margin_frames: usize,
}

impl JitterConfig {
    /// The product's LAN default: one packet of held delay, adapting up to
    /// 120 ms, capped where the mixer is, trimming up to 1000 ppm.
    pub fn lan() -> Self {
        Self {
            packet_frames: 960,
            min_target_frames: 960,
            max_target_frames: 120 * (RATE as usize / 1000),
            max_depth_frames: 200 * (RATE as usize / 1000),
            max_drift_ppm: 1_000.0,
            fade_frames: 240,
            target_policy: TargetPolicy::Mean,
            p95_margin_frames: 2 * 960,
        }
    }

    /// Pass-through: no held delay, no drift trimming. The behaviour the mixer
    /// had before this module existed, so a test that wants raw timing keeps it.
    pub fn passthrough() -> Self {
        Self {
            packet_frames: 960,
            min_target_frames: 0,
            max_target_frames: 0,
            max_depth_frames: ABSOLUTE_MAX_DEPTH_FRAMES,
            max_drift_ppm: 0.0,
            fade_frames: 0,
            target_policy: TargetPolicy::Mean,
            p95_margin_frames: 0,
        }
    }

    /// The same config, targeting the observed p95 plus margin instead of the
    /// mean — the sweep's alternative policy, applied from one place so the two
    /// runs differ in exactly this.
    pub fn with_p95_floor(mut self, margin_frames: usize) -> Self {
        self.target_policy = TargetPolicy::P95PlusMargin;
        self.p95_margin_frames = margin_frames;
        self
    }
}

impl Default for JitterConfig {
    fn default() -> Self {
        Self::lan()
    }
}

/// What one play-out produced, so a caller can account for it without reading
/// six accessors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Played {
    /// Frames copied from the queue.
    pub real_frames: usize,
    /// Frames the queue could not supply and which were concealed by a decaying
    /// continuation of the last sample. Non-zero on a hiccup; growing without
    /// bound means the clock is wrong.
    pub concealed_frames: usize,
    /// Whether the queue could not fill the device buffer: a true underrun, the
    /// event the acceptance bounds are written on.
    pub underrun: bool,
    /// Whether the buffer was still priming the held delay, i.e. the silence was
    /// deliberate and belongs to no stream yet.
    pub priming: bool,
}

/// Per-stream counters, for the stats panel and the acceptance test.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct JitterStats {
    /// **Path underrun**: a play-out that fell short of a full device buffer, so
    /// this participant's jitter buffer could not fill it. The "underruns" of
    /// the acceptance bound. Not a **device xrun**
    /// ([`crate::playback::Playback::underruns`]), which is the speaker's own
    /// callback starving on the ring: the two are reported separately because
    /// they name different stages (held jitter delay too small versus ring
    /// drained faster than the pacer filled it).
    pub underruns: u64,
    /// Frames dropped because the queue exceeded [`JitterConfig::max_depth_frames`]
    /// (the "forced skips" of the bound).
    pub forced_skip_frames: u64,
    /// Total frames concealed, lost packets included.
    pub concealed_frames: u64,
    /// Packets the sequence numbers said never arrived.
    pub lost_packets: u64,
    /// Packets that arrived after their slot had already been concealed.
    pub late_packets: u64,
    /// Duplicates and packets older than the play-out point, dropped before the
    /// mixer: accepting one would add 20 ms of latency for no audio.
    pub duplicates: u64,
    /// Play-out points moved forward past the cap. Each one is a cross-faded
    /// discontinuity, never a burst of concealment.
    pub resyncs: u64,
    /// New talkspurts (a timestamp jump after silence) that reset the play-out
    /// point rather than concealing the silence.
    pub talkspurts: u64,
    /// Frames dropped instead of played seconds late: residue queued before a
    /// discontinuity, and the start-up backfill trimmed to the priming floor.
    pub stale_frames: u64,
    /// The deepest the queue ever got, in frames.
    pub peak_depth_frames: usize,
    /// The play-out ratio currently applied, for a drift readout.
    pub ratio: f64,
    /// How often the ratio estimate hit its clamp. A controller pinned at the
    /// clamp is chasing a clock it cannot follow and will resync instead.
    pub ratio_clamped: u64,
    /// Now minus the smallest arrival-versus-RTP delay seen on this stream: the
    /// queueing delay on the network path, in milliseconds. Not the whole
    /// network delay (that needs a clock shared with the sender) but the part
    /// that grows when something upstream is buffering. **Relative to the
    /// minimum seen on this stream**, which is the only origin that needs no
    /// clock shared with the sender; the first packets set that minimum, so the
    /// trend starts near zero and stays there unless something starts queueing.
    pub arrival_delay_ms: f64,
    /// The largest [`arrival_delay_ms`](Self::arrival_delay_ms) seen.
    pub peak_arrival_delay_ms: f64,
    /// The inter-arrival deviation's p50/p95/p99, in milliseconds, over a
    /// rolling window of the last [`JITTER_WINDOW`] packets, plus the smoothed
    /// mean. The mean (× [`JITTER_TARGET_MULTIPLE`]) sizes the buffer under the
    /// default policy; the tail is what starves a play-out, so comparing the
    /// target to the p95 (not the mean) is the question the acceptance run asks:
    /// is the target below the tail it has to ride out? Distinct from the
    /// *depth* (`AudioView::jitter_frames`), which is how much is queued now.
    pub jitter_mean_ms: f64,
    pub jitter_p50_ms: f64,
    pub jitter_p95_ms: f64,
    pub jitter_p99_ms: f64,
}

/// One stream's adaptive buffer.
pub struct JitterBuffer {
    cfg: JitterConfig,
    /// Device-rate mono samples waiting to play, oldest first.
    queue: VecDeque<f32>,
    /// The shared phase-carrying resampler, applying the drift ratio so the
    /// stream lands on the device's clock.
    resampler: Resampler,
    /// The play-out ratio: 1.0 is nominal, above stretches, below compresses.
    ratio: f64,
    /// The fill level the depth term reads, low-passed over
    /// [`DEPTH_SMOOTH_BLOCKS`] device blocks. `NaN` until the first play after
    /// priming (or a reset), when it is seeded from the queue's depth.
    depth_lp: f64,
    /// The slow depth trim: an integral of the deadbanded depth error, in ratio
    /// units, bounded by [`DEPTH_TRIM_MAX`]. It is what makes the *mean* held
    /// depth converge to the setpoint instead of to the proportional balance
    /// point. Reset wherever the depth estimate restarts.
    depth_trim: f64,
    /// Smoothed inter-arrival deviation, in frames.
    jitter_frames: f64,
    /// The last [`JITTER_WINDOW`] inter-arrival deviations, in milliseconds, so
    /// the report can give the distribution rather than only its mean. A ring:
    /// the oldest is dropped when the window is full.
    jitter_win: VecDeque<f64>,
    last_arrival: Option<Duration>,
    /// The anchor the drift estimate is measured from: the sender's RTP
    /// timestamp and the arrival instant it landed on. RTP, not the sequence
    /// number, because a sender that goes quiet advances its timestamp on the
    /// next talkspurt without emitting the packets for the silence — a sequence
    /// count would read that silence as drift.
    anchor: Option<(u64, Duration)>,
    /// The smallest `arrival - media` delay seen, which is the origin of the
    /// arrival-delay trend.
    min_delay: Option<f64>,
    /// The sequence number the next in-order packet should carry.
    next_seq: Option<u64>,
    /// Whether play-out has started, so priming is not counted as an underrun.
    primed: bool,
    /// Whether the last play found the queue empty. A silence between two
    /// talkspurts drains the queue and stays empty for seconds; without this,
    /// every 20 ms block of it would count as another underrun and the metric
    /// would measure the length of the silence rather than the fault.
    starved: bool,
    /// Cross-fade gain applied to the next played frame, `0.0..=1.0`. It blends
    /// from [`last_out`](Self::last_out) toward the new content, so a join that
    /// starts on sound (a resync) is continuous, not just a join that starts on
    /// silence.
    fade_gain: f32,
    /// The last sample value emitted by [`play`](Self::play), so a fade can
    /// start from it rather than from zero — a step *to* zero is a click too.
    last_out: f32,
    /// The last emitted step, so a hole at the device boundary — the queue
    /// running dry at the end of a talkspurt — continues the waveform's slope
    /// instead of freezing it. See [`crate::conceal::decay_tail`].
    last_slope: f32,
    stats: JitterStats,
}

impl JitterBuffer {
    pub fn new(cfg: JitterConfig) -> Self {
        debug_assert!(cfg.packet_frames > 0, "a packet has frames");
        debug_assert!(
            cfg.min_target_frames <= cfg.max_target_frames,
            "a target range with its ends swapped is not a range"
        );
        debug_assert!(cfg.max_target_frames <= cfg.max_depth_frames);
        Self {
            cfg,
            queue: VecDeque::new(),
            resampler: Resampler::new(1),
            ratio: 1.0,
            depth_lp: f64::NAN,
            depth_trim: 0.0,
            jitter_frames: 0.0,
            jitter_win: VecDeque::with_capacity(JITTER_WINDOW),
            last_arrival: None,
            anchor: None,
            min_delay: None,
            next_seq: None,
            primed: false,
            starved: false,
            fade_gain: if cfg.fade_frames > 0 { 0.0 } else { 1.0 },
            last_out: 0.0,
            last_slope: 0.0,
            stats: JitterStats::default(),
        }
    }

    pub fn stats(&self) -> JitterStats {
        self.stats
    }

    /// Frames currently waiting.
    pub fn depth(&self) -> usize {
        self.queue.len()
    }

    /// The depth held back from play-out right now, from the observed jitter.
    pub fn target_frames(&self) -> usize {
        // The floor is one packet of held delay; on top of it, the observed
        // jitter scaled by the policy. The default (Mean) uses the smoothed mean
        // deviation times `JITTER_TARGET_MULTIPLE` — five, because a *mean*
        // does not cover the tail of a uniform distribution. The alternative
        // (P95PlusMargin) holds the measured 95th percentile plus a margin,
        // which is the tail itself. Either way the ceiling stops a pathological
        // estimate from becoming seconds of latency.
        let mean_based =
            self.cfg.min_target_frames as f64 + self.jitter_frames * JITTER_TARGET_MULTIPLE;
        let from_jitter = match self.cfg.target_policy {
            TargetPolicy::Mean => mean_based,
            TargetPolicy::P95PlusMargin => {
                let p95_frames = self.stats.jitter_p95_ms / 1000.0 * f64::from(RATE);
                mean_based.max(p95_frames + self.cfg.p95_margin_frames as f64)
            }
        };
        (from_jitter as usize).min(self.cfg.max_target_frames)
    }

    /// Feed one decoded packet: its `seq` (RTP sequence, or any counter that
    /// advances by one per packet), its `rtp` timestamp (for the media clock and
    /// the arrival-delay trend), the `arrival` instant on the process's clock,
    /// and device-rate mono `samples` (the pipeline decodes Opus mono at
    /// [`RATE`]). Resampling for drift happens here, so the queue is always in
    /// the device's frames; a gap in `seq` becomes a concealment frame.
    ///
    /// A packet older than the play-out point — a duplicate, or a reordered
    /// straggler whose slot has already played — is dropped and counted. It used
    /// to be enqueued, which was a slow leak: every duplicate added 20 ms of
    /// delay that the mixer would only trim once the queue hit its cap.
    pub fn push(&mut self, seq: u64, rtp: u64, arrival: Duration, samples: &[f32]) {
        if let Some(next) = self.next_seq
            && seq < next
        {
            self.stats.duplicates += 1;
            return;
        }

        // Clock drift, measured feed-forward: the sender's media timeline — from
        // the RTP timestamps, which include the silence a sender skipped without
        // emitting packets — against the device's clock. Their ratio is how fast
        // the producer's crystal runs relative to ours, and its inverse is the
        // play-out ratio that keeps the queue steady. Arrival jitter is noise
        // that averages away as the window grows.
        match self.anchor {
            None => self.anchor = Some((rtp, arrival)),
            Some((rtp0, arrival0)) => {
                let media_s = rtp.saturating_sub(rtp0) as f64 / f64::from(RATE);
                let dev_s = arrival.saturating_sub(arrival0).as_secs_f64();
                if media_s > 0.0 {
                    // The trend the operator asked for: how much later than the
                    // sender's own timeline this packet arrived, relative to the
                    // best this stream has ever seen. A growing number is a queue
                    // somewhere upstream of this process.
                    let delay = dev_s - media_s;
                    let min = self.min_delay.map_or(delay, |m| m.min(delay));
                    self.min_delay = Some(min);
                    let trend = (delay - min) * 1000.0;
                    self.stats.arrival_delay_ms = trend;
                    self.stats.peak_arrival_delay_ms = self.stats.peak_arrival_delay_ms.max(trend);
                }
                if media_s >= MIN_DRIFT_WINDOW_S && dev_s > 0.0 && self.primed {
                    // The drift controller tracks the play-out clock; before
                    // play-out has primed there is no clock to match, and the
                    // start-up backfill would only pin the ratio.
                    self.steer_ratio(media_s, dev_s);
                }
            }
        }

        // Inter-arrival jitter, the same quantity RFC 3550's D is built from: how
        // far this gap strayed from one packet's worth of time. The gap in frames
        // is the gap in seconds times the rate, so the deviation is the absolute
        // difference from one packet.
        if let Some(prev) = self.last_arrival {
            let expected = self.cfg.packet_frames as f64 / f64::from(RATE);
            let dev =
                (arrival.saturating_sub(prev).as_secs_f64() - expected).abs() * f64::from(RATE);
            self.jitter_frames = 0.9 * self.jitter_frames + 0.1 * dev;
            self.stats.jitter_mean_ms = self.jitter_frames / f64::from(RATE) * 1000.0;
            // The same deviation, kept as a window so the report can give the
            // p50/p95/p99 as well as the mean. In milliseconds, which is how the
            // target is compared to it.
            if self.jitter_win.len() == JITTER_WINDOW {
                self.jitter_win.pop_front();
            }
            self.jitter_win.push_back(dev / f64::from(RATE) * 1000.0);
            self.recompute_jitter_percentiles();
        }
        self.last_arrival = Some(arrival);

        // Loss: a gap in the sequence is a packet that never arrived. Its 20 ms
        // slot still exists on the timeline, so enqueue a concealment frame for
        // each missing one rather than let play-out stall on the hole.
        match self.next_seq {
            Some(next) if seq > next => {
                let missing = (seq - next) as usize;
                self.stats.lost_packets += missing as u64;
                self.conceal(missing.min(MAX_CONCEAL_PACKETS));
            }
            _ => {}
        }
        self.next_seq = Some(self.next_seq.map_or(seq + 1, |n| n.max(seq + 1)));

        self.resample_in(samples);

        if self.queue.len() > self.cfg.max_depth_frames {
            if self.primed {
                self.resync();
            } else {
                // Before play-out starts an over-deep queue is the start-up
                // backfill (the sender, or the SFU's ring, releasing a second of
                // already-old audio at once), not the drift a resync reports. It
                // is dropped to the priming floor and counted as stale, so
                // minute 1 shows a clean prime rather than thousands of
                // forced-skip frames and a pinned ratio.
                let drop = self.queue.len().saturating_sub(self.cfg.min_target_frames);
                self.queue.drain(..drop);
                self.stats.stale_frames += drop as u64;
                self.fade_gain = 0.0;
            }
        }
        self.stats.peak_depth_frames = self.stats.peak_depth_frames.max(self.queue.len());
    }

    /// Enqueue silence for `packets` concealed slots, sized by the current
    /// drift ratio so the concealed time occupies the same span on the queue's
    /// clock as the sender's lost packets did. Past [`MAX_CONCEAL_FRAMES`] the
    /// rest of the gap is not concealed at all: synthetic audio that long is a
    /// tone, not a repair.
    fn conceal(&mut self, packets: usize) {
        let want = ((packets * self.cfg.packet_frames) as f64 * self.ratio) as usize;
        let frames = want.min(MAX_CONCEAL_FRAMES);
        self.queue.extend(std::iter::repeat_n(0.0f32, frames));
    }

    /// A new talkspurt: the sender was silent and its timestamp jumped. There is
    /// no audio for the silence and no point playing the residue that was queued
    /// before it, so drop that residue, restart the drift estimate and the
    /// priming, and fade in at the first real frame.
    ///
    /// This is what the old path did not do: it concatenated the audio before a
    /// silence with the audio after it, then fed the result to a concealment
    /// decoder, so a ten-second silence became ten seconds of buzz queued in
    /// front of the speech.
    pub fn discontinuity(&mut self) {
        self.stats.talkspurts += 1;
        let stale = self.queue.len();
        if stale > 0 {
            self.queue.clear();
            self.stats.stale_frames += stale as u64;
        }
        self.anchor = None;
        self.min_delay = None;
        self.last_arrival = None;
        self.jitter_frames = 0.0;
        self.jitter_win.clear();
        // The sender's numbering may or may not continue across the silence; a
        // talkspurt must not be read as loss either way.
        self.next_seq = None;
        // A sender's timestamp jump is not jitter and says nothing about its
        // clock; keep the ratio we had rather than relearning from one sample.
        self.primed = false;
        self.fade_gain = 0.0;
        self.depth_lp = f64::NAN;
        self.depth_trim = 0.0;
    }

    /// The drift controller: from the producer's clock ratio and the fill
    /// level, choose the play-out ratio the resampler applies.
    ///
    /// The feed-forward term (`estimate`) matches the producer's clock. The
    /// proportional term on the depth error is what stops the queue's random
    /// walk from eventually draining: jitter fills the buffer in clumps and long
    /// gaps drain it, and with only the clock term there is nothing that pulls
    /// it back. The slow integral trim removes the offset the proportional term
    /// leaves — it is what makes the *mean* depth the setpoint rather than the
    /// balance point, and so what makes the held depth independent of the phase
    /// between arrivals and device pulls. All three read through a low-passed
    /// depth and a deadband, so a bursty device pull cannot chatter the ratio
    /// across the drift clamp.
    fn steer_ratio(&mut self, media_s: f64, dev_s: f64) {
        let drift_limit = self.cfg.max_drift_ppm * 1e-6;
        let estimate = dev_s / media_s;
        let target = self.target_frames().max(1) as f64;
        let depth = if self.depth_lp.is_nan() {
            self.queue.len() as f64
        } else {
            self.depth_lp
        };
        let error = (target - depth) / target;
        let depth_error = if error.abs() <= DEPTH_DEADBAND {
            0.0
        } else {
            // Continuous across the deadband edge rather than a jump to zero.
            error - DEPTH_DEADBAND * error.signum()
        };
        // Accumulate the deadbanded error into the slow trim, then leak it. The
        // leak is what keeps a start-up transient from becoming a permanent bias:
        // the rate bound keeps it off the clamp, the magnitude bound keeps it off
        // the drift limit, and the leak keeps its DC authority finite.
        self.depth_trim = (self.depth_trim + DEPTH_TRIM_SLEW * depth_error)
            .clamp(-DEPTH_TRIM_MAX, DEPTH_TRIM_MAX)
            * (1.0 - DEPTH_TRIM_DECAY);
        let control = estimate * (1.0 + DEPTH_GAIN * depth_error + self.depth_trim);
        let clamped = control.clamp(1.0 - drift_limit, 1.0 + drift_limit);
        if clamped != control {
            self.stats.ratio_clamped += 1;
        }
        // Slowly adjusted: a first-order lag toward the estimate, so one noisy
        // measurement cannot step the ratio and modulate the pitch.
        self.ratio += (clamped - self.ratio) * RATIO_SLEW;
        self.stats.ratio = self.ratio;
    }

    /// Fold one device block into the low-passed fill level the depth term
    /// reads. Seeded from the queue on the first block after priming.
    fn smooth_depth(&mut self) {
        let depth = self.queue.len() as f64;
        self.depth_lp = if self.depth_lp.is_nan() {
            depth
        } else {
            self.depth_lp + (depth - self.depth_lp) / DEPTH_SMOOTH_BLOCKS
        };
    }

    /// The window's p50/p95/p99, refreshed on every arrival. The window is 600
    /// packets, so the sort is trivial next to the decode that produced the
    /// packet, and it keeps the published stats a plain `Copy` value rather than
    /// a handle into a buffer that changes underneath the reader.
    fn recompute_jitter_percentiles(&mut self) {
        if self.jitter_win.is_empty() {
            self.stats.jitter_p50_ms = 0.0;
            self.stats.jitter_p95_ms = 0.0;
            self.stats.jitter_p99_ms = 0.0;
            return;
        }
        let mut sorted: Vec<f64> = self.jitter_win.iter().copied().collect();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let pick = |p: f64| -> f64 {
            let rank = ((sorted.len() as f64) * p).ceil() as usize;
            sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
        };
        self.stats.jitter_p50_ms = pick(0.50);
        self.stats.jitter_p95_ms = pick(0.95);
        self.stats.jitter_p99_ms = pick(0.99);
    }

    /// Drop the queue to the adaptive target, cross-fading the join. Returns the
    /// frames dropped.
    ///
    /// This is the only way depth is reduced deliberately. It is never
    /// concealment: playing synthetic samples to cover a queue that is too deep
    /// would add more delay, which is the fault being repaired.
    pub fn resync(&mut self) -> usize {
        let target = self.target_frames();
        if self.queue.len() <= target {
            return 0;
        }
        let drop = self.queue.len() - target;
        self.queue.drain(..drop);
        self.stats.forced_skip_frames += drop as u64;
        self.stats.resyncs += 1;
        self.fade_gain = 0.0;
        drop
    }

    /// Play one device buffer: up to `out.len()` frames, honest about shortfall.
    ///
    /// Until the queue has reached [`target_frames`] the buffer is *priming*:
    /// play-out is delayed — filled with the decaying tail of the last sample,
    /// which is true silence at a stream's start — so the margin builds without
    /// counting an underrun. After that, play-out is continuous
    /// and the depth hovers around the target because the drift ratio keeps
    /// arrivals matching the device; a buffer that cannot be filled is an
    /// underrun and is counted. Frames are dropped and counted only past the
    /// hard cap, through [`resync`](Self::resync).
    pub fn play(&mut self, out: &mut [f32]) -> Played {
        if !self.primed {
            // Start-up is deterministic: hold exactly the configured floor, not
            // a target the start-up burst has inflated. The sender (or the SFU's
            // backfill ring) can release a second of already-old audio the
            // moment the subscription opens; treating that as jitter would prime
            // to a needless depth, and feeding it to the drift estimator would
            // pin the ratio. So the floor is the config's, the excess backlog is
            // dropped as *stale* (it is audio that arrived seconds late, not a
            // drift fault), and the drift and jitter estimates restart from the
            // first steady-state arrivals.
            let want = self.cfg.min_target_frames + out.len();
            if self.queue.len() > want {
                let drop = self.queue.len() - want;
                self.queue.drain(..drop);
                self.stats.stale_frames += drop as u64;
            }
            if self.queue.len() < want {
                // Priming silence — but not a step to it. The queue may be empty
                // because the stream is seconds from starting (last_out is zero
                // and this is a true zero) or because a talkspurt just ended, in
                // which case the previous sample must decay into the silence
                // rather than cut. The mixer cannot tell this silence from a
                // shortfall, so the device boundary would never see the hole and
                // never conceal it.
                decay_tail(out, self.last_out, self.last_slope);
                if let Some(&last) = out.last() {
                    self.last_slope = if out.len() >= 2 {
                        last - out[out.len() - 2]
                    } else {
                        self.last_slope
                    };
                    self.last_out = last;
                }
                let p = Played {
                    concealed_frames: out.len(),
                    priming: true,
                    ..Played::default()
                };
                self.stats.concealed_frames += p.concealed_frames as u64;
                return p;
            }
            self.primed = true;
            self.fade_gain = 0.0;
            self.anchor = None;
            self.min_delay = None;
            self.last_arrival = None;
            self.jitter_frames = 0.0;
            self.jitter_win.clear();
            self.depth_lp = f64::NAN;
            self.depth_trim = 0.0;
        }

        let take = self.queue.len().min(out.len());
        let mut p = Played::default();
        for dst in out.iter_mut().take(take) {
            *dst = self.queue.pop_front().unwrap_or(0.0);
        }
        p.real_frames = take;
        if take < out.len() {
            p.concealed_frames = out.len() - take;
            // The device asked for a buffer and the queue could not supply it:
            // the producer is behind the consumer. One episode counts once; a
            // silence between talkspurts is minutes of empty blocks and would
            // otherwise look like minutes of faults.
            if !self.starved {
                p.underrun = true;
                self.stats.underruns += 1;
                self.stats.concealed_frames += p.concealed_frames as u64;
                self.starved = true;
            }
        } else {
            self.starved = false;
        }

        // Fade in after a start, a resync or a talkspurt. The first sample after
        // a discontinuity is a step, and a step is the click the operator heard.
        // The blend starts from the *last emitted sample*, not from zero: a join
        // that begins on sound (a resync mid-stream) would step down to silence
        // if it ramped from zero. A pass-through config has no fade at all, so
        // gain is already 1.0.
        if self.cfg.fade_frames > 0 && self.fade_gain < 1.0 {
            let step = 1.0 / self.cfg.fade_frames as f32;
            for sample in out.iter_mut().take(take) {
                *sample = self.last_out + (*sample - self.last_out) * self.fade_gain;
                self.fade_gain = (self.fade_gain + step).min(1.0);
            }
        }

        // Fill the hole *after* the fade, from the sample that will actually be
        // played last. A zero fill here is a step from speech to silence in one
        // sample, and it never reaches the device boundary's concealment: the
        // mixer sees a full buffer of zeros and cannot tell them from audio.
        // Continue that last sample and its slope with a decaying tail instead,
        // exactly as [`crate::conceal::BoundaryConceal`] does one stage below —
        // from the *post-fade* value, because the fade has just moved it.
        if take < out.len() {
            let (base, slope) = match take {
                0 => (self.last_out, self.last_slope),
                1 => (out[0], self.last_slope),
                _ => (out[take - 1], out[take - 1] - out[take - 2]),
            };
            decay_tail(&mut out[take..], base, slope);
        }
        // One device block has been consumed; fold what is left into the
        // low-passed fill level the drift controller reads, and remember the
        // last sample and step so the next fade or hole starts from where this
        // one ended.
        if let Some(&last) = out.last() {
            self.last_slope = if out.len() >= 2 {
                last - out[out.len() - 2]
            } else {
                self.last_slope
            };
            self.last_out = last;
        }
        self.smooth_depth();
        p
    }

    /// Append `samples` into the queue at the current ratio, carrying phase.
    ///
    /// At ratio 1.0 this is a straight copy and the queue gets exactly
    /// `samples.len()` frames. Off 1.0 it goes through the shared phase-carrying
    /// resampler ([`crate::resample`]) so a packet boundary is not a click; the
    /// drift ratio is the inverse of that resampler's own convention.
    fn resample_in(&mut self, samples: &[f32]) {
        if (self.ratio - 1.0).abs() < 1e-12 {
            self.queue.extend(samples.iter().copied());
            return;
        }
        self.resampler
            .push(samples, 1.0 / self.ratio, 1, &mut self.queue);
    }
}

/// One stream's RTCP sender-report reference: the wall-clock instant an RTP
/// timestamp names.
#[derive(Clone, Copy, Debug)]
struct SenderRef {
    /// Play-out instant in the estimate's own monotonic scale.
    ntp: Duration,
    /// The RTP timestamp valid at that instant, as reported. Thirty-two bits
    /// long, so it wraps: after 2^32 ticks — 24.85 h at the audio rate,
    /// 13.25 h at the video rate, both inside a 30-hour meeting.
    rtp: u32,
    /// `rtp` extended past that wrap into a monotonic i64 tick count.
    /// `base` extrapolates with this, not the raw u32, so a report
    /// pair straddling the wrap yields the same base instead of a base
    /// jumped by a whole wrap period.
    extended_rtp: i64,
    rate: u32,
}

impl SenderRef {
    /// The first report seen for a stream: its raw timestamp is (so far) the
    /// whole of its extended one.
    fn first(ntp: Duration, rtp: u32, rate: u32) -> Self {
        Self {
            ntp,
            rtp,
            extended_rtp: rtp as i64,
            rate,
        }
    }

    /// The report after `self`, for the same stream: extend the previous
    /// tick count by the signed wrapping step to the new raw timestamp.
    ///
    /// The step is `(rtp as i64).wrapping_sub(previous as i64)` reinterpreted
    /// in 32 bits (`as i32`, then widened): the low 32 bits are the u32
    /// wrapping difference, and reading them as signed turns a step across
    /// `u32::MAX -> 0` into the small positive step it is, where the naive
    /// difference of the raw values is a jump of -2^32. Sender reports
    /// arrive seconds apart — far inside half a wrap — so the signed step
    /// is unambiguous.
    fn following(&self, ntp: Duration, rtp: u32) -> Self {
        let step = (rtp as i64).wrapping_sub(self.rtp as i64) as i32 as i64;
        Self {
            ntp,
            rtp,
            extended_rtp: self.extended_rtp.wrapping_add(step),
            rate: self.rate,
        }
    }

    /// The instant RTP timestamp zero would have been sent, on the NTP scale.
    fn base(&self) -> f64 {
        self.ntp.as_secs_f64() - self.extended_rtp as f64 / f64::from(self.rate)
    }
}

/// The lip-sync skew between an audio and a video stream, from their RTCP sender
/// reports. Positive means audio is *later* than video ("sound after the lips").
#[derive(Clone, Debug, Default)]
pub struct LipSync {
    audio: Option<SenderRef>,
    video: Option<SenderRef>,
    skew_ms: Option<f64>,
}

impl LipSync {
    /// Fold in an audio sender report: the instant `ntp` names RTP `rtp`.
    pub fn audio_report(&mut self, ntp: Duration, rtp: u32) {
        let next = match self.audio {
            Some(prev) => prev.following(ntp, rtp),
            None => SenderRef::first(ntp, rtp, RATE),
        };
        self.audio = Some(next);
        self.recompute();
    }

    /// Fold in a video sender report: the instant `ntp` names RTP `rtp`.
    pub fn video_report(&mut self, ntp: Duration, rtp: u32) {
        let next = match self.video {
            Some(prev) => prev.following(ntp, rtp),
            None => SenderRef::first(ntp, rtp, 90_000),
        };
        self.video = Some(next);
        self.recompute();
    }

    fn recompute(&mut self) {
        if let (Some(a), Some(v)) = (self.audio, self.video) {
            self.skew_ms = Some((a.base() - v.base()) * 1000.0);
        }
    }

    /// The current skew in milliseconds, `None` until both streams reported.
    pub fn skew_ms(&self) -> Option<f64> {
        self.skew_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny deterministic PRNG (SplitMix64), so a three-hour simulation is
    /// reproducible byte for byte without pulling in `rand`.
    struct Rng(u64);
    impl Rng {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        /// Uniform in [0, 1).
        fn unit(&mut self) -> f64 {
            (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    #[test]
    fn a_quiet_stream_plays_what_it_was_given() {
        let mut b = JitterBuffer::new(JitterConfig::passthrough());
        b.push(0, 0, Duration::from_millis(20), &vec![0.5f32; 960]);
        let mut out = vec![0.0f32; 960];
        let p = b.play(&mut out);
        assert_eq!(p.real_frames, 960);
        assert_eq!(p.concealed_frames, 0);
        assert!(!p.underrun);
        assert!(out.iter().all(|&s| (s - 0.5).abs() < 1e-6));
    }

    #[test]
    fn a_true_underrun_is_counted_once_not_per_frame() {
        let mut b = JitterBuffer::new(JitterConfig::passthrough());
        b.push(0, 0, Duration::ZERO, &vec![0.0f32; 960]);
        let mut out = vec![0.0f32; 960];
        b.play(&mut out); // primes
        let p = b.play(&mut out); // now empty
        assert!(p.underrun, "an empty queue is an underrun");
        assert_eq!(b.stats().underruns, 1);
        assert_eq!(p.concealed_frames, 960);
    }

    #[test]
    fn a_sequence_gap_becomes_concealment_not_a_stall() {
        // Packet 2 never arrived. Packet 3's push must fill 2's slot, so a
        // four-packet play-out is still fully supplied from the three that came.
        let mut b = JitterBuffer::new(JitterConfig::passthrough());
        b.push(0, 0, Duration::ZERO, &vec![0.5f32; 960]);
        b.push(1, 960, Duration::from_millis(20), &vec![0.5f32; 960]);
        b.push(3, 2_880, Duration::from_millis(60), &vec![0.5f32; 960]);
        assert_eq!(b.stats().lost_packets, 1);
        assert_eq!(b.depth(), 4 * 960, "the lost slot was concealed");
        let mut out = vec![0.0f32; 960 * 4];
        let p = b.play(&mut out);
        assert_eq!(p.concealed_frames, 0);
        assert!(!p.underrun);
        // The concealed packet is silence, its neighbours are the tone.
        assert!(out[1920..2880].iter().all(|&s| s == 0.0));
        assert!((out[0] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn a_long_loss_is_not_concealed_past_sixty_milliseconds() {
        // A gap of 20 packets is 400 ms of nothing. Concealment that long is a
        // buzz; the queue gets three frames and the timeline skips the rest.
        let mut b = JitterBuffer::new(JitterConfig::passthrough());
        b.push(0, 0, Duration::ZERO, &vec![0.5f32; 960]);
        b.push(21, 21 * 960, Duration::from_millis(420), &vec![0.5f32; 960]);
        assert_eq!(
            b.depth(),
            5 * 960,
            "one packet before the gap, three concealed, one after"
        );
    }

    #[test]
    fn a_duplicate_or_older_packet_is_dropped_and_counted() {
        let mut b = JitterBuffer::new(JitterConfig::lan());
        b.push(10, 10 * 960, Duration::ZERO, &vec![0.5f32; 960]);
        let after_first = b.depth();
        // The same sequence again, and one from before it: neither may add a
        // frame. Before this rule each duplicate bought 20 ms of permanent delay.
        b.push(10, 10 * 960, Duration::from_millis(20), &vec![0.5f32; 960]);
        b.push(9, 9 * 960, Duration::from_millis(25), &vec![0.5f32; 960]);
        assert_eq!(b.depth(), after_first);
        assert_eq!(b.stats().duplicates, 2);
    }

    #[test]
    fn a_timestamp_jump_starts_a_new_talkspurt_instead_of_concealing_the_silence() {
        // Ten packets of speech, then ten seconds of silence (no packets), then
        // speech again with the sender's timestamp ten seconds on. The silence
        // must not become 500 concealment frames queued in front of the speech.
        let mut b = JitterBuffer::new(JitterConfig::lan());
        let packet = vec![0.5f32; 960];
        for i in 0..10u64 {
            b.push(i, i * 960, Duration::from_millis(i * 20), &packet);
        }
        let mut out = vec![0.0f32; 960];
        b.play(&mut out); // primes and starts playing
        b.discontinuity();
        assert_eq!(b.depth(), 0, "pre-silence residue was dropped");
        assert_eq!(b.stats().talkspurts, 1);

        b.push(10, 480_000, Duration::from_secs(10), &packet);
        b.play(&mut out);
        // Priming holds one packet, and nothing was synthesised for the silence.
        assert!(b.stats().concealed_frames <= 2 * 960);
        assert_eq!(b.stats().lost_packets, 0);
    }

    #[test]
    fn the_target_depth_rises_with_observed_jitter() {
        let mut b = JitterBuffer::new(JitterConfig {
            min_target_frames: 0,
            ..JitterConfig::lan()
        });
        assert_eq!(b.target_frames(), 0);
        // Alternating early/late arrivals widen the jitter estimate. Two and a
        // half media seconds are needed before the drift estimate is trusted,
        // which is also when a 2x arrival rate must be reported as clamped.
        let mut t = Duration::from_millis(20);
        for i in 0..120u64 {
            let extra = if i % 2 == 0 { 15 } else { 0 };
            t += Duration::from_millis(20 + extra);
            b.push(i, i * 960, t, &vec![0.0f32; 960]);
        }
        assert!(
            b.target_frames() > 0,
            "jitter did not raise the target: {}",
            b.target_frames()
        );
    }

    #[test]
    fn the_arrival_trend_separates_queueing_from_the_sender_clock() {
        // Media advances 20 ms per packet, but arrivals are 40 ms apart: a queue
        // upstream is doubling the delay. The trend must grow, and the drift
        // controller, unable to follow 2x within its clamp, must say it clamped
        // rather than silently stretching the audio by 100 %. The buffer is
        // played each packet so the ratio controller is running (it starts only
        // once play-out has primed).
        let mut b = JitterBuffer::new(JitterConfig::lan());
        let mut out = vec![0.0f32; 960];
        // Two media seconds are the minimum window the drift estimate trusts;
        // 120 packets at 20 ms is 2.4 s, so the clamp is reachable.
        for i in 0..120u64 {
            b.push(
                i,
                i * 960,
                Duration::from_millis(i * 40),
                &vec![0.1f32; 960],
            );
            b.play(&mut out);
        }
        let s = b.stats();
        assert!(
            s.arrival_delay_ms > 100.0,
            "trend was {}",
            s.arrival_delay_ms
        );
        assert!(s.peak_arrival_delay_ms >= s.arrival_delay_ms);
        assert!(s.ratio_clamped > 0, "the clamp was not reported");
        assert!(s.ratio <= 1.001 + 1e-12);
    }

    #[test]
    fn the_ratio_tracks_the_producers_clock() {
        // The feed-forward estimate: a producer whose crystal runs fast stamps
        // 20 ms of media on each packet but emits packets sooner than 20 ms of
        // our clock apart, so the play-out ratio settles below 1.0 (compress); a
        // slow producer is the mirror image.
        //
        // The *mean* ratio is what tracks the clock. The instantaneous ratio also
        // carries the bounded depth trim, which oscillates around the clock ratio
        // at this loop's slow mode (the depth has no jitter here to hold it, so
        // the trim's own limit cycle is the only motion), so a single-instant
        // sample a few hundred ppm off is the trim, not a feed-forward error. Ten
        // minutes is enough for the window to hold the mean answer to a few tens
        // of ppm.
        for (factor, want_below) in [(1.0 + 200e-6f64, true), (1.0 - 200e-6, false)] {
            let mut b = JitterBuffer::new(JitterConfig::lan());
            let mut sender = 0.0f64;
            let mut next_send = 0.0f64;
            let mut seq = 0u64;
            let mut out = vec![0.0f32; 960];
            let mut ratio_sum = 0.0f64;
            let mut ratio_n = 0u64;
            for tick in 0..30_000 {
                sender += 0.02 * factor; // the producer's clock, running at `factor`
                while next_send <= sender {
                    // A packet stamped `next_send` on the producer's clock lands
                    // on ours at `next_send / factor`.
                    b.push(
                        seq,
                        (next_send * 48_000.0) as u64,
                        Duration::from_secs_f64(next_send / factor),
                        &vec![0.1f32; 960],
                    );
                    seq += 1;
                    next_send += 0.02;
                }
                b.play(&mut out);
                // The steady mean excludes the first minute's warm-up.
                if tick > 3_000 {
                    ratio_sum += b.stats().ratio;
                    ratio_n += 1;
                }
            }
            let r = ratio_sum / ratio_n as f64;
            assert!(
                if want_below { r < 1.0 } else { r > 1.0 },
                "factor {factor}: mean ratio {r} on the wrong side of 1.0"
            );
            let want = 1.0 / factor;
            assert!(
                (r - want).abs() < 100e-6,
                "factor {factor}: mean ratio {r}, want {want}"
            );
        }
    }

    #[test]
    fn a_flood_after_playback_started_resyncs_to_the_target_rather_than_growing() {
        let mut b = JitterBuffer::new(JitterConfig::lan());
        let mut out = vec![0.0f32; 960];
        // Prime first: before play-out starts an over-deep queue is start-up
        // backfill and is trimmed as stale (see `play`), so the drift resync this
        // test is about is the post-prime behaviour.
        for i in 0..8u64 {
            b.push(
                i,
                i * 960,
                Duration::from_millis(i * 20),
                &vec![0.0f32; 960],
            );
            b.play(&mut out);
        }
        assert!(b.depth() > 0, "the buffer is primed and playing");
        b.push(
            8,
            8 * 960,
            Duration::from_millis(160),
            &vec![0.0f32; 48_000 * 10],
        );
        assert!(b.depth() <= b.cfg.max_depth_frames);
        assert!(b.stats().forced_skip_frames > 0);
        assert!(b.stats().resyncs >= 1);
        assert!(b.depth() <= b.target_frames().max(1));
    }

    /// The operator's measurement, reproduced in virtual time: with the device
    /// buffer shrunk to 40 ms the device pulls in bursts, the fill level
    /// sawtooths, and a proportional term on the raw depth pinned the ratio at
    /// its ±1000 ppm clamp in 79 % of blocks. With the depth low-passed and
    /// deadbanded, the clamped fraction in steady state must be under 1 %, and
    /// the ratio must still converge on the producer's clock.
    #[test]
    fn a_bursty_device_pull_does_not_pin_the_ratio() {
        for factor in [1.0 + 200e-6, 1.0 - 200e-6] {
            let mut b = JitterBuffer::new(JitterConfig::lan());
            let mut rng = Rng(0x00A1_1CE0_BEEF_0001);
            let mut out = vec![0.0f32; 960];
            let packet = vec![0.1f32; 960];
            let mut sender = 0.0f64;
            let mut next_send = 0.0f64;
            let mut seq = 0u64;
            let mut arrivals: Vec<(f64, u64, u64)> = Vec::new();
            // Warm-up excluded, then the clamped fraction over the rest of a
            // five-minute run. The first minute is the warm-up: the drift
            // estimate is anchored on the first post-prime packet, and an
            // arrival's ±20 ms jitter is 600 ppm of a 30 s window but only
            // 70 ppm of a 5 min one, so a shorter exclusion would measure the
            // window's own start rather than the steady state.
            let mut clamped_late = 0u64;
            let mut pushes_late = 0u64;

            for tick in 0..(5 * 60 * 50) {
                let now = tick as f64 * 0.02;
                sender += 0.02 * factor;
                while next_send <= sender {
                    arrivals.push((
                        next_send / factor + rng.unit() * 0.02,
                        seq,
                        (next_send * 48_000.0) as u64,
                    ));
                    seq += 1;
                    next_send += 0.02;
                }
                arrivals.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
                let due = arrivals.partition_point(|(t, _, _)| *t <= now);
                for (t, s, rtp) in arrivals.drain(..due) {
                    let before = b.stats().ratio_clamped;
                    b.push(s, rtp, Duration::from_secs_f64(t.max(0.0)), &packet);
                    if now > 60.0 {
                        clamped_late += b.stats().ratio_clamped - before;
                        pushes_late += 1;
                    }
                }
                // A bursty device pull: zero, one or two 20 ms blocks per tick,
                // averaging one so the buffer neither drains nor grows. This is
                // what a 10 ms callback against a 20 ms block, and a pacer that
                // sometimes catches up, look like to the jitter buffer.
                let pull = match rng.next_u64() % 4 {
                    0 => 0,
                    1 => 2,
                    _ => 1,
                };
                for _ in 0..pull {
                    b.play(&mut out);
                }
            }

            assert!(
                pushes_late > 1_000,
                "too few blocks to judge: {pushes_late}"
            );
            let clamped_pct = clamped_late as f64 * 100.0 / pushes_late as f64;
            assert!(
                clamped_pct < 1.0,
                "factor {factor}: {clamped_pct:.2}% of blocks clamped (want < 1%)"
            );
            // And the controller is still doing its job: the ratio has converged
            // on the producer's clock, so this is a controller that works, not
            // one that went silent.
            let want = 1.0 / factor;
            assert!(
                (b.stats().ratio - want).abs() < 400e-6,
                "factor {factor}: ratio {} want ~{want}",
                b.stats().ratio
            );
        }
    }

    /// The largest sample-to-sample jump in the play-out over `plays` device
    /// blocks, across block boundaries, with one packet fed before each block so
    /// the queue never runs dry. (A true underrun's step down to concealment
    /// silence is not a join and is not what this measures.) Priming blocks are
    /// skipped, and `prev` is seeded from the last sample the buffer emitted, so
    /// a block that joins *onto* sound (a resync) is measured against what
    /// preceded it, not against zero.
    fn join_step(
        b: &mut JitterBuffer,
        out: &mut [f32],
        dc: &[f32],
        plays: usize,
        seq: &mut u64,
    ) -> f32 {
        let mut prev = b.last_out;
        let mut max = 0.0f32;
        for _ in 0..plays {
            b.push(*seq, *seq * 960, Duration::from_millis(*seq * 20), dc);
            *seq += 1;
            // Every emitted block is measured, priming included: since the
            // jitter buffer conceals a hole with a decaying tail rather than
            // zeros, a priming block after a talkspurt carries audio too.
            let _ = b.play(out);
            for &s in out.iter() {
                max = max.max((s - prev).abs());
                prev = s;
            }
        }
        max
    }

    /// The click test the operator asked for: the largest sample-to-sample jump
    /// in the play-out — across stream start, a resync and a talkspurt — stays
    /// under the threshold. The fade is what holds it there: without it, a join
    /// steps the whole amplitude in one sample. (The device callback's start-up
    /// ramp is the same shape, `device::FADE_FRAMES`; it needs a real device and
    /// is checked by ear in the listening checklist.)
    #[test]
    fn a_join_never_steps_the_play_out_beyond_the_click_threshold() {
        // Speech is a fraction of full scale; a click is a whole step of it in
        // one sample. 5 % is far above the 0.5/240 fade ramp and far below the
        // 0.5 step — the test fails without the fade, by an order of magnitude.
        const LEVEL: f32 = 0.5;
        const MAX_STEP: f32 = 0.05;
        let dc = vec![LEVEL; 960];
        let mut out = vec![0.0f32; 960];

        // Stream start: the priming silence joins the first real block.
        let mut b = JitterBuffer::new(JitterConfig::lan());
        let mut seq = 0u64;
        let s0 = join_step(&mut b, &mut out, &dc, 12, &mut seq);
        assert!(s0 <= MAX_STEP, "stream start stepped: {s0}");

        // Resync: a flood forces the queue past its cap mid-play, dropping it to
        // the target. The join onto the already-playing audio must not step.
        let mut b = JitterBuffer::new(JitterConfig::lan());
        let mut seq = 0u64;
        let _ = join_step(&mut b, &mut out, &dc, 5, &mut seq);
        b.push(
            seq,
            seq * 960,
            Duration::from_millis(seq * 20 + 500),
            &vec![LEVEL; 48_000],
        );
        seq += 1;
        let s1 = join_step(&mut b, &mut out, &dc, 6, &mut seq);
        assert!(s1 <= MAX_STEP, "resync stepped: {s1}");

        // Talkspurt: the sender's timestamp jumps across a silence.
        let mut b = JitterBuffer::new(JitterConfig::lan());
        let mut seq = 0u64;
        let _ = join_step(&mut b, &mut out, &dc, 5, &mut seq);
        b.discontinuity();
        let s2 = join_step(&mut b, &mut out, &dc, 12, &mut seq);
        assert!(s2 <= MAX_STEP, "talkspurt stepped: {s2}");
    }

    /// Start-up is deterministic: a burst of already-old audio at subscription
    /// time primes to the configured floor and is counted as stale, not as the
    /// drift resync and thousands of forced skips the operator saw in minute 1.
    #[test]
    fn a_startup_backfill_primes_to_the_floor_without_a_forced_skip() {
        let mut b = JitterBuffer::new(JitterConfig::lan());
        let backfill = vec![0.25f32; 960];
        for i in 0..50u64 {
            b.push(i, i * 960, Duration::from_millis(5), &backfill);
        }
        let mut out = vec![0.0f32; 960];
        b.play(&mut out);
        assert_eq!(
            b.stats().forced_skip_frames,
            0,
            "start-up is not a drift resync"
        );
        assert_eq!(b.stats().resyncs, 0);
        assert!(
            b.stats().stale_frames > 0,
            "the already-old backlog is counted as stale"
        );
        assert!(b.depth() <= b.cfg.min_target_frames + out.len());
    }

    #[test]
    fn a_sender_report_pair_yields_the_skew_between_the_streams() {
        let mut s = LipSync::default();
        assert_eq!(s.skew_ms(), None, "one report is not a skew");
        // Audio and video agree on the instant RTP zero left the sender.
        s.audio_report(Duration::from_secs(100), 48_000);
        s.video_report(Duration::from_secs(100), 90_000);
        assert!(s.skew_ms().unwrap().abs() < 1e-6);
        // Now the audio's base is 40 ms later than the video's: sound lags lips.
        s.audio_report(Duration::from_secs(100), 48_000 - 1_920); // 40 ms less
        let skew = s.skew_ms().unwrap();
        assert!((skew - 40.0).abs() < 0.1, "skew was {skew}");
    }

    #[test]
    fn sender_reports_crossing_the_u32_rtp_wrap_extend_monotonically() {
        // 2^32 ticks is 24.85 h at the audio rate (13.25 h at video) — inside
        // a 30-hour meeting. A report 20 ms before the wrap (`u32::MAX - 959`
        // is 960 ticks short of zero) followed 40 ms later by the wrapped
        // timestamp 960 must extend forwards by 1920 ticks, not jump back
        // by ~2^32, and the extrapolated base must not move.
        let near_wrap = u32::MAX - 959;
        let first = SenderRef::first(Duration::from_secs(100), near_wrap, RATE);
        let crossed = first.following(Duration::from_millis(100_040), 960);
        assert_eq!(crossed.extended_rtp - first.extended_rtp, 1_920);
        assert!(
            crossed.extended_rtp > first.extended_rtp,
            "the extension went backwards across the wrap"
        );
        assert!(
            (crossed.base() - first.base()).abs() < 1e-6,
            "the base jumped across the wrap: {} -> {}",
            first.base(),
            crossed.base()
        );

        // The public path agrees: the audio report crossing the wrap leaves
        // the measured skew where it was, instead of shifting it by a wrap
        // period (24.85 h in milliseconds).
        let mut s = LipSync::default();
        s.audio_report(Duration::from_secs(100), near_wrap);
        s.video_report(Duration::from_secs(100), 90_000);
        let before = s.skew_ms().unwrap();
        s.audio_report(Duration::from_millis(100_040), 960);
        let after = s.skew_ms().unwrap();
        assert!(
            (after - before).abs() < 1e-3,
            "the skew jumped across the wrap: {before} -> {after} ms"
        );
    }

    /// The acceptance test the operator asked for: a simulated three hours with
    /// ±200 ppm drift, random jitter and loss, run on a *virtual* clock — no
    /// sleeping, so it costs milliseconds rather than hours.
    ///
    /// The bounds are written here, in the test, and asserted:
    /// underruns + forced skips ≤ 2 per participant-hour after the first minute;
    /// the peak depth inside the mixer's bound; no unbounded growth.
    #[test]
    fn three_hours_with_drift_and_loss_stay_inside_the_bounds() {
        const HOURS: f64 = 3.0;
        const PPM: f64 = 200.0;
        const JITTER_MS: f64 = 30.0;
        const LOSS: f64 = 0.01;
        const TICK_MS: f64 = 20.0;
        const WARMUP_S: f64 = 60.0;

        let cfg = JitterConfig::lan();
        let mut rng = Rng(0x5EED_1234_ABCD_0001);

        for sign in [-1.0f64, 1.0] {
            let mut b = JitterBuffer::new(cfg);
            let factor = 1.0 + sign * PPM * 1e-6;

            let expected_interval = TICK_MS / 1000.0; // seconds
            let ticks = (HOURS * 3600.0 / expected_interval) as u64;
            let mut sender_time = 0.0f64; // producer clock, drifts
            let mut next_send = 0.0f64;
            let mut seq = 0u64;
            let mut arrivals: Vec<(f64, u64, u64)> = Vec::new();
            let packet = vec![0.25f32; cfg.packet_frames];
            let mut out = vec![0.0f32; cfg.packet_frames];
            let mut deep_peak = 0usize;
            let mut late_underruns = 0u64;
            let mut late_skips = 0u64;
            // The depacketiser in front of the buffer releases packets in
            // sequence order and stamps each with the instant the *batch* was
            // complete, so arrival times are monotonic in sequence. Reordering
            // inside the network is bounded by that hold; the pipeline-level
            // test covers the reorder window itself.
            let mut last_push = 0.0f64;

            for tick in 0..ticks {
                let device_now = tick as f64 * expected_interval;
                // The producer runs on its own clock: after `expected_interval`
                // of the consumer's time it emits `factor` packets.
                sender_time += expected_interval * factor;
                while next_send <= sender_time {
                    let s = seq;
                    seq += 1;
                    // Jitter and loss on the arrival. A packet stamped
                    // `next_send` on the producer's clock reaches ours at
                    // `next_send / factor`.
                    if rng.unit() >= LOSS {
                        let jitter = rng.unit() * JITTER_MS / 1000.0;
                        arrivals.push((
                            next_send / factor + jitter,
                            s,
                            (next_send * 48_000.0) as u64,
                        ));
                    }
                    next_send += expected_interval;
                }
                // Deliver everything that has arrived by now. Due arrivals are a
                // prefix of the time-sorted vec, so they drain without a second
                // buffer.
                arrivals.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
                let due = arrivals.partition_point(|(t, _, _)| *t <= device_now);
                let mut batch: Vec<(f64, u64, u64)> = arrivals.drain(..due).collect();
                batch.sort_by_key(|(_, s, _)| *s);
                for (t, s, rtp) in batch {
                    let t = t.max(last_push);
                    last_push = t;
                    b.push(s, rtp, Duration::from_secs_f64(t.max(0.0)), &packet);
                }

                let before = b.stats();
                b.play(&mut out);
                let after = b.stats();
                if device_now >= WARMUP_S {
                    deep_peak = deep_peak.max(b.depth());
                    late_underruns += after.underruns - before.underruns;
                    late_skips += after.forced_skip_frames - before.forced_skip_frames;
                }
            }

            // ≤ 2 events per participant-hour after the first minute.
            let bound = (2.0 * HOURS) as u64;
            let late_events = late_underruns + late_skips;
            assert!(
                late_events <= bound,
                "ppm {sign:+.0}: {late_events} underruns+skips > {bound} \
                 (underruns {late_underruns}, skips {late_skips})"
            );
            // The held delay is a latency, and it must stay inside the mixer's
            // own bound so the two stages cannot disagree about what is safe.
            assert!(
                b.target_frames() <= cfg.max_depth_frames,
                "ppm {sign:+.0}: held delay {} over the mixer bound {}",
                b.target_frames(),
                cfg.max_depth_frames
            );
            // No unbounded growth: the depth after warm-up stays inside the
            // mixer's 200 ms bound and does not run away.
            assert!(
                deep_peak <= cfg.max_depth_frames,
                "ppm {sign:+.0}: peak depth {deep_peak} over {}",
                cfg.max_depth_frames
            );
            assert!(
                b.depth() <= cfg.max_depth_frames,
                "ppm {sign:+.0}: final depth {} unbounded",
                b.depth()
            );
        }
    }

    /// The distribution the report publishes: the p50/p95/p99 of the
    /// inter-arrival deviation are monotonic and track injected jitter, so the
    /// acceptance question — is the target below the p95? — is asked of a real
    /// tail and not a number that merely happens to sort correctly.
    #[test]
    fn the_arrival_jitter_distribution_is_monotonic_and_tracks_the_injected_tail() {
        let cfg = JitterConfig::lan();
        let mut b = JitterBuffer::new(cfg);
        let mut rng = Rng(0xD157_0000_0001);
        let packet = vec![0.1f32; cfg.packet_frames];
        // 20 ms of media between packets, a uniform 0..40 ms arrival jitter, and
        // a 100 ms burst every 50th packet — a tail an adaptive target sized
        // from the *mean* would miss.
        let mut t = 0.0f64;
        for seq in 0..600u64 {
            let jitter = rng.unit() * 0.040;
            let burst = if seq % 50 == 0 { 0.100 } else { 0.0 };
            let arrival = (seq as f64) * 0.020 + jitter + burst;
            let arrival = arrival.max(t);
            b.push(seq, seq * 960, Duration::from_secs_f64(arrival), &packet);
            t = arrival;
        }
        let s = b.stats();
        assert!(
            s.jitter_p50_ms <= s.jitter_p95_ms && s.jitter_p95_ms <= s.jitter_p99_ms,
            "the percentiles must be monotonic: p50 {} p95 {} p99 {}",
            s.jitter_p50_ms,
            s.jitter_p95_ms,
            s.jitter_p99_ms
        );
        assert!(
            s.jitter_p50_ms > 0.0 && s.jitter_p50_ms < 40.0,
            "the median deviation is tens of ms, not zero and not seconds: {}",
            s.jitter_p50_ms
        );
        assert!(
            s.jitter_p99_ms >= 60.0,
            "the 100 ms bursts must show in the tail: p99 {}",
            s.jitter_p99_ms
        );
    }

    /// The sweep's alternative policy: with a bursty tail the p95 floor holds
    /// the depth the mean-based target would miss, and it never holds *less*
    /// than the mean-based target on the same stream.
    #[test]
    fn the_p95_floor_holds_the_tail_the_mean_target_would_miss() {
        let base = JitterConfig::lan();
        let mut mean = JitterBuffer::new(base);
        let mut tail = JitterBuffer::new(base.with_p95_floor(2 * 960));
        let mut rng = Rng(0x5055_0000_0001);
        let packet = vec![0.1f32; base.packet_frames];
        let mut t = 0.0f64;
        for seq in 0..600u64 {
            // 0..10 ms of ordinary jitter and a 100 ms burst every 15th packet:
            // ~6.7 % of packets, so the burst is just over the p95 boundary the
            // floor reads.
            let jitter = rng.unit() * 0.010;
            let burst = if seq % 15 == 0 { 0.100 } else { 0.0 };
            let arrival = ((seq as f64) * 0.020 + jitter + burst).max(t);
            mean.push(seq, seq * 960, Duration::from_secs_f64(arrival), &packet);
            tail.push(seq, seq * 960, Duration::from_secs_f64(arrival), &packet);
            t = arrival;
        }
        let p95_frames = mean.stats().jitter_p95_ms / 1000.0 * f64::from(RATE);
        assert!(
            (mean.target_frames() as f64) < p95_frames,
            "the mean-based target {} should sit below the p95 {p95_frames}",
            mean.target_frames()
        );
        assert!(
            tail.target_frames() >= mean.target_frames(),
            "the p95 floor never holds less than the mean target"
        );
        // The floor is the larger of the mean target and p95+margin, capped at
        // the mixer bound, so it covers the p95 whenever the cap allows.
        let want = (p95_frames + 2.0 * 960.0).min(base.max_target_frames as f64) as usize;
        assert!(
            tail.target_frames() >= want,
            "the p95 floor {} should reach {want}",
            tail.target_frames()
        );
    }

    /// One virtual-clock run of the buffer on a bursty 10 ms device pull, with
    /// the packet train and the device pull started at unrelated phases. The
    /// arrival process is the same for every run (one jitter seed is reused);
    /// only the two clock offsets change, which is exactly the uncontrolled
    /// variable the bistable-buffer defect named. Returns the steady-state
    /// underruns+skips after the warm-up and the mean held depth.
    fn phase_run(
        cfg: JitterConfig,
        dev_phase: f64,
        arr_phase: f64,
        seed: u64,
    ) -> (u64, f64, f64, f64, u64) {
        const RUN_S: f64 = 300.0;
        const WARMUP_S: f64 = 60.0;
        const JITTER_MS: f64 = 20.0;
        const DEVICE_MS: f64 = 10.0;
        const PPM: f64 = 200.0;

        let factor = 1.0 + PPM * 1e-6;
        let out_len = (DEVICE_MS / 1000.0 * f64::from(RATE)) as usize;
        let mut out = vec![0.0f32; out_len];
        let packet = vec![0.25f32; cfg.packet_frames];
        let mut jrng = Rng(seed);

        // The packet train, on the producer's clock (running fast by `factor`),
        // with a uniform 0..20 ms arrival jitter. A packet stamped `txt` on the
        // producer's clock lands on ours at `txt / factor`.
        let mut arrivals: Vec<(f64, u64, u64)> = Vec::new();
        let mut txt = 0.0f64;
        let mut seq = 0u64;
        while txt / factor + arr_phase <= RUN_S {
            let jitter = jrng.unit() * JITTER_MS / 1000.0;
            arrivals.push((
                arr_phase + txt / factor + jitter,
                seq,
                (txt * 48_000.0) as u64,
            ));
            seq += 1;
            txt += 0.020;
        }
        arrivals.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());

        let mut b = JitterBuffer::new(cfg);
        let mut idx = 0usize;
        let mut m = 0u64;
        let mut events = 0u64;
        let mut depth_sum = 0.0f64;
        let mut target_sum = 0.0f64;
        let mut ratio_sum = 0.0f64;
        let mut n = 0u64;
        loop {
            let t = dev_phase + m as f64 * (DEVICE_MS / 1000.0);
            if t > RUN_S {
                break;
            }
            while idx < arrivals.len() && arrivals[idx].0 <= t {
                let (at, s, rtp) = arrivals[idx];
                b.push(s, rtp, Duration::from_secs_f64(at.max(0.0)), &packet);
                idx += 1;
            }
            let before = b.stats();
            b.play(&mut out);
            let after = b.stats();
            if t >= WARMUP_S {
                events += (after.underruns - before.underruns)
                    + (after.forced_skip_frames - before.forced_skip_frames);
                depth_sum += b.depth() as f64;
                target_sum += b.target_frames() as f64;
                ratio_sum += b.stats().ratio;
                n += 1;
            }
            if std::env::var("OPENROOM_TRACE").is_ok() && m.is_multiple_of(3000) {
                eprintln!(
                    "t={t:6.1} depth={:5} target={:5} ratio={:.6} lp={:.0} trim={:.2e}",
                    b.depth(),
                    b.target_frames(),
                    b.stats().ratio,
                    b.depth_lp,
                    b.depth_trim
                );
            }
            m += 1;
        }
        (
            events,
            depth_sum / n as f64,
            target_sum / n as f64,
            ratio_sum / n as f64,
            b.stats().ratio_clamped,
        )
    }

    /// The bistable-buffer defect, in virtual time: with identical bursty
    /// arrivals, the packet train and the device pull are started at unrelated
    /// phases (the client controls neither), and the steady-state underrun
    /// count must not depend on that phase. Acceptance: across fifty random
    /// phases the per-run underruns+skips agree within 2x, and the mean held
    /// depth lands near the target rather than at either extreme.
    #[test]
    fn the_held_depth_does_not_depend_on_the_arrival_phase() {
        const PHASES: usize = 50;
        let cfg = JitterConfig::lan();
        let mut rng = Rng(0x0FA5_E123_0000_0001);
        let jitter_seed = rng.next_u64();

        let mut events: Vec<u64> = Vec::with_capacity(PHASES);
        let mut depths: Vec<f64> = Vec::with_capacity(PHASES);
        let mut targets: Vec<f64> = Vec::with_capacity(PHASES);
        let mut ratios: Vec<f64> = Vec::with_capacity(PHASES);
        let mut clamped = 0u64;
        for _ in 0..PHASES {
            let dev_phase = rng.unit() * 0.010;
            let arr_phase = rng.unit() * 0.020;
            let (e, d, tg, r, c) = phase_run(cfg, dev_phase, arr_phase, jitter_seed);
            events.push(e);
            depths.push(d);
            targets.push(tg);
            ratios.push(r);
            clamped = c;
        }

        let mn = *events.iter().min().unwrap();
        let mx = *events.iter().max().unwrap();
        let dmin = depths.iter().cloned().fold(f64::INFINITY, f64::min);
        let dmax = depths.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        // The mean held depth as a fraction of the mean target, worst phase.
        let ratio_of = depths
            .iter()
            .zip(&targets)
            .map(|(d, t)| d / t)
            .fold(f64::INFINITY, f64::min);
        let rmin = ratios.iter().cloned().fold(f64::INFINITY, f64::min);
        let rmax = ratios.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        eprintln!(
            "phase: events {mn}..{mx}  depth {dmin:.0}..{dmax:.0}  target {:.0}  depth/target {ratio_of:.3}  ratio {rmin:.6}..{rmax:.6}  clamped {clamped}",
            targets.iter().sum::<f64>() / PHASES as f64,
        );
        // The acceptance: the worst phase is not more than twice the best. The
        // +1 keeps a zero-event best from demanding a zero worst.
        assert!(
            mx <= 2 * mn + 1,
            "phase-dependent: events {mn}..{mx} over {PHASES} phases (depth {dmin:.0}..{dmax:.0} frames)"
        );
        // And the slow trim does reach the setpoint: the mean held depth is
        // within a fifth of the target in every phase, so the held depth is the
        // target rather than wherever the arrival phase left it.
        assert!(
            ratio_of >= 0.80,
            "the depth does not reach the setpoint: worst phase {ratio_of:.3} of target (depth {dmin:.0}..{dmax:.0}, target {:.0})",
            targets.iter().sum::<f64>() / PHASES as f64,
        );
    }
}
