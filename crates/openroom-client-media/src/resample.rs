//! A phase-carrying linear resampler, shared by the mixer and the jitter buffer.
//!
//! Two places need to change a signal's rate without a click at a stage
//! boundary. The mixer converts a decoded stream to the device's rate; the
//! jitter buffer corrects clock drift with a slowly adjusted ratio. Both are the
//! same operation — resample by an arbitrary ratio while remembering where the
//! last call stopped — so it lives here once rather than twice.
//!
//! A single box filter per call would be simpler and wrong: at 48 kHz in and
//! 44.1 kHz out the ratio is not rational over a 20 ms packet, so every stage
//! boundary would land mid-sample and the speaker would hear 50 clicks a second.
//! Keeping the fractional position (and the one source frame the interpolation
//! straddles) across calls is what makes the output a continuous signal.

use std::collections::VecDeque;

/// One stream's resampler. `src_ch` is the source's channel count and the stride
/// of the pending buffer; the output goes to a queue of `dst_ch` channels.
pub(crate) struct Resampler {
    /// Source samples not yet consumed, plus the one frame the next
    /// interpolation straddles.
    pending: Vec<f32>,
    /// The fractional source position the next output frame starts at.
    phase: f64,
    src_ch: usize,
}

impl Resampler {
    pub(crate) fn new(src_ch: usize) -> Self {
        debug_assert!(src_ch > 0, "a resampler needs a channel");
        Self {
            pending: Vec::new(),
            phase: 0.0,
            src_ch,
        }
    }

    /// The source channel count this resampler was built for.
    pub(crate) fn src_ch(&self) -> usize {
        self.src_ch
    }

    /// Append `input` (interleaved, `src_ch` channels) and pull out every output
    /// frame now computable, mapping each to `dst_ch` channels in `queue`.
    ///
    /// `ratio` is source frames per output frame: 2.0 halves the rate, 0.5
    /// doubles it, and a value a hair off 1.0 stretches or compresses by that
    /// hair — the drift trim.
    pub(crate) fn push(
        &mut self,
        input: &[f32],
        ratio: f64,
        dst_ch: usize,
        queue: &mut VecDeque<f32>,
    ) {
        self.pending.extend_from_slice(input);
        let total = self.pending.len() / self.src_ch;
        if total < 2 {
            return;
        }
        let mut pos = self.phase;
        // `pos` names the first of the pair being interpolated, so the loop runs
        // while the second frame of that pair exists.
        if self.src_ch == 1 && dst_ch == 1 {
            // The mono path — the jitter buffer's drift trim, on the audio
            // thread's hot loop — without the frame array and channel map.
            while pos < (total - 1) as f64 {
                let i = pos.floor() as usize;
                let frac = (pos - i as f64) as f32;
                let a = self.pending[i];
                let b = self.pending[i + 1];
                queue.push_back(a + (b - a) * frac);
                pos += ratio;
            }
        } else {
            while pos < (total - 1) as f64 {
                let i = pos.floor() as usize;
                let frac = (pos - i as f64) as f32;
                let base = i * self.src_ch;
                // Two channels is the widest the audio paths accept, so the
                // frame is a stack array: this runs on the audio thread and must
                // not allocate.
                let mut frame = [0.0f32; 2];
                for (c, sample) in frame.iter_mut().enumerate().take(self.src_ch) {
                    let a = self.pending[base + c];
                    let b = self.pending[base + self.src_ch + c];
                    *sample = a + (b - a) * frac;
                }
                append_frame(queue, &frame[..self.src_ch], dst_ch);
                pos += ratio;
            }
        }
        // Everything before the interpolated frame is consumed; the fractional
        // part is where the next call resumes.
        let consumed = pos.floor() as usize;
        self.pending.drain(..consumed * self.src_ch);
        self.phase = pos - consumed as f64;
    }
}

/// Append one source-format frame to a device-format queue.
///
/// The channel maps are the two that exist on the machines this runs on: mono
/// and stereo. Downmixing averages so that panning a participant to the left is
/// still audible in a mono render; upmixing duplicates, which is what a mono
/// speaker feeding two drivers should do.
pub(crate) fn append_frame(queue: &mut VecDeque<f32>, frame: &[f32], dst_ch: usize) {
    match (frame.len(), dst_ch) {
        (1, 1) | (2, 2) => queue.extend(frame.iter().copied()),
        (1, 2) => {
            queue.push_back(frame[0]);
            queue.push_back(frame[0]);
        }
        (2, 1) => queue.push_back((frame[0] + frame[1]) * 0.5),
        // Callers validate channel counts on the way in, so this is unreachable
        // rather than a silent passthrough.
        _ => unreachable!("channel counts are validated on the way in"),
    }
}
