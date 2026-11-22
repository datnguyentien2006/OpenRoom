//! The pure parts of the device callback: the TPDF dither and the whole-frame
//! chunk arithmetic.
//!
//! They live here, outside `device.rs`'s `audio-device` gate, for the same
//! reason the concealment policy lives in [`crate::conceal`]: the default build
//! — the one the gate and every headless machine compile — tests them, while
//! the cpal stream that *calls* them stays with the device backend in
//! `device.rs`. Neither function touches an audio device.

/// How the callback cuts a device buffer into the pieces it renders: at most
/// `cap` samples, a whole number of frames, never more than `remaining`.
///
/// A zero-length piece means the caller cannot make progress — a capacity
/// smaller than one frame — and must stop rather than spin. `channels` of zero
/// is treated as one, so a backend that would report it cannot divide by zero.
pub fn next_chunk(remaining: usize, channels: usize, cap: usize) -> usize {
    let channels = if channels == 0 { 1 } else { channels };
    (remaining.min(cap) / channels) * channels
}

/// TPDF dither at one LSB, the signal a quiet decaying tail needs before it is
/// truncated to an integer sample: without it the quantisation error correlates
/// with the tone, and a correlated error on a steady quiet tone is a buzz.
///
/// The dither is the difference of two uniforms, so its peak deviation is one
/// LSB and its amplitude distribution is triangular — the standard shape that
/// decouples the error from the signal rather than merely whitening it.
pub struct Tpdf {
    /// Xorshift state. Any non-zero seed will do: the sequence is irrelevant,
    /// because the dither is only ever added at the last bit.
    rng: u32,
}

impl Tpdf {
    /// A dither with a fixed non-zero seed.
    pub const fn new() -> Self {
        Self { rng: 0x9E37_79B9 }
    }

    /// One dithered offset at the given LSB, advancing the generator. Returns
    /// exactly `0.0` — and does not advance — when there is nothing to dither
    /// (`lsb <= 0.0`, a float device format).
    pub fn step(&mut self, lsb: f32) -> f32 {
        if lsb <= 0.0 {
            return 0.0;
        }
        let a = self.uniform();
        let b = self.uniform();
        (a - b) * lsb
    }

    /// The next uniform in `[0, 1)`, xorshift32 with the top 24 bits taken so
    /// the value is exact in `f32`.
    fn uniform(&mut self) -> f32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        (self.rng >> 8) as f32 / 16_777_216.0
    }
}

impl Default for Tpdf {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The callback's one piece of arithmetic, checked at the boundaries: a
    /// piece is whole-frame, never longer than the capacity, and the caller's
    /// `remaining` is consumed exactly when a frame fits.
    #[test]
    fn a_buffer_is_cut_into_whole_frames_within_the_capacity() {
        assert_eq!(next_chunk(10, 2, 8), 8); // cap, a whole number of frames
        assert_eq!(next_chunk(7, 2, 8), 6); // remaining, rounded down to frames
        assert_eq!(next_chunk(0, 2, 8), 0);
        assert_eq!(next_chunk(10, 0, 8), 8); // channels 0 is treated as one
        // A capacity smaller than one frame makes no progress, rather than
        // returning a partial frame the renderer would have to reject.
        assert_eq!(next_chunk(10, 2, 1), 0);

        for &channels in &[1usize, 2, 6] {
            for &cap in &[channels, 8, 100, 24_000] {
                let mut remaining = 100_000 * channels;
                let total = remaining;
                let mut moved = 0;
                loop {
                    let take = next_chunk(remaining, channels, cap);
                    assert!(take <= cap && take <= remaining);
                    assert_eq!(take % channels, 0, "chunk {take} is not whole frames");
                    if take == 0 {
                        break;
                    }
                    moved += take;
                    remaining -= take;
                }
                assert_eq!(moved, total, "the pieces did not cover the buffer");
            }
        }
    }

    /// Dither is a bounded perturbation: its peak deviation is one LSB, so it
    /// can move a sample by at most the last bit and never more.
    #[test]
    fn dither_stays_within_one_lsb() {
        let lsb = 1.0 / 32_768.0;
        let mut dither = Tpdf::new();
        for _ in 0..100_000 {
            let v = dither.step(lsb);
            assert!(v.abs() <= lsb, "dither {v} exceeds one LSB");
        }
    }

    /// It is a *dither* and not noise-adding: zero mean (it does not bias the
    /// signal) and actually varying (it is not a constant offset in disguise).
    #[test]
    fn dither_is_zero_mean_and_varies() {
        let lsb = 1.0 / 32_768.0;
        let mut dither = Tpdf::new();
        let n = 200_000u32;
        let mut sum = 0.0f64;
        let mut lo = f32::MAX;
        let mut hi = f32::MIN;
        for _ in 0..n {
            let v = dither.step(lsb);
            sum += f64::from(v);
            lo = lo.min(v);
            hi = hi.max(v);
        }
        let mean = sum / f64::from(n);
        assert!(mean.abs() < f64::from(lsb) * 0.01, "dither mean {mean}");
        assert!(hi - lo > lsb, "dither does not vary: {lo}..{hi}");
    }

    /// A float device format needs no dither, and gets none.
    #[test]
    fn a_float_format_is_not_dithered() {
        let mut dither = Tpdf::new();
        for _ in 0..1_000 {
            assert_eq!(dither.step(0.0), 0.0);
        }
    }
}
