//! The device boundary: what the device plays when the ring runs dry.
//!
//! The mixer is asked for exactly the frames the device wants. When the producer
//! is late the mixer has less than that, and the difference is a hole in the
//! device's timeline. There are two wrong answers and one right one:
//!
//! - **Play silence for the hole.** That is two steps — the waveform falls to
//!   zero at the hole and jumps back to wherever the audio resumed — and a step
//!   is a click. It was the measured fault: `mixer::Mixer::mix` filled a
//!   shortfall with zeros and the operator heard a pop at every underrun.
//! - **Repeat the last buffer.** No step, but a held sample is a DC offset that
//!   clicks again when it ends, and a long repeat is worse than the gap.
//! - **[`BoundaryConceal`].** Continue the last real frame across the hole with
//!   a damped, slope-continuing extrapolation, then blend the next real buffer
//!   in over [`FADE_FRAMES`] from wherever the decay ended. Continuous in value
//!   *and in slope* at both joins, so there is no step to hear.
//!
//! The extrapolation is a two-pole decay, `v(k) = a^k (A + B k)`, which carries
//! the last real slope into the hole and lets that slope decay with the value.
//! The alternative — an exponential decay with no slope term — is continuous in
//! value but replaces the waveform's slope with zero on the very first frame,
//! and that kink is itself a click on a long hole (measured at 50 ms: a
//! second-difference event at -31 dBFS). The decay is [`GAP_DECAY`] per frame,
//! about -40 dB over 10 ms, so the tail of a 20 ms hole is already at the noise
//! floor while the first frames still sound like a continuation. The fade-in is
//! 5 ms, the shortest that is inaudible at speech levels and long enough to
//! cover a resync.
//!
//! This is a *policy* type, deliberately outside the cpal backend: the device
//! callback needs it, and so does every test of the click scenarios, which run
//! without a sound card. It holds no clock and allocates only in
//! [`BoundaryConceal::new`].
//!
//! # What it does not do
//!
//! It does not replace a packet: concealment of *loss* belongs to the codec
//! (Opus PLC) and the jitter buffer, which know the stream's timeline. This only
//! knows the device's, where the only question is what to put in a buffer the
//! device has already asked for.

/// The fade applied when playback starts and after a callback starved. A step
/// from silence to a non-zero sample is the click at the start of playback.
pub const FADE_FRAMES: usize = 240; // 5 ms at 48 kHz

/// How fast a hole's extrapolation decays, per frame. 0.9904 is the geometric
/// rate of about -40 dB over 10 ms at 48 kHz: fast enough that a 20 ms hole is
/// at the noise floor, slow enough that the first frames are a continuation.
///
/// The extrapolation is a two-pole decay (a geometric term times a linear one,
/// see [`BoundaryConceal::render`]), so its *envelope* is marginally slower than
/// this rate early in the hole: measured, -18 dB after 8 ms and -60 dB after
/// 20 ms from the last sample.
pub const GAP_DECAY: f32 = 0.9904;

/// One frame `k` frames into a hole: the continuation of `base` (the last real
/// sample) and `slope` (its last step), decaying.
///
/// `decay` is `a^k`. The value is `a^k * (A + B k)` with `A = base + slope` and
/// `B = base*(1-a) + slope`, which is the closed form of the two-pole decay
/// `v(k) = 2a*v(k-1) - a^2*v(k-2)` from `v(-1) = base`, `v(0) = base + slope`.
/// One definition, used by the device boundary's interleaved render and by the
/// jitter buffer's mono tail, so the two cannot drift apart.
#[inline]
fn hole_sample(decay: f32, k: f32, base: f32, slope: f32) -> f32 {
    decay * ((base + slope) + (base * (1.0 - GAP_DECAY) + slope) * k)
}

/// Write the two-pole decay across a mono hole: continue `base` and `slope`
/// from the last real sample and fade to the noise floor over a few ms.
///
/// This is the same policy [`BoundaryConceal`] applies to a device buffer, for a
/// stage that fills its own hole: the jitter buffer's play-out when the queue
/// runs dry at the end of a talkspurt. Filling that with zeros is a step from
/// speech to silence in one sample, and the mixer below it cannot tell a
/// deliberate silence from a shortfall, so the device boundary would never see
/// the hole and never conceal it.
pub fn decay_tail(out: &mut [f32], base: f32, slope: f32) {
    let mut decay = 1.0f32;
    for (k, dst) in out.iter_mut().enumerate() {
        if k > 0 {
            decay *= GAP_DECAY;
        }
        *dst = hole_sample(decay, k as f32, base, slope);
    }
}

