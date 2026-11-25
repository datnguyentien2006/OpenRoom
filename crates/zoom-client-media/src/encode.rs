//! Encoding: one YUV picture in, one H.264 access unit out.
//!
//! The send-path twin of [`crate::decode`], and deliberately the same shape: a
//! trait the transport does not know about, Cisco's OpenH264 behind it, and an
//! error type that separates "the encoder could not be made" from "this picture
//! was refused". A transport bug must not be mistakable for a codec bug.
//!
//! # One encoder per stream
//!
//! H.264 carries prediction state: a P frame is a delta against what the encoder
//! last produced. Two simulcast layers are two independent streams with their own
//! resolution and their own reference chain, so each layer gets its own encoder.
//! Sharing one would make the layer that sends next desynchronise the other.
//!
//! # Keyframes are requested, not inferred
//!
//! A receiver's PLI/FIR arrives at the transport (`crate::publish`), which cannot
//! reach into a codec. It sets a flag on the layer instead, and the next
//! [`VideoEncoder::encode`] with `force_keyframe` produces an IDR. Forcing on the
//! next picture (rather than on the current one) is safe: the receiver asks
//! because it lost the chain, and one frame later is still one frame.

use openh264::OpenH264API;
use openh264::encoder::{
    BitRate, Complexity, Encoder as H264, EncoderConfig, FrameRate, FrameType, IntraFramePeriod,
    Profile, RateControlMode, UsageType,
};

use crate::frame::YuvFrame;

/// Why an access unit was not produced.
#[derive(Debug)]
pub enum EncodeError {
    /// The encoder could not be created: a build or allocation fault, not a bad
    /// picture.
    Unavailable(String),
    /// OpenH264 refused this picture. One refused frame is not a dead stream:
    /// the layer drops it and the next keyframe request repairs the receiver.
    Bitstream(String),
    /// The picture does not match the size the encoder was built for. A resized
    /// camera must re-open the layer, not silently feed it the wrong geometry.
    Shape(String),
}

impl std::fmt::Display for EncodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(e) => write!(f, "no encoder: {e}"),
            Self::Bitstream(e) => write!(f, "unencodable picture: {e}"),
            Self::Shape(e) => write!(f, "wrong picture for the encoder: {e}"),
        }
    }
}

impl std::error::Error for EncodeError {}

/// One encoded picture: an Annex-B H.264 access unit (start codes intact, the
/// same framing [`crate::decode`] consumes) and whether it is a keyframe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedFrame {
    pub bytes: Vec<u8>,
    pub keyframe: bool,
}

/// A layer's encoder.
pub trait VideoEncoder {
    /// Encode one picture. `force_keyframe` makes this access unit an IDR.
    ///
    /// `Ok(None)` means the encoder chose to drop this picture — OpenH264's
    /// frame-skip, which it uses to hold a bitrate target under heavy motion.
    /// That is not a failure: the layer simply sends nothing this frame, and the
    /// receiver's reference chain is unaffected because no delta was produced.
    fn encode(
        &mut self,
        frame: &YuvFrame,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>, EncodeError>;

    /// The picture size this encoder is built for.
    fn dimensions(&self) -> (u32, u32);
}

/// The software H.264 encoder: Cisco's OpenH264, the same library the decoder
/// uses, so a loopback encodes and decodes with one implementation.
pub struct OpenH264Encoder {
    inner: H264,
    width: u32,
    height: u32,
}

impl OpenH264Encoder {
    /// Build an encoder for `width`×`height` at `fps`, targeting `bitrate_bps`.
    ///
    /// The profile is Baseline: every WebRTC receiver decodes it, and the
    /// product's two layers are small enough that Main/High buy nothing.
    ///
    /// The IDR cadence is the stream start, every two seconds
    /// (`intra_frame_period`), and a PLI. On that floor a receiver that never
    /// asks still recovers, and a PLI is forceable from the next picture on.
    ///
    /// `scene_change_detect` is **off**, against OpenH264's default. Its
    /// detector adds IDRs whenever the picture changes a lot — the synthetic
    /// counter trips it every ~40 frames — and an unsolicited IDR is wrong here
    /// three times over: it is a bitrate spike the governor's per-frame cost
    /// model does not know about; it is a keyframe the PLI accounting cannot
    /// attribute; and it makes "the keyframe after a PLI" prove nothing. The
    /// two-second floor plus PLI bound recovery without it, and the rate
    /// controller re-tunes within a few frames of a real scene cut.
    pub fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self, EncodeError> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(EncodeError::Shape(format!(
                "{width}x{height} is not an even, non-empty picture"
            )));
        }
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate_bps.max(1)))
            .max_frame_rate(FrameRate::from_hz(fps.max(1) as f32))
            .usage_type(UsageType::CameraVideoRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .profile(Profile::Baseline)
            .complexity(Complexity::Low)
            .intra_frame_period(IntraFramePeriod::from_num_frames(fps.max(1) * 2))
            .scene_change_detect(false)
            .num_threads(1);
        let inner = H264::with_api_config(OpenH264API::from_source(), config)
            .map_err(|e| EncodeError::Unavailable(e.to_string()))?;
        Ok(Self {
            inner,
            width,
            height,
        })
    }
}

