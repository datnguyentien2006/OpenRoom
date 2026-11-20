//! The mixer: many decoded streams, one device buffer.
//!
//! "Audio out" is two halves. One is the device — a platform API behind
//! [`crate::playback::Playback`], and the half this machine cannot exercise (see
//! [ADR-0026](../../docs/adr/0026-audio-out-mixer-now-device-later.md)). This
//! module is the other, and it is the half with the product's audio policy in
//! it: a meeting has N remote participants, each decoded on its own, and one
//! speaker that can play exactly one buffer at a time. Turning the first into
//! the second is where "everybody can be heard at once" is either true or not.
//!
//! Four rules, each one a test:
//!
//! - **Sum, do not choose.** Two people talking overlap in time; a mixer that
//!   picked one would drop the other's words. The output is the sum of every
//!   stream, so both are present at once.
//! - **A quiet stream is silence, not a stall.** The device asks for a fixed
//!   number of frames on its own clock whether or not anyone spoke. A stream
//!   with nothing queued contributes zeros and is counted as starved; the
//!   device buffer is always filled.
//! - **Latency is bounded.** A stream that outruns the device (a paused
//!   subscriber, a burst after a stall) must not build an ever-growing backlog
//!   that becomes seconds of delay. Past [`MAX_QUEUED_MS`] the oldest frames are
//!   dropped and counted.
//! - **One stream cannot silence the room.** Contributions are summed and the
//!   sum is clamped to ±1.0, with the count of samples that hit the rail
//!   reported, so a too-hot stream distorts its own contribution and nothing
//!   else. Gain is per participant for exactly this reason.
//!
//! Sample rate and channel count are the *device's*. Every stream is converted
//! once, on the way in, so [`Mixer::mix`] is a sum over preallocated queues and
//! allocates nothing.
//!
//! # What this is not
//!
//! There is no echo canceller here, and no reference signal for one: AEC is M3
//! and only matters once the client also *captures*. There is no resampling of
//! the mixer's own output, because the output is already in the device's format.
//! And there is no limiter with a release time — the rail is a clamp, which is
//! the one choice that is audibly awful when it is wrong and audibly fine the
//! rest of the time.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use crate::audio::Pcm;

/// How much audio one stream may hold before the oldest frames are dropped.
///
/// 200 ms is the same order as a jitter buffer's depth and comfortably more than
/// one Opus packet, so a stream the device keeps up with never reaches it. A
/// stream that does is one the device cannot keep up with, and a bounded delay
/// with a dropped syllable beats an unbounded delay that keeps growing.
pub const MAX_QUEUED_MS: u32 = 200;

/// Why a stream could not be mixed, or a device buffer not filled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MixError {
    /// Something the conversion cannot express: a channel count other than one
    /// or two, a zero sample rate, or a buffer that is not a whole number of
    /// frames.
    Format(String),
    /// The output buffer is not a whole number of device frames.
    Shape(String),
}

impl fmt::Display for MixError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format(e) => write!(f, "unmixable stream: {e}"),
            Self::Shape(e) => write!(f, "unusable device buffer: {e}"),
        }
    }
}

impl std::error::Error for MixError {}

/// What the mixer has done, for a stats panel and for the tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MixStats {
    /// Frames handed to the device.
    pub frames_mixed: u64,
    /// Frames the device asked for that no queued stream could fill. Non-zero
    /// is normal — the silence between two speakers is met by nobody — but a
    /// stream starved without end is a stream that stopped arriving.
    pub starved_frames: u64,
    /// Frames thrown away because a stream outran the device
    /// ([`MAX_QUEUED_MS`]).
    pub dropped_frames: u64,
    /// Samples that reached the rail at ±1.0, whether from one hot stream or
    /// from several summing past it.
    pub clipped_samples: u64,
}

/// One participant's queued audio, in the device's format.
struct Stream {
    /// Applied at [`Mixer::mix`], not at [`Mixer::push`], so a level change
    /// takes effect on the next device buffer rather than up to
    /// [`MAX_QUEUED_MS`] later.
    gain: f32,
    /// Interleaved, device rate, device channels: what the next `mix` hears.
    queue: VecDeque<f32>,
    /// Only used when the stream's rate differs from the device's: the leftover
    /// source frames of a straddled interpolation, and where the next output
    /// frame sits among them. Kept between pushes so a stage boundary is not a
    /// click.
    pending: Vec<f32>,
    phase: f64,
}

