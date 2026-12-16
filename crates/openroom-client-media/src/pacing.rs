//! The audio clock: how many device buffers to produce, and when.
//!
//! The receive loop is driven by the network, not by the speaker: it wakes on a
//! datagram, decodes what arrived, and returns to the socket. The device,
//! meanwhile, consumes one buffer every device period whatever the network did.
//! Producing a buffer per loop pass therefore produces audio at the *packet*
//! rate — several times faster than real time on a call with video — and a sink
//! that accepts without bound turns that into seconds of delay in a minute. That
//! was the M2 defect: five minutes late after ten minutes of speech.
//!
//! [`AudioPacer`] is the clock that was missing. It answers one question —
//! "how many blocks may I hand the device now?" — from two facts:
//!
//! - **Wall time.** Blocks are due at `block_frames / rate` intervals. A loop
//!   that wakes a thousand times a second gets one block every 20 ms, not fifty.
//! - **The device's own backlog.** [`crate::playback::Playback::queued_frames`]
//!   is the honest depth; when the device is behind, nothing more is produced
//!   until it drains. The ring cannot grow past its target because the producer
//!   checks it, not because the ring silently discards at the end.
//!
//! Catching up after a stall is bounded too: at most [`MAX_CATCHUP_BLOCKS`]
//! blocks per call, so a thread that was descheduled for a second returns to a
//! 40 ms backlog rather than a second of it. Beyond that the pacer resyncs
//! (counted) — a jump in the play-out point, never a growing queue.
//!
//! The sink with no clock ([`crate::playback::NullDevice`]) always reports zero
//! queued frames, which is why the wall clock is the primary term and the
//! backlog is only a ceiling. A pacer that trusted `queued_frames` alone would
//! spin on the null sink.

use std::time::{Duration, Instant};

/// The most blocks one call may produce while catching up. Two is one device
/// period of headroom: enough to absorb a late wake-up, not enough to turn a
/// stalled thread into a latency spike.
pub const MAX_CATCHUP_BLOCKS: usize = 2;

/// How the pacer is sized. All three depths are in blocks of `block_frames`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaceConfig {
    /// The device's sample rate: a block's duration is `block_frames / rate`.
    pub rate: u32,
    /// Frames per device block (one device period).
    pub block_frames: usize,
    /// How many blocks to prime the device with at start, so the first callback
    /// does not begin on an empty ring.
    pub prefill_blocks: usize,
    /// The hard ceiling on the device's backlog: past this the pacer produces
    /// nothing. The ring itself is sized larger, so this is the policy that
    /// keeps latency bounded rather than a last-resort discard.
    pub cap_blocks: usize,
}

impl PaceConfig {
    /// The product's 20 ms block, two blocks of prefill (40 ms) and a four-block
    /// cap (80 ms). The cap plus the backend's own period is the device-side
    /// share of the mouth-to-ear budget; the jitter buffer's target is the other
    /// share.
    pub fn audio(rate: u32, block_frames: usize) -> Self {
        Self {
            rate,
            block_frames,
            prefill_blocks: 2,
            cap_blocks: 4,
        }
    }

    pub fn cap_frames(&self) -> usize {
        self.block_frames * self.cap_blocks
    }
}

/// What the pacer has done, for the stats panel and for the tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PaceStats {
    /// Blocks handed to the device.
    pub blocks: u64,
    /// Calls that produced more than one block (a late wake-up, absorbed inside
    /// the cap).
    pub catchups: u64,
    /// Calls that found the deadline further behind than the catch-up bound and
    /// moved it to now instead of producing the backlog: a resync of the audio
    /// clock, not of the stream.
    pub resyncs: u64,
    /// Calls that produced nothing because the device was at its cap. Rising
    /// without end means the device is not draining at the nominal rate.
    pub capped: u64,
}

/// The pacer: a deadline, a backlog ceiling, and the counters above.
pub struct AudioPacer {
    cfg: PaceConfig,
    block: Duration,
    start: Instant,
    /// When the next block is due, in the caller's clock. `None` until the first
    /// call, which prefills.
    next: Option<Instant>,
    stats: PaceStats,
}