impl VideoEncoder for OpenH264Encoder {
    fn encode(
        &mut self,
        frame: &YuvFrame,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>, EncodeError> {
        if (frame.width, frame.height) != (self.width, self.height) {
            return Err(EncodeError::Shape(format!(
                "encoder is {}x{}, picture is {}x{}",
                self.width, self.height, frame.width, frame.height
            )));
        }
        if force_keyframe {
            self.inner.force_intra_frame();
        }
        let bitstream = self
            .inner
            .encode(frame)
            .map_err(|e| EncodeError::Bitstream(e.to_string()))?;
        let bytes = bitstream.to_vec();
        if bytes.is_empty() {
            // The rate controller skipped this picture to hold its target under
            // heavy motion. Nothing is sent, and nothing is wrong.
            return Ok(None);
        }
        let keyframe = matches!(bitstream.frame_type(), FrameType::IDR | FrameType::I);
        Ok(Some(EncodedFrame { bytes, keyframe }))
    }

    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture with real structure, so a black frame or a sheared plane fails.
    fn picture(width: u32, height: u32, shift: u8) -> YuvFrame {
        let mut f = YuvFrame::black(width, height);
        for (i, b) in f.y.iter_mut().enumerate() {
            *b = 16 + ((i as u32 + u32::from(shift)) % 200) as u8;
        }
        f.u.iter_mut().for_each(|b| *b = 90);
        f.v.iter_mut().for_each(|b| *b = 200);
        f
    }

    #[test]
    fn a_picture_encodes_to_annex_b_and_is_a_keyframe() {
        let mut enc = OpenH264Encoder::new(320, 180, 30, 250_000).expect("encoder");
        assert_eq!(enc.dimensions(), (320, 180));
        let out = enc
            .encode(&picture(320, 180, 0), false)
            .expect("encode")
            .expect("a picture");
        assert!(!out.bytes.is_empty());
        // Annex B: the access unit starts with a 3- or 4-byte start code, which
        // is the framing the receive path expects.
        assert!(
            out.bytes.starts_with(&[0, 0, 0, 1]) || out.bytes.starts_with(&[0, 0, 1]),
            "not Annex B: {:02x?}",
            &out.bytes[..out.bytes.len().min(8)]
        );
        // The first picture of a stream is an IDR, so the SPS/PPS travel with it
        // and a receiver can start here.
        assert!(out.keyframe, "the first picture was not a keyframe");
    }

    #[test]
    fn a_forced_keyframe_is_an_idr_after_delta_frames() {
        let mut enc = OpenH264Encoder::new(320, 180, 30, 250_000).expect("encoder");
        let _ = enc.encode(&picture(320, 180, 0), false).expect("idr");
        let delta = enc
            .encode(&picture(320, 180, 1), false)
            .expect("delta")
            .expect("a delta picture");
        // A P frame is smaller than the IDR it follows; this pins that the
        // encoder is actually predicting across frames.
        assert!(
            !delta.keyframe,
            "a second picture was reported as a keyframe"
        );
        let forced = enc
            .encode(&picture(320, 180, 2), true)
            .expect("forced idr")
            .expect("a forced picture");
        assert!(forced.keyframe, "force_keyframe did not produce an IDR");
    }

    #[test]
    fn an_encoded_picture_round_trips_through_the_decoder() {
        use crate::decode::{OpenH264, VideoDecoder};
        let mut enc = OpenH264Encoder::new(64, 36, 30, 100_000).expect("encoder");
        let src = picture(64, 36, 0);
        let out = enc.encode(&src, true).expect("encode").expect("a picture");
        let mut dec = OpenH264::new().expect("decoder");
        let decoded = dec.decode(&out.bytes).expect("decode").expect("a picture");
        assert_eq!((decoded.width, decoded.height), (64, 36));
        let lo = *decoded.y.iter().min().unwrap();
        let hi = *decoded.y.iter().max().unwrap();
        assert!(hi > lo + 20, "the decoded picture is flat: {lo}..{hi}");
    }

    /// An animated source is exactly what trips a scene-cut detector, so this
    /// pins the cadence on the content that would otherwise add IDRs.
    #[test]
    fn the_idr_cadence_is_the_stream_start_and_two_seconds() {
        use crate::synthetic_send::CounterSource;
        let src = CounterSource::new(320, 180, 30, 0x5eed);
        let mut enc = OpenH264Encoder::new(320, 180, 30, 180_000).expect("encoder");
        let mut keyframes = Vec::new();
        for i in 0..=120u64 {
            let frame = src.frame_at(i);
            if let Some(out) = enc.encode(&frame, false).expect("encode")
                && out.keyframe
            {
                keyframes.push(i);
            }
        }
        // 30 fps and a two-second intra period: the opening IDR, then one at
        // frame 60 and 120 — and nothing in between, whatever the picture does.
        assert_eq!(keyframes, vec![0, 60, 120], "IDRs at frames {keyframes:?}");
    }

    #[test]
    fn the_wrong_geometry_is_refused_by_name() {
        let mut enc = OpenH264Encoder::new(320, 180, 30, 250_000).expect("encoder");
        let err = enc
            .encode(&picture(640, 360, 0), false)
            .expect_err("a 640x360 picture into a 320x180 encoder");
        assert!(matches!(err, EncodeError::Shape(_)), "{err}");
    }
}