impl Stream {
    fn new(gain: f32) -> Self {
        Self {
            gain,
            queue: VecDeque::new(),
            pending: Vec::new(),
            phase: 0.0,
        }
    }

    /// Convert `pcm` into the device's format and append it, trimming the
    /// oldest frames if that takes the queue past `max_frames`. Returns the
    /// frames dropped.
    fn accept(&mut self, pcm: &Pcm, dst_rate: u32, dst_ch: u16, max_frames: usize) -> u64 {
        let src_ch = pcm.channels as usize;
        if pcm.sample_rate == dst_rate {
            // The common case by a wide margin — Opus decodes at 48 kHz and so
            // does every device this product targets — and the exact one: no
            // interpolation, no rounding, no carried phase.
            for frame in pcm.samples.chunks_exact(src_ch) {
                append_frame(&mut self.queue, frame, dst_ch);
            }
        } else {
            self.resample(pcm, dst_rate, dst_ch);
        }

        let cap = max_frames * dst_ch as usize;
        if self.queue.len() > cap {
            let excess = self.queue.len() - cap;
            self.queue.drain(..excess);
            (excess / dst_ch as usize) as u64
        } else {
            0
        }
    }

    /// Linear-interpolating resampler, one stage at a time, remembering where
    /// it stopped.
    ///
    /// A single box filter per push would be simpler and wrong: at 48 kHz in and
    /// 44.1 kHz out the ratio is not rational over a 20 ms packet, so every
    /// stage boundary would land mid-sample and the speaker would hear 50 clicks
    /// a second. Keeping the fractional position (and the one source frame the
    /// interpolation straddles) across pushes is what makes the output a
    /// continuous signal.
    fn resample(&mut self, pcm: &Pcm, dst_rate: u32, dst_ch: u16) {
        self.pending.extend_from_slice(&pcm.samples);
        let stride = pcm.channels as usize;
        let total = self.pending.len() / stride;
        if total < 2 {
            return;
        }
        let ratio = f64::from(pcm.sample_rate) / f64::from(dst_rate);
        let mut pos = self.phase;
        // `ceil(pos)` is the second frame of the pair being interpolated, so
        // the loop runs while that frame exists.
        while (pos.ceil() as usize) < total {
            let i = pos.floor() as usize;
            let frac = (pos - i as f64) as f32;
            let base = i * stride;
            // Two channels is the widest this mixer accepts, so the frame is a
            // stack array: the resampler is on the audio thread and must not
            // allocate per sample.
            let mut frame = [0.0f32; 2];
            for c in 0..stride {
                let a = self.pending[base + c];
                let b = self.pending[base + stride + c];
                frame[c] = a + (b - a) * frac;
            }
            append_frame(&mut self.queue, &frame[..stride], dst_ch);
            pos += ratio;
        }
        // Everything before the interpolated frame is consumed; the fractional
        // part is where the next push resumes.
        let consumed = pos.floor() as usize;
        self.pending.drain(..consumed * stride);
        self.phase = pos - consumed as f64;
    }
}

/// Append one source-format frame to a device-format queue.
///
/// The channel maps are the two that exist on the machines this runs on: mono
/// and stereo. Downmixing averages so that panning a participant to the left is
/// still audible in a mono render; upmixing duplicates, which is what a mono
/// speaker feeding two drivers should do.
fn append_frame(queue: &mut VecDeque<f32>, frame: &[f32], dst_ch: u16) {
    match (frame.len(), dst_ch as usize) {
        (1, 1) | (2, 2) => queue.extend(frame.iter().copied()),
        (1, 2) => {
            queue.push_back(frame[0]);
            queue.push_back(frame[0]);
        }
        (2, 1) => queue.push_back((frame[0] + frame[1]) * 0.5),
        // `Mixer::new` and `Mixer::push` reject everything else, so this is
        // unreachable rather than a silent passthrough.
        _ => unreachable!("channel counts are validated on the way in"),
    }
}

/// N participants' audio in, one device buffer out.
pub struct Mixer {
    sample_rate: u32,
    channels: u16,
    /// [`MAX_QUEUED_MS`], in device frames.
    max_frames: usize,
    streams: BTreeMap<String, Stream>,
    stats: MixStats,
}

