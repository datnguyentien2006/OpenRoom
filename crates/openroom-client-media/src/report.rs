//! What the client decoded, split by the path the work took.
//!
//! M2's gate is "a decode report split by software and hardware", and the split
//! is the whole point: a milestone that added a platform decoder has to show
//! what fraction of frames it actually took, or "we have a hardware path" is a
//! claim with no evidence behind it. [`DecodePath`] is the split as a type; this
//! is the split as numbers.
//!
//! Two rules make the numbers readable:
//!
//! - **Units, frames and errors are three different things.** One access unit
//!   does not always produce one picture (a parameter set produces none) and a
//!   unit that is refused produces none either. Folding those into one counter
//!   would make "the decoder is a frame behind" indistinguishable from "the
//!   stream is broken", so [`PathCounts`] keeps them apart and
//!   `units = frames + errors + (units that carried no picture)`.
//! - **A guess is not counted.** The caller passes the path the decoder reported
//!   for the unit it just decoded, so the report cannot drift from the decoder's
//!   own answer, and a stream whose path changed mid-call (a fallback) is
//!   counted on both sides in the proportion it really ran.
//!
//! Where the numbers go is the milestone after this: the meeting screen shows
//! them, and a session logs them. Nothing here talks to a UI or a socket — it is
//! a value, so it is testable without either, and serialisable so that whoever
//! publishes it does not have to invent a second shape.

use std::fmt;

use crate::audio::AudioError;
use crate::decode::{DecodeError, DecodePath};
use crate::frame::YuvFrame;

/// What one decode path did. `units` is attempts, `frames` is pictures, and
/// `errors` are attempts the decoder refused; `units - frames - errors` is the
/// access units that carried no picture (parameter sets, redundant slices).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PathCounts {
    pub units: u64,
    pub frames: u64,
    pub errors: u64,
}

impl PathCounts {
    pub fn no_picture_units(&self) -> u64 {
        self.units.saturating_sub(self.frames + self.errors)
    }
}

/// The client's decode accounting, per codec and per path.
///
/// Small and `Copy` on purpose: a stats snapshot is taken by value and sent to
/// the UI, so the media thread never lends out its counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeReport {
    /// Indexed by [`DecodePath::index`].
    pub video: [PathCounts; 2],
    pub audio: [PathCounts; 2],
    /// Transport discontinuities seen. Video and audio are counted together
    /// because a gap is a gap; the *consequence* differs, and that is the next
    /// counter.
    pub gaps: u64,
    /// Keyframes asked of a publisher after a gap. Video only: audio has no
    /// reference frame to lose, so a gap there is never answered with a PLI.
    pub keyframe_requests: u64,
    /// Video access units dropped before the decoder by the pre-IDR gate: a
    /// slot that has not yet decoded a picture since it (re)started discards
    /// non-IDR units instead of handing a decoder with no reference chain a
    /// delta it cannot use. Kept apart from `units` and `errors` because these
    /// units never reached a decoder.
    pub pre_idr_dropped: u64,
}

impl DecodeReport {
    pub fn video_on(&self, path: DecodePath) -> PathCounts {
        self.video[path.index()]
    }

    pub fn audio_on(&self, path: DecodePath) -> PathCounts {
        self.audio[path.index()]
    }

    pub fn video_frames(&self) -> u64 {
        self.video.iter().map(|c| c.frames).sum()
    }

    pub fn audio_frames(&self) -> u64 {
        self.audio.iter().map(|c| c.frames).sum()
    }

    /// Decoded pictures, both codecs.
    pub fn frames(&self) -> u64 {
        self.video_frames() + self.audio_frames()
    }

    pub fn calls(&self) -> u64 {
        self.video.iter().map(|c| c.units).sum::<u64>()
            + self.audio.iter().map(|c| c.units).sum::<u64>()
    }

    pub fn video_errors(&self) -> u64 {
        self.video.iter().map(|c| c.errors).sum()
    }

    pub fn audio_errors(&self) -> u64 {
        self.audio.iter().map(|c| c.errors).sum()
    }

    pub fn hardware_frames(&self) -> u64 {
        self.video_on(DecodePath::Hardware).frames + self.audio_on(DecodePath::Hardware).frames
    }

    /// The fraction of decoded pictures that took a hardware path, `0.0` when
    /// nothing has been decoded yet.
    ///
    /// This is the number the milestone is judged on. It is `0.0` today for the
    /// honest reason that no hardware decoder exists yet
    /// ([`crate::decode::OpenH264`] reports `Software`), and it is what a
    /// platform decoder will have to move.
    pub fn hardware_share(&self) -> f64 {
        let total = self.frames();
        if total == 0 {
            0.0
        } else {
            self.hardware_frames() as f64 / total as f64
        }
    }

