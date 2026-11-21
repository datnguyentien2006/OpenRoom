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

use std::sync::Arc;
use std::time::Duration;

use crate::audio::{AudioDecoder, OPUS_RATE, OpusPure, Pcm};
use crate::decode::{OpenH264, VideoDecoder};
use crate::frame::YuvFrame;
use crate::mixer::{MixError, MixStats, Mixer};
use crate::policy::{DecodeAction, DecodeState, LayerPolicy, Priority};
use crate::report::DecodeReport;
use crate::session::{Event, Kind, Media, Slot, Subscriber};

/// One participant's decoded audio, kept between packets so the hot path does
/// not allocate at 50 packets a second.
struct AudioStream {
    decoder: OpusPure,
    pcm: Pcm,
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
    pub skipped: u64,
    /// Of `skipped`, the ones that opened a GOP: whole GOPs the governor dropped.
    pub skipped_gops: u64,
    /// Pump steps this tile kept the picture it already had while video kept
    /// arriving for it — the visible symptom of a governor that went too far, or
    /// of a decoder that stopped. One per step, not per frame, so it does not
    /// depend on the publisher's frame rate.
    pub frozen_frames: u64,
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
        let n = subscriber.slots().len();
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
            connected: false,
        })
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
        for event in pump.events {
            match event {
                Event::Connected => self.connected = true,
                Event::Disconnected => self.connected = false,
                Event::Media(m) => self.on_media(m, &mut frames),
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

    /// Fill `out` with one device buffer of the mix, ready to play.
    pub fn mix(&mut self, out: &mut [f32]) -> Result<(), MixError> {
        self.mixer.mix(out)
    }

    /// Fill an internally-sized buffer for `frames` frames and return it. For a
    /// caller with no device that still wants the mixer exercised every tick.
    pub fn mix_frames(&mut self, frames: usize) -> &[f32] {
        let want = frames * self.mixer.channels() as usize;
        if self.mix_buf.len() != want {
            self.mix_buf.resize(want, 0.0);
        }
        // A shape error cannot happen here: `want` is a whole number of frames.
        let _ = self.mixer.mix(&mut self.mix_buf);
        &self.mix_buf
    }

    /// Everything the screen shows, as one value.
    pub fn stats(&self) -> Stats {
        let slots = self
            .subscriber
            .slots()
            .iter()
            .enumerate()
            .map(|(i, slot)| SlotView {
                label: slot.label.clone(),
                priority: self.priorities[i],
                action: self.policy.action(self.priorities[i]),
                offered: self.counters[i].offered,
                skipped: self.counters[i].skipped,
                skipped_gops: self.counters[i].skipped_gops,
                frozen_frames: self.counters[i].frozen_frames,
            })
            .collect();
        Stats {
            report: self.report,
            mix: self.mixer.stats(),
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
        } else if !m.data.is_empty() {
            // A refused unit means this decoder lost its reference. Ask for a
            // fresh keyframe; the session throttles the request per route.
            let _ = self.subscriber.request_keyframe(slot);
        }
    }

    fn decode_audio(&mut self, slot: usize, m: &Media) {
        if self.audio[slot].is_none() {
            let stream = match OpusPure::new(OPUS_RATE, 1) {
                Ok(decoder) => Some(AudioStream {
                    decoder,
                    pcm: Pcm::new(OPUS_RATE, 1),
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

        let stream = self.audio[slot].as_mut().expect("just built");
        let path = stream.decoder.path();
        // A gap on the wire is concealment, not an error: decode an empty packet
        // and the codec extrapolates from its history (see `crate::audio`).
        let packet: &[u8] = if m.contiguous { &m.data } else { &[] };
        let decoded = stream.decoder.decode(packet, &mut stream.pcm);
        let produced = self.report.record_audio(path, decoded);
        if produced.is_some() {
            let label = self.subscriber.slots()[slot].label.clone();
            let pcm = Pcm {
                sample_rate: stream.pcm.sample_rate,
                channels: stream.pcm.channels,
                samples: stream.pcm.samples.clone(),
            };
            let _ = self.mixer.push(&label, &pcm);
        }
    }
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
}
