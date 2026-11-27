//! The send path's startup and resume fades.
//!
//! Two moments put a step into the sent audio, and a step is a click:
//!
//! - **Startup.** The product opens the capture and starts sending immediately;
//!   the opening samples are whatever transient the device and the room were
//!   doing when the stream opened. Fading the first 500 ms in keeps that
//!   transient off the wire. It also covers the RNNoise port's own first-frame
//!   artifact ([`crate::ns::RnnoiseSuppressor`] passes the first 480-sample block
//!   through unchanged), so the whole opening is inaudible either way.
//! - **Resume.** After a mute, the first unmuted frame would start mid-waveform.
//!   A short 10 ms ramp on the resume removes that edge.
//!
//! A [`StartupFade`] counts sample positions and [`apply`](StartupFade::apply)
//! multiplies a block and advances, so a caller can hand it any block size and
//! the timeline still holds.

/// The samples at the start of a call held silent (250 ms at 48 kHz).
pub const FADE_GUARD_SAMPLES: usize = 12_000;

/// The samples over which the startup gain ramps from 0 to 1 (250 ms at 48 kHz).
pub const FADE_RAMP_SAMPLES: usize = 12_000;

/// Guard plus ramp: the whole startup fade (500 ms at 48 kHz).
pub const FADE_TOTAL_SAMPLES: usize = 24_000;

/// The samples over which a resume after a mute ramps back up (10 ms at 48 kHz).
pub const RESUME_RAMP_SAMPLES: usize = 480;

/// The gain for sample `i` of a resume ramp with `remaining` samples still to
/// cover (counted down from [`RESUME_RAMP_SAMPLES`]): `0.0` at the start of the
/// ramp, approaching `1.0` at its end. `remaining == 0` is a spent ramp, i.e.
/// unity.
pub fn resume_gain(remaining: usize, i: usize) -> f32 {
    let done = RESUME_RAMP_SAMPLES.saturating_sub(remaining);
    ((done + i) as f32 / RESUME_RAMP_SAMPLES as f32).clamp(0.0, 1.0)
}

/// The startup fade's position, in samples applied since the first one.
#[derive(Clone, Copy, Debug, Default)]
pub struct StartupFade {
    pos: usize,
}

impl StartupFade {
    /// A fade at position zero: the next sample is held silent.
    pub fn new() -> Self {
        Self { pos: 0 }
    }

    /// The gain for the next sample, advancing the position by one.
    pub fn gain(&mut self) -> f32 {
        let g = self.gain_at();
        if self.pos < FADE_TOTAL_SAMPLES {
            self.pos += 1;
        }
        g
    }

    /// Apply the fade to `samples`, advancing the position by their count. The
    /// block is multiplied in place; a block shorter than the fade is only partly
    /// attenuated, which is what lets any block size be correct.
    pub fn apply(&mut self, samples: &mut [f32]) {
        if self.is_done() {
            return;
        }
        for s in samples.iter_mut() {
            *s *= self.gain();
        }
    }

    /// Whether the whole fade has elapsed: every later sample passes at unity.
    pub fn is_done(&self) -> bool {
        self.pos >= FADE_TOTAL_SAMPLES
    }

    /// The fade remaining, in milliseconds at 48 kHz (`0` once done).
    pub fn remaining_ms(&self) -> u64 {
        let left = FADE_TOTAL_SAMPLES.saturating_sub(self.pos);
        left as u64 * 1000 / u64::from(crate::audio::OPUS_RATE)
    }

    /// Return to the start, so a new capture is faded from silence again.
    pub fn reset(&mut self) {
        self.pos = 0;
    }

    /// The gain at the current position: silent through the guard, ramping over
    /// the next [`FADE_RAMP_SAMPLES`], and unity at or after
    /// [`FADE_TOTAL_SAMPLES`].
    fn gain_at(&self) -> f32 {
        if self.pos < FADE_GUARD_SAMPLES {
            0.0
        } else if self.pos < FADE_TOTAL_SAMPLES {
            (self.pos - FADE_GUARD_SAMPLES) as f32 / FADE_RAMP_SAMPLES as f32
        } else {
            1.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guard_is_silent() {
        let mut f = StartupFade::new();
        for _ in 0..FADE_GUARD_SAMPLES {
            assert_eq!(f.gain(), 0.0, "a guard sample passed at unity");
        }
        assert!(!f.is_done(), "the guard is not the whole fade");
    }

    #[test]
    fn the_ramp_is_monotonic_and_bounded() {
        let mut f = StartupFade::new();
        for _ in 0..FADE_GUARD_SAMPLES {
            f.gain();
        }
        let mut prev = f64::NEG_INFINITY;
        while !f.is_done() {
            let g = f.gain();
            assert!((0.0..=1.0).contains(&g), "gain {g} left [0, 1]");
            assert!(f64::from(g) >= prev, "the ramp went backwards");
            prev = f64::from(g);
        }
        assert_eq!(f.gain(), 1.0, "the first post-fade sample is unity");
    }

    #[test]
    fn the_fade_reports_its_remaining_time() {
        let mut f = StartupFade::new();
        assert_eq!(f.remaining_ms(), 500, "500 ms at 48 kHz");
        f.apply(&mut vec![0.0f32; FADE_TOTAL_SAMPLES]);
        assert!(f.is_done());
        assert_eq!(f.remaining_ms(), 0);
    }

    #[test]
    fn a_constant_signal_is_untouched_after_the_fade() {
        let mut signal = vec![0.5f32; FADE_TOTAL_SAMPLES + 960];
        StartupFade::new().apply(&mut signal);
        assert_eq!(signal[0], 0.0, "the guard was not silent");
        assert!(
            signal[FADE_TOTAL_SAMPLES..].iter().all(|&s| s == 0.5),
            "the fade altered a post-fade sample"
        );
    }

    #[test]
    fn reset_returns_to_the_start() {
        let mut f = StartupFade::new();
        f.apply(&mut vec![0.0f32; FADE_TOTAL_SAMPLES + 10]);
        assert!(f.is_done());
        f.reset();
        assert!(!f.is_done());
        assert_eq!(f.remaining_ms(), 500);
    }

    #[test]
    fn the_resume_gain_ramps_from_zero_to_one() {
        let mut prev = -1.0f32;
        for i in 0..RESUME_RAMP_SAMPLES {
            let g = resume_gain(RESUME_RAMP_SAMPLES, i);
            assert!((0.0..=1.0).contains(&g), "resume gain {g} left [0, 1]");
            assert!(g >= prev, "the resume ramp went backwards");
            prev = g;
        }
        assert_eq!(resume_gain(RESUME_RAMP_SAMPLES, 0), 0.0, "starts silent");
        assert!(resume_gain(RESUME_RAMP_SAMPLES, RESUME_RAMP_SAMPLES - 1) > 0.99);
        assert_eq!(resume_gain(0, 0), 1.0, "a spent ramp is unity");
    }
}