    /// Record one video decode attempt, passing the picture through.
    ///
    /// The `Result` is taken by value and the `Option` returned so the call site
    /// is one line and the frame is moved, not copied:
    /// `let frame = report.record_video(dec.path(), dec.decode(&au));`
    pub fn record_video(
        &mut self,
        path: DecodePath,
        out: Result<Option<YuvFrame>, DecodeError>,
    ) -> Option<YuvFrame> {
        let counts = &mut self.video[path.index()];
        counts.units += 1;
        match out {
            Ok(Some(frame)) => {
                counts.frames += 1;
                Some(frame)
            }
            // A unit that carried no picture is neither a frame nor an error —
            // the decoder is allowed to be one unit behind.
            Ok(None) => None,
            Err(_) => {
                counts.errors += 1;
                None
            }
        }
    }

    /// Record one audio decode attempt, returning the frames per channel the
    /// packet produced. An error produces none.
    pub fn record_audio(
        &mut self,
        path: DecodePath,
        out: Result<usize, AudioError>,
    ) -> Option<usize> {
        let counts = &mut self.audio[path.index()];
        counts.units += 1;
        match out {
            Ok(frames) => {
                counts.frames += 1;
                Some(frames)
            }
            Err(_) => {
                counts.errors += 1;
                None
            }
        }
    }

    /// A transport gap: the sequence numbers had a hole before this unit.
    pub fn note_gap(&mut self) {
        self.gaps += 1;
    }

    /// A keyframe actually asked of a publisher, which the session throttles —
    /// so this counts requests made, not gaps seen.
    pub fn note_keyframe_request(&mut self) {
        self.keyframe_requests += 1;
    }

    /// The report as a JSON object, for whatever publishes it.
    ///
    /// Hand-built rather than derived: the numbers are the report's whole
    /// meaning, and a field renamed here should be a deliberate change to the
    /// published shape, not a side effect of renaming a struct field.
    pub fn to_json(&self) -> serde_json::Value {
        let counts = |c: &PathCounts| serde_json::json!({ "units": c.units, "frames": c.frames, "errors": c.errors });
        serde_json::json!({
            "video": {
                "software": counts(&self.video_on(DecodePath::Software)),
                "hardware": counts(&self.video_on(DecodePath::Hardware)),
            },
            "audio": {
                "software": counts(&self.audio_on(DecodePath::Software)),
                "hardware": counts(&self.audio_on(DecodePath::Hardware)),
            },
            "gaps": self.gaps,
            "keyframe_requests": self.keyframe_requests,
            "pre_idr_dropped": self.pre_idr_dropped,
            "hardware_share": self.hardware_share(),
        })
    }
}

impl fmt::Display for DecodeReport {
    /// One line, for a log or a stats label.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "video {}f/{}u ({} hw, {} err), audio {}f/{}u ({} hw, {} err), \
             {} gaps, {} plis, {} pre-idr dropped, {:.0}% hardware",
            self.video_frames(),
            self.video.iter().map(|c| c.units).sum::<u64>(),
            self.video_on(DecodePath::Hardware).frames,
            self.video_errors(),
            self.audio_frames(),
            self.audio.iter().map(|c| c.units).sum::<u64>(),
            self.audio_on(DecodePath::Hardware).frames,
            self.audio_errors(),
            self.gaps,
            self.keyframe_requests,
            self.pre_idr_dropped,
            self.hardware_share() * 100.0,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture() -> YuvFrame {
        YuvFrame::black(4, 4)
    }

    #[test]
    fn an_empty_report_claims_nothing_and_divides_by_nothing() {
        let r = DecodeReport::default();
        assert_eq!(r.frames(), 0);
        assert_eq!(r.calls(), 0);
        // The one division in the type: no frames must not be a NaN.
        assert_eq!(r.hardware_share(), 0.0);
        assert_eq!(r.to_json()["video"]["software"]["frames"], 0);
    }

    #[test]
    fn a_software_picture_is_counted_on_the_software_path() {
        let mut r = DecodeReport::default();
        let out = r.record_video(DecodePath::Software, Ok(Some(picture())));
        assert!(out.is_some(), "the picture passes through");
        assert_eq!(
            r.video_on(DecodePath::Software),
            PathCounts {
                units: 1,
                frames: 1,
                errors: 0
            }
        );
        assert_eq!(r.video_on(DecodePath::Hardware), PathCounts::default());
        assert_eq!(r.hardware_share(), 0.0);
    }