impl AudioPacer {
    pub fn new(start: Instant, cfg: PaceConfig) -> Self {
        debug_assert!(cfg.rate > 0, "a pacer needs a rate");
        debug_assert!(cfg.block_frames > 0, "a block has frames");
        debug_assert!(cfg.prefill_blocks <= cfg.cap_blocks, "prefill past the cap");
        let nanos = (cfg.block_frames as u128 * 1_000_000_000) / u128::from(cfg.rate);
        Self {
            cfg,
            block: Duration::from_nanos(nanos as u64),
            start,
            next: None,
            stats: PaceStats::default(),
        }
    }

    pub fn stats(&self) -> PaceStats {
        self.stats
    }

    pub fn block_frames(&self) -> usize {
        self.cfg.block_frames
    }

    pub fn block_duration(&self) -> Duration {
        self.block
    }

    /// Move the backlog ceiling, in blocks. Measurement only: the product uses
    /// [`PaceConfig::audio`]'s four blocks (80 ms), and the ring-depth experiment
    /// drives 60 and 100 ms through this. The prefill must fit, or the first call
    /// would starve the device it is trying to prime.
    pub fn set_cap_blocks(&mut self, blocks: usize) {
        assert!(
            blocks >= self.cfg.prefill_blocks,
            "a cap below the prefill starves the device"
        );
        self.cfg.cap_blocks = blocks;
    }

    /// How many blocks may be produced now: `0` while the device is ahead of the
    /// deadline or at its cap, `1` in the steady state, and at most
    /// [`MAX_CATCHUP_BLOCKS`] after a late wake-up.
    ///
    /// `queued_frames` is the device's own backlog, in frames. `now` is passed in
    /// rather than read here so a virtual-time test can drive hours in
    /// milliseconds — the same rule the jitter buffer follows.
    pub fn due(&mut self, now: Instant, queued_frames: u32) -> usize {
        let queued = queued_frames as usize;
        let cap = self.cfg.cap_frames();
        let block_frames = self.cfg.block_frames;

        if queued >= cap {
            // The device is behind by a whole cap: this is not a moment to add
            // more. Move the deadline to now so the first block after it drains
            // is immediate rather than a burst of catch-up.
            self.stats.capped += 1;
            self.next = Some(now);
            return 0;
        }

        let room = (cap - queued) / block_frames;
        let Some(next) = self.next else {
            // First call: prime. The device callback may already be running and
            // filling its buffer with zeros, so this is the one burst that is
            // wanted.
            let n = self.cfg.prefill_blocks.min(room);
            if n == 0 {
                return 0;
            }
            self.next = Some(now + self.block * n as u32);
            self.stats.blocks += n as u64;
            return n;
        };

        if now < next {
            return 0;
        }
        let behind = now.duration_since(next);
        let blocks_behind = (behind.as_nanos() / self.block.as_nanos()) as usize + 1;
        if blocks_behind > MAX_CATCHUP_BLOCKS * 4 {
            // Minutes of deadline in the past is not a wake-up, it is a stall
            // (a suspended process, a debugger). Chasing it would hand the
            // device a burst; resync instead and count it.
            self.stats.resyncs += 1;
            self.next = Some(now + self.block);
            return 1.min(room);
        }

        let n = blocks_behind.min(room).min(MAX_CATCHUP_BLOCKS);
        if n == 0 {
            // Due, but the device has room for less than one whole block (the
            // ring holds more than `cap - block`). Park the deadline at `now`
            // instead of leaving it in the past: a deadline left behind while
            // the ring drains falls one block further behind on every pass, and
            // the next moment with room then looks like a stall and forces a
            // resync. Parking is *not* a resync — the pacer produces its one
            // block the instant room appears, with no phase jump and nothing
            // counted. A device whose period is not a whole number of blocks
            // (22 ms against a 20 ms block) lives here most of the time, which
            // is what used to turn that drift into 29–258 resyncs a minute.
            self.next = Some(now);
            return 0;
        }
        if n > 1 {
            self.stats.catchups += 1;
        }
        let advance = next + self.block * n as u32;
        if advance < now {
            // Still behind after the catch-up bound: keep the *deadline* at now
            // rather than draining the backlog over the next passes, which would
            // be the same burst spread over milliseconds.
            self.stats.resyncs += 1;
            self.next = Some(now);
        } else {
            self.next = Some(advance);
        }
        self.stats.blocks += n as u64;
        n
    }