/// Conceals a device callback's shortfall and fades real audio back in.
///
/// See the module docs for why this and not a zero fill.
pub struct BoundaryConceal {
    /// Per channel, the sample the next frame continues from.
    last: Vec<f32>,
    /// Per channel, the last frame's slope, continued at a hole's start.
    slope: Vec<f32>,
    /// Per channel, the value the previous buffer ended on (the hole's tail).
    tail: Vec<f32>,
    /// Frames of fade-in still to apply.
    fade: usize,
    /// A shortfall happened, so the next full buffer must fade in.
    recover: bool,
}

impl BoundaryConceal {
    /// A concealer for a device with `channels` interleaved channels.
    pub fn new(channels: usize) -> Self {
        Self {
            last: vec![0.0; channels.max(1)],
            slope: vec![0.0; channels.max(1)],
            tail: vec![0.0; channels.max(1)],
            fade: 0,
            recover: false,
        }
    }

    /// Turn `buf` into what the device should play when `got` of its samples
    /// were real. `buf.len()` must be a whole number of frames; `channels` is
    /// the device's, which is also how `buf` is interleaved.
    pub fn render(&mut self, buf: &mut [f32], got: usize, channels: usize) {
        let channels = channels.max(1);
        let frames = buf.len() / channels;
        if got < buf.len() {
            // Continue the last real frame through the hole, decaying: the
            // two-pole [`hole_sample`] solved for each channel, C1 at the join
            // (the first concealed frame advances by the last real slope) and
            // decaying to the noise floor. See [`hole_sample`] for the recurrence
            // and why a clipped slope would be a second-difference event.
            //
            // When the shortfall is at the very start (`got < channels`) there is
            // no real frame in this buffer, so the previous buffer's tail and
            // slope are the base.
            const MAX_CH: usize = 8;
            let mut base = [0.0f32; MAX_CH];
            let mut slope = [0.0f32; MAX_CH];
            let frames_got = got / channels;
            for c in 0..channels.min(MAX_CH) {
                let (b, s) = match frames_got {
                    0 => (self.last[c], self.slope[c]),
                    1 => (buf[c], self.slope[c]),
                    _ => {
                        let last = buf[(frames_got - 1) * channels + c];
                        (last, last - buf[(frames_got - 2) * channels + c])
                    }
                };
                base[c] = b;
                slope[c] = s;
            }
            let mut decay = 1.0f32;
            let mut frame = 0.0f32;
            for (i, slot) in buf.iter_mut().enumerate().skip(got) {
                let c = i % channels;
                if i > got && c == 0 {
                    decay *= GAP_DECAY;
                    frame += 1.0;
                }
                let (b, s) = if c < MAX_CH {
                    (base[c], slope[c])
                } else {
                    (self.last[c], 0.0)
                };
                *slot = hole_sample(decay, frame, b, s);
            }
            self.recover = true;
            self.fade = 0;
        } else if self.recover {
            self.recover = false;
            self.fade = FADE_FRAMES;
        }

        if self.fade > 0 && frames > 0 {
            let step = 1.0 / FADE_FRAMES as f32;
            let n = frames.min(self.fade);
            for frame in 0..n {
                let gain = 1.0 - self.fade as f32 * step;
                let base = frame * channels;
                for (c, from) in self.tail.iter().enumerate().take(channels) {
                    let idx = base + c;
                    let from = *from;
                    buf[idx] = from + (buf[idx] - from) * gain;
                }
                self.fade -= 1;
            }
        }

        if frames > 0 {
            let end = (frames - 1) * channels;
            for c in 0..channels {
                let now = buf[end + c];
                let before = if frames > 1 {
                    buf[end - channels + c]
                } else {
                    self.last[c]
                };
                self.last[c] = now;
                self.slope[c] = now - before;
                self.tail[c] = now;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shortfall continues the last sample and decays; it does not step to
    /// zero. This is the device boundary's half of the click the operator heard.
    #[test]
    fn a_shortfall_decays_instead_of_stepping_to_silence() {
        let mut c = BoundaryConceal::new(1);
        let mut full = vec![0.5f32; 480];
        c.render(&mut full, 480, 1);
        assert!(full.iter().all(|&s| s == 0.5), "a full buffer is untouched");

        let mut buf = vec![0.5f32; 480];
        c.render(&mut buf, 100, 1);
        assert_eq!(buf[99], 0.5, "the real samples are untouched");
        // Continuous at the join: the first concealed frame is the last real
        // value, not zero.
        assert!(
            (buf[100] - 0.5).abs() < 1e-6,
            "the hole starts from the last sample: {}",
            buf[100]
        );
        for w in buf[100..].windows(2) {
            assert!(w[1] <= w[0] + 1e-7, "the decay must not grow: {w:?}");
            assert!(w[1] >= 0.0, "the decay must not cross zero: {w:?}");
        }
        // A 7.9 ms hole must be well under the signal, not merely "smaller":
        // -18 dB measured. It is not a tenth exactly (the two-pole's linear term
        // holds the tail up a decibel or so), so the contract is the bound, not
        // the ratio.
        assert!(
            20.0 * (buf[479] / 0.5).log10() < -15.0,
            "a 380-frame hole has decayed at least 15 dB: {}",
            buf[479]
        );
    }

    /// The buffer after a shortfall fades back in from the decayed tail, so the
    /// recovery is not a step either.
    #[test]
    fn real_audio_fades_back_in_after_a_shortfall() {
        let mut c = BoundaryConceal::new(1);
        let mut a = vec![0.5f32; 480];
        c.render(&mut a, 480, 1);
        let mut b = vec![0.5f32; 480];
        c.render(&mut b, 100, 1);
        let tail = b[479];

        let mut d = vec![0.5f32; 480];
        c.render(&mut d, 480, 1);
        assert!(
            (d[0] - tail).abs() < 1e-5,
            "recovery starts where the hole ended: {} vs {tail}",
            d[0]
        );
        for w in d[..FADE_FRAMES].windows(2) {
            assert!(w[1] >= w[0] - 1e-7, "the fade must rise: {w:?}");
        }
        // Fade-in is 5 ms; by then the real level is back.
        assert!((d[FADE_FRAMES] - 0.5).abs() < 1e-6);
        assert!((d[479] - 0.5).abs() < 1e-6);
    }

    /// The callback processes a buffer in fixed chunks when it is longer than
    /// the preallocation; that must be indistinguishable from one pass, or the
    /// no-allocation promise would change the audio.
    #[test]
    fn chunked_processing_matches_a_single_pass() {
        let signal: Vec<f32> = (0..960).map(|i| (i as f32 * 0.03).sin() * 0.4).collect();
        let mut whole = BoundaryConceal::new(1);
        let mut a = signal.clone();
        whole.render(&mut a, 700, 1);

        let mut chunked = BoundaryConceal::new(1);
        let mut b = signal.clone();
        chunked.render(&mut b[..480], 480, 1);
        chunked.render(&mut b[480..], 220, 1);
        assert_eq!(a, b, "two chunks must equal one buffer");
    }

    /// No hole, no fade: an unbroken stream is bit-exact.
    #[test]
    fn an_unbroken_stream_is_untouched() {
        let mut c = BoundaryConceal::new(2);
        for k in 0..5 {
            let mut buf: Vec<f32> = (0..960).map(|i| ((i + k) as f32 * 1e-3).sin()).collect();
            let want = buf.clone();
            let len = buf.len();
            c.render(&mut buf, len, 2);
            assert_eq!(buf, want, "buffer {k} was altered");
        }
    }

    /// A 5 ms hole is the shortest the spec names, and it must not click.
    #[test]
    fn a_five_millisecond_hole_has_no_step_larger_than_the_signal() {
        let mut c = BoundaryConceal::new(1);
        let mut full: Vec<f32> = (0..480).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        c.render(&mut full, 480, 1);
        // The next buffer has 240 real frames (5 ms), then nothing.
        let mut hole: Vec<f32> = (480..960).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        c.render(&mut hole, 240, 1);
        // Continuous in slope, not just in value: the first concealed frame
        // continues the last real step rather than freezing at the last sample.
        let wanted = 2.0 * hole[239] - hole[238];
        assert!(
            (hole[240] - wanted).abs() < 1e-6,
            "continues the last slope into the hole: {} vs {wanted}",
            hole[240]
        );
        let mut max_step = 0.0f32;
        for w in hole.windows(2) {
            max_step = max_step.max((w[1] - w[0]).abs());
        }
        assert!(
            max_step < 0.06,
            "a 5 ms hole introduced a {max_step} step (the tone's own step is ~0.025)"
        );
    }
}
