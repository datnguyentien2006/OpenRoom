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

/// How fast the play-out ratio follows its estimate, per packet. One percent is
/// a time constant of about a second: the ratio is *slowly adjusted* so a single
/// noisy measurement cannot step it and modulate the pitch.
const RATIO_SLEW: f64 = 0.01;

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
        }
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
    /// Frames the queue could not supply and which were concealed as silence.
    /// Non-zero on a hiccup; growing without bound means the clock is wrong.
    pub concealed_frames: usize,
    /// Whether the queue could not fill the device buffer: a true underrun, the
    /// event the acceptance bounds are written on.
    pub underrun: bool,
}

/// Per-stream counters, for the stats panel and the acceptance test.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct JitterStats {
    /// Play-out fell short of a full device buffer (the "underruns" of the bound).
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
    /// The deepest the queue ever got, in frames.
    pub peak_depth_frames: usize,
    /// The play-out ratio currently applied, for a drift readout.
    pub ratio: f64,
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
    /// Smoothed inter-arrival deviation, in frames.
    jitter_frames: f64,
    last_arrival: Option<Duration>,
    /// The first packet's (sequence, arrival), the origin the drift estimate is
    /// measured from.
    anchor: Option<(u64, Duration)>,
    /// The sequence number the next in-order packet should carry.
    next_seq: Option<u64>,
    /// Whether play-out has started, so priming is not counted as an underrun.
    primed: bool,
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
            jitter_frames: 0.0,
            last_arrival: None,
            anchor: None,
            next_seq: None,
            primed: false,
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
        // The floor is one packet of held delay; on top of it, three times the
        // smoothed jitter. Three because the estimate is a mean deviation and it
        // is the tail that starves a play-out — for a uniform arrival jitter the
        // worst single gap is three times the mean — and the ceiling stops a
        // pathological estimate from becoming seconds of latency.
        let from_jitter = self.cfg.min_target_frames as f64 + self.jitter_frames * 3.0;
        (from_jitter as usize).min(self.cfg.max_target_frames)
    }

    /// Feed one decoded packet: its `seq` (RTP sequence, or any counter that
    /// advances by one per packet), the `arrival` instant on the process's
    /// clock, and device-rate mono `samples` (the pipeline decodes Opus mono at
    /// [`RATE`]). Resampling for drift happens here, so the queue is always in
    /// the device's frames; a gap in `seq` becomes a concealment frame.
    pub fn push(&mut self, seq: u64, arrival: Duration, samples: &[f32]) {
        // Clock drift, measured feed-forward: the producer's media timeline —
        // taken from the sequence numbers, which advance for lost packets too —
        // against the device's clock. Their ratio is how fast the producer's
        // crystal runs relative to ours, and its inverse is the play-out ratio
        // that keeps the queue steady. Arrival jitter is noise that averages
        // away as the window grows, so a lane that has just started, or one
        // whose clock matches ours, is left at nominal.
        match self.anchor {
            None => self.anchor = Some((seq, arrival)),
            Some((seq0, arrival0)) => {
                let media_s = (seq.saturating_sub(seq0)) as f64 * self.cfg.packet_frames as f64
                    / f64::from(RATE);
                let dev_s = arrival.saturating_sub(arrival0).as_secs_f64();
                if media_s >= MIN_DRIFT_WINDOW_S && dev_s > 0.0 {
                    let trim = self.cfg.max_drift_ppm * 1e-6;
                    let estimate = (dev_s / media_s).clamp(1.0 - trim, 1.0 + trim);
                    // Slowly adjusted: a first-order lag toward the estimate, so
                    // one noisy measurement cannot step the ratio and modulate
                    // the pitch.
                    self.ratio += (estimate - self.ratio) * RATIO_SLEW;
                    self.stats.ratio = self.ratio;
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
            Some(next) if seq < next => self.stats.late_packets += 1,
            _ => {}
        }
        self.next_seq = Some(self.next_seq.map_or(seq + 1, |n| n.max(seq + 1)));

        self.resample_in(samples);

        let cap = self.cfg.max_depth_frames.min(ABSOLUTE_MAX_DEPTH_FRAMES);
        if self.queue.len() > cap {
            let excess = self.queue.len() - cap;
            self.queue.drain(..excess);
            self.stats.forced_skip_frames += excess as u64;
        }
        self.stats.peak_depth_frames = self.stats.peak_depth_frames.max(self.queue.len());
    }

    /// Enqueue silence for `packets` concealed slots, sized by the current
    /// drift ratio so the concealed time occupies the same span on the queue's
    /// clock as the sender's lost packets did.
    fn conceal(&mut self, packets: usize) {
        let frames = ((packets * self.cfg.packet_frames) as f64 * self.ratio) as usize;
        self.queue.extend(std::iter::repeat_n(0.0f32, frames));
    }

    /// Play one device buffer: up to `out.len()` frames, honest about shortfall.
    ///
    /// Until the queue has reached [`target_frames`] the buffer is *priming*:
    /// play-out is delayed and filled with silence, which builds the jitter
    /// margin without counting an underrun. After that, play-out is continuous
    /// and the depth hovers around the target because the drift ratio keeps
    /// arrivals matching the device; a buffer that cannot be filled is an
    /// underrun and is counted. Frames are dropped and counted only past the
    /// hard cap.
    pub fn play(&mut self, out: &mut [f32]) -> Played {
        let target = self.target_frames();

        if !self.primed {
            if self.queue.len() < target {
                out.fill(0.0);
                let p = Played {
                    concealed_frames: out.len(),
                    ..Played::default()
                };
                self.stats.concealed_frames += p.concealed_frames as u64;
                return p;
            }
            self.primed = true;
        }

        let take = self.queue.len().min(out.len());
        let mut p = Played::default();
        for dst in out.iter_mut().take(take) {
            *dst = self.queue.pop_front().unwrap_or(0.0);
        }
        p.real_frames = take;
        if take < out.len() {
            for dst in out.iter_mut().skip(take) {
                *dst = 0.0;
            }
            p.concealed_frames = out.len() - take;
            self.stats.concealed_frames += p.concealed_frames as u64;
            // The device asked for a buffer and the queue could not supply it:
            // the producer is behind the consumer. This is the event the
            // acceptance bound is written on.
            p.underrun = true;
            self.stats.underruns += 1;
        }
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
    /// The RTP timestamp valid at that instant.
    rtp: u32,
    rate: u32,
}

impl SenderRef {
    /// The instant RTP timestamp zero would have been sent, on the NTP scale.
    fn base(&self) -> f64 {
        self.ntp.as_secs_f64() - f64::from(self.rtp) / f64::from(self.rate)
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
        self.audio = Some(SenderRef {
            ntp,
            rtp,
            rate: RATE,
        });
        self.recompute();
    }

    /// Fold in a video sender report: the instant `ntp` names RTP `rtp`.
    pub fn video_report(&mut self, ntp: Duration, rtp: u32) {
        self.video = Some(SenderRef {
            ntp,
            rtp,
            rate: 90_000,
        });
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
        b.push(0, Duration::from_millis(20), &vec![0.5f32; 960]);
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
        b.push(0, Duration::ZERO, &vec![0.0f32; 960]);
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
        b.push(0, Duration::ZERO, &vec![0.5f32; 960]);
        b.push(1, Duration::from_millis(20), &vec![0.5f32; 960]);
        b.push(3, Duration::from_millis(60), &vec![0.5f32; 960]);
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
    fn the_target_depth_rises_with_observed_jitter() {
        let mut b = JitterBuffer::new(JitterConfig {
            min_target_frames: 0,
            ..JitterConfig::lan()
        });
        assert_eq!(b.target_frames(), 0);
        // Alternating early/late arrivals widen the jitter estimate.
        let mut t = Duration::from_millis(20);
        for i in 0..200u64 {
            let extra = if i % 2 == 0 { 15 } else { 0 };
            t += Duration::from_millis(20 + extra);
            b.push(i, t, &vec![0.0f32; 960]);
        }
        assert!(
            b.target_frames() > 0,
            "jitter did not raise the target: {}",
            b.target_frames()
        );
    }

    #[test]
    fn the_ratio_tracks_the_producers_clock() {
        // The feed-forward estimate: a producer whose crystal runs fast stamps
        // 20 ms of media on each packet but emits packets sooner than 20 ms of
        // our clock apart, so the play-out ratio settles below 1.0 (compress); a
        // slow producer is the mirror image. Two minutes is enough for the window
        // to hold the answer to a few tens of ppm.
        for (factor, want_below) in [(1.0 + 200e-6f64, true), (1.0 - 200e-6, false)] {
            let mut b = JitterBuffer::new(JitterConfig::lan());
            let mut sender = 0.0f64;
            let mut next_send = 0.0f64;
            let mut seq = 0u64;
            let mut out = vec![0.0f32; 960];
            for _ in 0..6_000 {
                sender += 0.02 * factor; // the producer's clock, running at `factor`
                while next_send <= sender {
                    // A packet stamped `next_send` on the producer's clock lands
                    // on ours at `next_send / factor`.
                    b.push(
                        seq,
                        Duration::from_secs_f64(next_send / factor),
                        &vec![0.1f32; 960],
                    );
                    seq += 1;
                    next_send += 0.02;
                }
                b.play(&mut out);
            }
            let r = b.stats().ratio;
            assert!(
                if want_below { r < 1.0 } else { r > 1.0 },
                "factor {factor}: ratio {r} on the wrong side of 1.0"
            );
            let want = 1.0 / factor;
            assert!(
                (r - want).abs() < 200e-6,
                "factor {factor}: ratio {r}, want {want}"
            );
        }
    }

    #[test]
    fn a_flood_is_capped_and_counted_rather_than_growing_without_bound() {
        let mut b = JitterBuffer::new(JitterConfig::lan());
        b.push(0, Duration::ZERO, &vec![0.0f32; 48_000 * 10]);
        assert!(b.depth() <= b.cfg.max_depth_frames);
        assert!(b.stats().forced_skip_frames > 0);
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
            let mut arrivals: Vec<(f64, u64)> = Vec::new();
            let packet = vec![0.25f32; cfg.packet_frames];
            let mut out = vec![0.0f32; cfg.packet_frames];
            let mut deep_peak = 0usize;
            let mut late_underruns = 0u64;
            let mut late_skips = 0u64;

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
                        arrivals.push((next_send / factor + jitter, s));
                    }
                    next_send += expected_interval;
                }
                // Deliver everything that has arrived by now. Due arrivals are a
                // prefix of the time-sorted vec, so they drain without a second
                // buffer.
                arrivals.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
                let due = arrivals.partition_point(|(t, _)| *t <= device_now);
                for (t, s) in arrivals.drain(..due) {
                    b.push(s, Duration::from_secs_f64(t.max(0.0)), &packet);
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
}