    /// The virtual start the pacer was built with, for a caller that wants to
    /// say how long the run has been producing.
    pub fn started_at(&self) -> Instant {
        self.start
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    const BLOCK: usize = 960; // 20 ms at 48 kHz

    fn pacer() -> (AudioPacer, Instant) {
        let t0 = Instant::now();
        (AudioPacer::new(t0, PaceConfig::audio(RATE, BLOCK)), t0)
    }

    /// The regression test for the M2 defect. The old receive loop produced one
    /// 20 ms block per *pump pass*; a pass happens on every datagram, so a call
    /// with video produced several times real time and the unbounded device ring
    /// grew into minutes. A pacer driven by a fast loop must produce at the
    /// device's rate, not the loop's.
    #[test]
    fn a_thousand_passes_a_second_produce_one_second_of_audio() {
        let (mut pacer, t0) = pacer();
        let mut produced = 0usize;
        // 1000 passes over one virtual second, 1 ms apart, no device backlog.
        for pass in 0..1_000u64 {
            let now = t0 + Duration::from_millis(pass);
            produced += pacer.due(now, 0) * BLOCK;
        }
        // One second of audio, ± the prefill and one block of rounding. The old
        // behaviour would be 1000 blocks — 20 seconds of audio — in the first
        // second alone.
        let frames = RATE as usize;
        assert!(
            produced >= frames && produced <= frames + 3 * BLOCK,
            "a fast loop produced {produced} frames in one second, want about {frames}"
        );
    }

    #[test]
    fn a_device_backlog_stops_production_at_the_cap() {
        let (mut pacer, t0) = pacer();
        let cap = PaceConfig::audio(RATE, BLOCK).cap_frames() as u32;
        // The device is already at its ceiling: not one more block.
        assert_eq!(pacer.due(t0 + Duration::from_secs(5), cap), 0);
        assert_eq!(pacer.due(t0 + Duration::from_secs(6), cap + 1), 0);
        assert!(pacer.stats().capped >= 2);
    }

    #[test]
    fn a_long_stall_resyncs_instead_of_bursting_the_backlog() {
        let (mut pacer, t0) = pacer();
        let first = pacer.due(t0, 0);
        assert_eq!(first, 2, "the first call prefills two blocks");
        // Ten seconds later: the deadline is 500 blocks behind. Producing that
        // is the defect in another form.
        let n = pacer.due(t0 + Duration::from_secs(10), 0);
        assert_eq!(n, 1, "a stall produces one block, not a burst");
        assert_eq!(pacer.stats().resyncs, 1);
    }

    #[test]
    fn a_late_wake_up_absorbs_two_blocks_not_more() {
        let (mut pacer, t0) = pacer();
        pacer.due(t0, 0);
        // 45 ms late: two blocks are due, and the catch-up bound allows both.
        let n = pacer.due(t0 + Duration::from_millis(65), 0);
        assert_eq!(n, MAX_CATCHUP_BLOCKS);
        assert_eq!(pacer.stats().catchups, 1);
    }

    #[test]
    fn a_measurement_lead_moves_the_cap_in_whole_blocks() {
        let (mut pacer, t0) = pacer();
        assert_eq!(pacer.due(t0, 0), 2, "the first call prefills two blocks");
        pacer.set_cap_blocks(3);
        // At the 60 ms cap: nothing more, and the deadline moves to now.
        assert_eq!(
            pacer.due(t0 + Duration::from_millis(20), 3 * BLOCK as u32),
            0
        );
        assert!(pacer.stats().capped >= 1);
        // One block of room below the cap: exactly one block.
        assert_eq!(
            pacer.due(t0 + Duration::from_millis(40), 2 * BLOCK as u32),
            1
        );
    }

    #[test]
    fn prefill_never_exceeds_the_room_the_device_has() {
        let (mut pacer, t0) = pacer();
        // One block short of the cap: only one block fits.
        let cap = PaceConfig::audio(RATE, BLOCK).cap_frames() as u32;
        let n = pacer.due(t0, cap - BLOCK as u32);
        assert_eq!(n, 1);
    }

    // ---- 2d: the pacer against a real device's small, jittery periods --------

    /// A virtual device that pulls whole buffers at its **own** period, which is
    /// not the pacer's 20 ms block: WASAPI asks for 10–30 ms. The ring holds the
    /// pacer's blocks; the device drains `pull_frames` every `pull_ms`, each
    /// deadline jittered by ±`jitter_ms` and the clock drifting by `drift_ppm`.
    /// Returns the pacer's counters after `minutes` of virtual time, driven by a
    /// 1 ms loop (the network-driven receive loop is faster than the device).
    fn device_sim(
        rate: u32,
        block_frames: usize,
        cap_blocks: usize,
        pull_ms: u64,
        jitter_ms: u64,
        drift_ppm: i64,
        minutes: u64,
    ) -> PaceStats {
        let t0 = Instant::now();
        let cfg = PaceConfig {
            rate,
            block_frames,
            prefill_blocks: 2,
            cap_blocks,
        };
        let cap_frames = cfg.cap_frames() as u64;
        let mut pacer = AudioPacer::new(t0, cfg);
        let block_frames = block_frames as u64;
        let pull_frames = (rate as u64 * pull_ms) / 1000;
        // Deterministic jitter, so a failure is reproducible.
        let mut rng: u64 = 0x9E37_79B9_7F4A_7C15 ^ (pull_ms << 8) ^ (drift_ppm as u64);
        let mut jitter_ns = || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            let span = jitter_ms * 1_000_000;
            (((rng >> 33) as i64) % (2 * span as i64 + 1)) - span as i64
        };
        let period_ns = (pull_ms as i128 * 1_000_000 * (1_000_000 + drift_ppm as i128)) / 1_000_000;
        let mut queued: u64 = 0;
        let mut next_pull = t0 + Duration::from_nanos(period_ns as u64);
        let end = t0 + Duration::from_secs(minutes * 60);
        let step = Duration::from_millis(1);
        let mut now = t0;
        while now < end {
            while next_pull <= now {
                queued = queued.saturating_sub(pull_frames);
                let j = jitter_ns();
                let advance = (period_ns + j as i128).max(1) as u64;
                next_pull += Duration::from_nanos(advance);
            }
            let n = pacer.due(now, queued.min(cap_frames) as u32);
            queued = (queued + n as u64 * block_frames).min(cap_frames + block_frames);
            now += step;
        }
        pacer.stats()
    }