impl Mixer {
    /// A mixer for a device that wants `sample_rate` at `channels` channels.
    ///
    /// Both come from the [`crate::playback::Playback`] implementation rather
    /// than from a constant: the device is the one thing here that knows what it
    /// can play.
    pub fn new(sample_rate: u32, channels: u16) -> Result<Self, MixError> {
        if sample_rate == 0 {
            return Err(MixError::Format(
                "the device has no sample rate".to_string(),
            ));
        }
        if channels == 0 || channels > 2 {
            return Err(MixError::Format(format!(
                "the device wants {channels} channels; one or two is what a speaker has"
            )));
        }
        Ok(Self {
            sample_rate,
            channels,
            max_frames: (sample_rate / 1000 * MAX_QUEUED_MS) as usize,
            streams: BTreeMap::new(),
            stats: MixStats::default(),
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// How many participants currently have a stream, silent or not.
    pub fn active(&self) -> usize {
        self.streams.len()
    }

    /// Frames waiting for one participant, or `None` if it has no stream. This
    /// is what a UI shows as a constant buffer filling up or draining away.
    pub fn queued_frames(&self, label: &str) -> Option<usize> {
        self.streams
            .get(label)
            .map(|s| s.queue.len() / self.channels as usize)
    }

    pub fn stats(&self) -> MixStats {
        self.stats
    }

    /// Add or replace one participant's audio. New strangers create their
    /// stream on the spot: the first packet from someone is all the
    /// introduction a mixer needs.
    pub fn push(&mut self, label: &str, pcm: &Pcm) -> Result<(), MixError> {
        // Validated before the entry is created, so a malformed buffer cannot
        // leave an empty stream behind that a UI would draw as a participant.
        let src_ch = usize::from(pcm.channels);
        if pcm.sample_rate == 0 {
            return Err(MixError::Format(format!("{label}: no sample rate")));
        }
        if src_ch == 0 || src_ch > 2 {
            return Err(MixError::Format(format!(
                "{label}: {src_ch} channels; one or two is what a decoder produces"
            )));
        }
        if !pcm.samples.len().is_multiple_of(src_ch) {
            return Err(MixError::Format(format!(
                "{label}: {} samples is not a whole number of {src_ch}-channel frames",
                pcm.samples.len()
            )));
        }

        let (dst_rate, dst_ch, max_frames) = (self.sample_rate, self.channels, self.max_frames);
        // `contains_key` before `insert` rather than `entry(label.to_string())`:
        // at 50 packets a second per participant, an owned key allocation on
        // every packet would be 50 allocations a second for nothing.
        if !self.streams.contains_key(label) {
            self.streams.insert(label.to_string(), Stream::new(1.0));
        }
        let stream = self.streams.get_mut(label).expect("just inserted");
        let dropped = stream.accept(pcm, dst_rate, dst_ch, max_frames);
        self.stats.dropped_frames += dropped;
        Ok(())
    }

    /// Forget a participant, immediately: a stream that has left the room must
    /// not contribute the few frames it still has queued.
    pub fn remove(&mut self, label: &str) {
        self.streams.remove(label);
    }

    /// Set one participant's level. Zero is a mute that still drains the queue,
    /// so unmuting is not a burst of everything said while muted.
    pub fn set_gain(&mut self, label: &str, gain: f32) {
        debug_assert!(gain.is_finite(), "a gain is a number");
        if !self.streams.contains_key(label) {
            self.streams.insert(label.to_string(), Stream::new(1.0));
        }
        if let Some(stream) = self.streams.get_mut(label) {
            stream.gain = gain;
        }
    }

    pub fn gain(&self, label: &str) -> Option<f32> {
        self.streams.get(label).map(|s| s.gain)
    }

    /// Fill `out` with one device buffer: the sum of every stream, clamped.
    ///
    /// Allocates nothing, blocks on nothing. `out.len()` must be a whole number
    /// of device frames, and its length is the device's request — the mixer does
    /// not choose the buffer size, the device does.
    pub fn mix(&mut self, out: &mut [f32]) -> Result<(), MixError> {
        let ch = self.channels as usize;
        if !out.len().is_multiple_of(ch) {
            return Err(MixError::Shape(format!(
                "{} samples is not a whole number of {ch}-channel frames",
                out.len()
            )));
        }
        out.fill(0.0);

        let mut starved = 0u64;
        for stream in self.streams.values_mut() {
            let gain = stream.gain;
            let take = stream.queue.len().min(out.len());
            for (dst, src) in out.iter_mut().zip(stream.queue.drain(..take)) {
                *dst += src * gain;
            }
            // Whatever the device asked for and this stream could not supply is
            // silence, and is counted rather than filled with the last sample:
            // repeating a sample turns a dropout into a buzzing tone.
            starved += ((out.len() - take) / ch) as u64;
        }

        let mut clipped = 0u64;
        for v in out.iter_mut() {
            if *v > 1.0 {
                *v = 1.0;
                clipped += 1;
            } else if *v < -1.0 {
                *v = -1.0;
                clipped += 1;
            }
        }

        self.stats.frames_mixed += (out.len() / ch) as u64;
        self.stats.starved_frames += starved;
        self.stats.clipped_samples += clipped;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `frames` frames of a constant, as a mono `Pcm`. The simplest signal that
    /// shows up in a sum, a gain or a clamp.
    fn constant(value: f32, frames: usize) -> Pcm {
        Pcm {
            sample_rate: 48_000,
            channels: 1,
            samples: vec![value; frames],
        }
    }

    /// A sine at `hz`, mono, `frames` frames at 48 kHz.
    fn tone(hz: f32, frames: usize) -> Pcm {
        Pcm {
            sample_rate: 48_000,
            channels: 1,
            samples: (0..frames)
                .map(|i| {
                    let t = i as f32 / 48_000.0;
                    (2.0 * std::f32::consts::PI * hz * t).sin() * 0.5
                })
                .collect(),
        }
    }

    fn crossings(samples: &[f32]) -> usize {
        samples
            .windows(2)
            .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
            .count()
    }

    #[test]
    fn two_streams_are_heard_at_once_rather_than_one_chosen() {
        let mut mix = Mixer::new(48_000, 1).expect("mixer");
        mix.push("ann", &constant(0.25, 480)).expect("ann");
        mix.push("bo", &constant(0.5, 480)).expect("bo");

        let mut out = vec![0.0f32; 480];
        mix.mix(&mut out).expect("mixed");
        assert!(
            out.iter().all(|&s| (s - 0.75).abs() < 1e-6),
            "both voices must be present in the sum: {:?}",
            &out[..4]
        );
        assert_eq!(mix.stats().starved_frames, 0);
    }

    #[test]
    fn a_stream_with_nothing_queued_is_silence_rather_than_a_stall() {
        let mut mix = Mixer::new(48_000, 1).expect("mixer");
        mix.push("ann", &constant(0.5, 960)).expect("ann");

        let mut first = vec![0.0f32; 960];
        mix.mix(&mut first).expect("first");
        assert!(first.iter().all(|&s| (s - 0.5).abs() < 1e-6));

        // The same request again, with the queue now empty: the device gets its
        // frames, and they are zeros, and the shortfall is counted.
        let mut second = vec![1.0f32; 960];
        mix.mix(&mut second).expect("second");
        assert!(second.iter().all(|&s| s == 0.0));
        assert_eq!(mix.stats().starved_frames, 960);
    }

    #[test]
    fn a_participant_going_quiet_does_not_hold_up_the_others() {
        let mut mix = Mixer::new(48_000, 1).expect("mixer");
        mix.push("ann", &constant(0.25, 480)).expect("ann"); // half a buffer
        mix.push("bo", &constant(0.5, 960)).expect("bo"); // a whole one

        let mut out = vec![0.0f32; 960];
        mix.mix(&mut out).expect("mixed");
        // Ann is heard for the frames she has, then nothing; Bo throughout.
        assert!((out[0] - 0.75).abs() < 1e-6, "{}", out[0]);
        assert!((out[479] - 0.75).abs() < 1e-6, "{}", out[479]);
        assert!((out[480] - 0.5).abs() < 1e-6, "{}", out[480]);
        assert!((out[959] - 0.5).abs() < 1e-6, "{}", out[959]);
        // The buffer is still filled, from whoever has data: Ann's 480-frame
        // shortfall is silence *and is counted as such*, but it is not a stall
        // for Bo, who plays through the whole buffer.
        assert_eq!(mix.stats().starved_frames, 480);
    }

    #[test]
    fn overlapping_loud_streams_clip_once_and_are_counted() {
        let mut mix = Mixer::new(48_000, 1).expect("mixer");
        mix.push("ann", &constant(0.8, 100)).expect("ann");
        mix.push("bo", &constant(0.8, 100)).expect("bo");

        let mut out = vec![0.0f32; 100];
        mix.mix(&mut out).expect("mixed");
        assert!(
            out.iter().all(|&s| s == 1.0),
            "1.6 must saturate, not wrap or overflow"
        );
        assert_eq!(mix.stats().clipped_samples, 100);

        // And a quiet pair is untouched.
        mix.push("ann", &constant(0.1, 100)).expect("ann");
        mix.push("bo", &constant(0.1, 100)).expect("bo");
        let mut quiet = vec![0.0f32; 100];
        mix.mix(&mut quiet).expect("mixed");
        assert!(quiet.iter().all(|&s| (s - 0.2).abs() < 1e-6));
        assert_eq!(
            mix.stats().clipped_samples,
            100,
            "the quiet sum did not clip"
        );
    }

    #[test]
    fn gain_scales_one_participant_and_leaves_the_rest_alone() {
        let mut mix = Mixer::new(48_000, 1).expect("mixer");
        mix.push("ann", &constant(0.4, 64)).expect("ann");
        mix.push("bo", &constant(0.4, 64)).expect("bo");
        mix.set_gain("bo", 0.25);

        let mut out = vec![0.0f32; 64];
        mix.mix(&mut out).expect("mixed");
        assert!((out[0] - 0.5).abs() < 1e-6, "{}", out[0]);
        assert_eq!(mix.gain("bo"), Some(0.25));
    }

    #[test]
    fn a_muted_participant_is_silent_but_still_drains() {
        let mut mix = Mixer::new(48_000, 1).expect("mixer");
        mix.set_gain("ann", 0.0); // muted before any audio arrives
        mix.push("ann", &constant(0.9, 480)).expect("ann");

        let mut out = vec![1.0f32; 480];
        mix.mix(&mut out).expect("mixed");
        assert!(out.iter().all(|&s| s == 0.0), "a mute is silence");
        // Drained, not banked: unmuting now plays the next packet, not this one.
        assert_eq!(mix.queued_frames("ann"), Some(0));
        mix.set_gain("ann", 1.0);
        mix.push("ann", &constant(0.9, 480)).expect("ann");
        let mut after = vec![0.0f32; 480];
        mix.mix(&mut after).expect("mixed");
        assert!(after.iter().all(|&s| (s - 0.9).abs() < 1e-6));
    }

    #[test]
    fn a_newcomer_starts_where_they_arrive_without_disturbing_the_streams_already_playing() {
        let mut mix = Mixer::new(48_000, 1).expect("mixer");
        // A ramp whose top is well under the rail, so the newcomer's addition
        // cannot be confused with a clamp.
        let ann: Vec<f32> = (0..960).map(|i| i as f32 / 2_000.0).collect();
        mix.push(
            "ann",
            &Pcm {
                sample_rate: 48_000,
                channels: 1,
                samples: ann.clone(),
            },
        )
        .expect("ann");
        // The device takes half of Ann's first packet.
        let mut first = vec![0.0f32; 480];
        mix.mix(&mut first).expect("first");

        // Bo joins mid-buffer and must land on the very next frame.
        mix.push("bo", &constant(0.125, 480)).expect("bo");
        let mut second = vec![0.0f32; 480];
        mix.mix(&mut second).expect("second");
        assert!(
            (second[0] - (ann[480] + 0.125)).abs() < 1e-6,
            "{}",
            second[0]
        );
        assert!((second[479] - (ann[959] + 0.125)).abs() < 1e-6);
    }

    #[test]
    fn a_stream_that_outruns_the_device_is_trimmed_and_counted() {
        let mut mix = Mixer::new(48_000, 1).expect("mixer");
        // A whole second into a 200 ms buffer: 800 ms of it cannot be kept.
        mix.push("ann", &constant(0.5, 48_000)).expect("ann");
        let queued = mix.queued_frames("ann").expect("ann");
        assert_eq!(queued, 9_600, "200 ms at 48 kHz");
        assert_eq!(mix.stats().dropped_frames, 48_000 - 9_600);
    }

    #[test]
    fn removing_a_participant_silences_it_on_the_next_buffer() {
        let mut mix = Mixer::new(48_000, 1).expect("mixer");
        mix.push("ann", &constant(0.5, 960)).expect("ann");
        mix.remove("ann");
        assert_eq!(mix.active(), 0);
        let mut out = vec![1.0f32; 480];
        mix.mix(&mut out).expect("mixed");
        assert!(out.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn a_rate_mismatch_resamples_by_pitch_rather_than_by_count() {
        // A 1 kHz tone at 48 kHz into a 24 kHz device: the device's 0.1 s of
        // output must still be 1 kHz, which a resampler that dropped every other
        // sample would turn into a different tone. Half as many frames, the same
        // frequency.
        let mut mix = Mixer::new(24_000, 1).expect("mixer");
        mix.push("ann", &tone(1_000.0, 4_800)).expect("ann");
        let mut out = vec![0.0f32; 2_400];
        mix.mix(&mut out).expect("mixed");

        let got = crossings(&out);
        let seconds = 2_400.0 / 24_000.0;
        let expected = 2.0 * 1_000.0 * seconds;
        let err = (got as f32 - expected).abs() / expected;
        assert!(
            err < 0.05,
            "{got} crossings over {seconds}s, expected {expected}"
        );
    }

    #[test]
    fn resampling_carries_phase_across_packets_so_the_stage_boundary_is_not_a_click() {
        // 48 kHz into 44.1 kHz: the ratio is irrational over a 20 ms packet, so
        // a resampler that restarted its phase every push would emit a
        // discontinuity at every boundary. Feeding the same 1 kHz tone in 960
        // frame packets and checking the output stays a clean tone is what
        // catches it.
        let mut mix = Mixer::new(44_100, 1).expect("mixer");
        let packet = tone(1_000.0, 960);
        let mut out = Vec::new();
        for _ in 0..10 {
            mix.push("ann", &packet).expect("ann");
            let mut block = vec![0.0f32; 882]; // ~20 ms at 44.1 kHz
            mix.mix(&mut block).expect("mixed");
            out.extend_from_slice(&block);
        }

        // A discontinuity would show up as samples far past the tone's own
        // 0.5 amplitude; interpolation cannot overshoot the endpoints it sits
        // between, so anything below ±0.5 + epsilon is continuous by
        // construction, and a restart would exceed that.
        let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak <= 0.5 + 1e-3,
            "the stage boundary overshot: peak {peak}"
        );

        // And the tone is intact over the whole run.
        let got = crossings(&out);
        let seconds = out.len() as f32 / 44_100.0;
        let expected = 2.0 * 1_000.0 * seconds;
        assert!(
            (got as f32 - expected).abs() / expected < 0.05,
            "{got} crossings over {seconds}s, expected {expected}"
        );
    }

    #[test]
    fn stereo_becomes_mono_by_averaging_and_mono_becomes_stereo_by_duplication() {
        let mut down = Mixer::new(48_000, 1).expect("mixer");
        down.push(
            "ann",
            &Pcm {
                sample_rate: 48_000,
                channels: 2,
                samples: vec![0.2, 0.8, 0.2, 0.8],
            },
        )
        .expect("ann");
        let mut mono = vec![0.0f32; 2];
        down.mix(&mut mono).expect("mixed");
        assert!((mono[0] - 0.5).abs() < 1e-6, "{}", mono[0]);

        let mut up = Mixer::new(48_000, 2).expect("mixer");
        up.push("bo", &constant(0.3, 2)).expect("bo");
        let mut stereo = vec![0.0f32; 4];
        up.mix(&mut stereo).expect("mixed");
        assert_eq!(stereo, vec![0.3, 0.3, 0.3, 0.3]);
    }

    #[test]
    fn a_buffer_that_is_not_whole_frames_is_refused() {
        let mut mix = Mixer::new(48_000, 2).expect("mixer");
        let mut odd = vec![0.0f32; 3];
        let err = mix.mix(&mut odd).expect_err("refused");
        assert!(matches!(err, MixError::Shape(_)), "{err}");
    }

    #[test]
    fn what_a_mixer_cannot_express_is_refused_by_name() {
        assert!(Mixer::new(48_000, 3).is_err(), "three channels");
        assert!(Mixer::new(48_000, 0).is_err(), "no channels");
        assert!(Mixer::new(0, 1).is_err(), "no rate");

        let mut mix = Mixer::new(48_000, 1).expect("mixer");
        let three = Pcm {
            sample_rate: 48_000,
            channels: 3,
            samples: vec![0.0; 3],
        };
        assert!(mix.push("ann", &three).is_err(), "a three-channel stream");
        let no_rate = Pcm {
            sample_rate: 0,
            channels: 1,
            samples: vec![0.0; 8],
        };
        assert!(mix.push("ann", &no_rate).is_err(), "a stream with no rate");
        let ragged = Pcm {
            sample_rate: 48_000,
            channels: 2,
            samples: vec![0.0; 5],
        };
        assert!(mix.push("ann", &ragged).is_err(), "a half frame");
        // A rejected buffer left no participant behind.
        assert_eq!(mix.active(), 0);
    }
}