    #[test]
    fn a_unit_with_no_picture_is_neither_a_frame_nor_an_error() {
        // A parameter-set-only unit: the decoder is one unit behind, which is
        // normal and must not read as a fault.
        let mut r = DecodeReport::default();
        assert!(r.record_video(DecodePath::Software, Ok(None)).is_none());
        let c = r.video_on(DecodePath::Software);
        assert_eq!(c.units, 1);
        assert_eq!(c.frames, 0);
        assert_eq!(c.errors, 0);
        assert_eq!(c.no_picture_units(), 1);
    }

    #[test]
    fn a_refused_unit_is_an_error_and_not_a_frame() {
        let mut r = DecodeReport::default();
        let out = r.record_video(
            DecodePath::Software,
            Err(DecodeError::Bitstream("truncated".into())),
        );
        assert!(out.is_none());
        assert_eq!(r.video_errors(), 1);
        assert_eq!(r.video_frames(), 0);
        assert_eq!(r.video_on(DecodePath::Software).units, 1);
    }

    #[test]
    fn the_split_counts_a_hardware_frame_where_a_hardware_path_would_report_one() {
        // No hardware decoder exists yet, but the report must already be able to
        // say what a split looks like — that is what makes "we added a hardware
        // path" checkable rather than assertable.
        let mut r = DecodeReport::default();
        for _ in 0..3 {
            r.record_video(DecodePath::Software, Ok(Some(picture())));
        }
        r.record_video(DecodePath::Hardware, Ok(Some(picture())));
        assert_eq!(r.video_frames(), 4);
        assert_eq!(r.hardware_frames(), 1);
        assert!((r.hardware_share() - 0.25).abs() < 1e-12);
    }

    #[test]
    fn audio_and_video_are_kept_apart_and_together() {
        let mut r = DecodeReport::default();
        r.record_audio(DecodePath::Software, Ok(960));
        r.record_audio(DecodePath::Software, Ok(960));
        r.record_audio(DecodePath::Software, Err(AudioError::Packet("junk".into())));
        r.record_video(DecodePath::Software, Ok(Some(picture())));

        assert_eq!(r.audio_frames(), 2);
        assert_eq!(r.audio_errors(), 1);
        assert_eq!(r.video_frames(), 1);
        // `frames()` is both codecs; the share is over both.
        assert_eq!(r.frames(), 3);
        assert_eq!(r.calls(), 4);
    }

    #[test]
    fn gaps_and_keyframe_requests_are_counted_as_they_happen_not_inferred() {
        let mut r = DecodeReport::default();
        // Three gaps, but the session throttles PLIs, so only one was sent.
        // Inferring requests from gaps would report three.
        for _ in 0..3 {
            r.note_gap();
        }
        r.note_keyframe_request();
        assert_eq!(r.gaps, 3);
        assert_eq!(r.keyframe_requests, 1);
    }

    #[test]
    fn the_published_shape_names_every_number_and_the_share() {
        let mut r = DecodeReport::default();
        r.record_video(DecodePath::Software, Ok(Some(picture())));
        r.record_audio(DecodePath::Software, Ok(960));
        r.note_gap();
        let j = r.to_json();
        assert_eq!(j["video"]["software"]["frames"], 1);
        assert_eq!(j["video"]["hardware"]["frames"], 0);
        assert_eq!(j["audio"]["software"]["frames"], 1);
        assert_eq!(j["gaps"], 1);
        assert_eq!(j["keyframe_requests"], 0);
        assert_eq!(j["pre_idr_dropped"], 0);
        assert_eq!(j["hardware_share"], 0.0);
    }

    #[test]
    fn pre_idr_drops_are_published_and_survive_a_decode_attempt() {
        // Pre-IDR drops are counted apart from the decode paths: the counter
        // is not touched by `record_video`, so a slot that drops P-frames and
        // later decodes a picture reports both numbers honestly.
        let mut r = DecodeReport::default();
        r.pre_idr_dropped += 7;
        let _ = r.record_video(DecodePath::Software, Ok(Some(picture())));
        let _ = r.record_video(DecodePath::Software, Ok(None));
        assert_eq!(r.pre_idr_dropped, 7);
        assert_eq!(r.to_json()["pre_idr_dropped"], 7);
        assert!(r.to_string().contains("7 pre-idr dropped"), "{r}");
    }

    #[test]
    fn the_one_line_form_carries_both_codecs_and_the_share() {
        let mut r = DecodeReport::default();
        r.record_video(DecodePath::Software, Ok(Some(picture())));
        r.record_audio(DecodePath::Software, Ok(960));
        let line = r.to_string();
        assert!(line.contains("video 1f/1u"), "{line}");
        assert!(line.contains("audio 1f/1u"), "{line}");
        assert!(line.contains("0% hardware"), "{line}");
    }
}