    /// The 2d regression: a device whose pull period is **not** a whole number of
    /// pacer blocks used to make the pacer resync tens to hundreds of times a
    /// minute. The old `due` left the deadline untouched whenever the ring held
    /// more than `cap - block` (room < 1), so the deadline drifted into the past
    /// while the ring drained and the next moment with room was treated as a
    /// stall. Windows WASAPI asks for 10–30 ms — not 20 ms — so this is the shape
    /// a real device has. With the deadline parked at `now` when there is no
    /// room, the rate is 0 in every case; the bound is asserted at ≤ 1/min so a
    /// future change that reintroduces the drift fails here.
    #[test]
    fn a_device_whose_period_is_not_a_block_does_not_thrash_the_pacer() {
        let cases = [
            // (cap blocks, pull ms, jitter ms, drift ppm) — 10/20/40 ms are the
            // aligned periods; 22 and 25 ms are the unaligned shape WASAPI has.
            (2usize, 10u64, 0u64, 0i64),
            (3, 10, 2, 200),
            (4, 10, 2, -200),
            (2, 20, 0, 0),
            (4, 20, 2, 200),
            (5, 20, 2, -200),
            (2, 22, 0, 0),
            (3, 22, 2, 200),
            (4, 22, 2, -200),
            (2, 25, 0, 0),
            (3, 25, 2, 200),
            (4, 25, 2, -200),
            (2, 40, 0, -200),
            (4, 40, 2, 200),
            (5, 40, 2, 0),
        ];
        let minutes = 30u64;
        for (cap, pull, jitter, drift) in cases {
            let s = device_sim(RATE, BLOCK, cap, pull, jitter, drift, minutes);
            let per_min = s.resyncs as f64 / minutes as f64;
            assert!(
                per_min <= 1.0,
                "cap={cap} pull={pull}ms jitter={jitter}ms drift={drift}ppm: \
                 {} resyncs in {minutes} min ({per_min:.1}/min), want <= 1/min",
                s.resyncs
            );
        }
    }
}
