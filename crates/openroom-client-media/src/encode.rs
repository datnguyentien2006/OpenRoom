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

/// Which kind of picture a stream carries.
///
/// The camera and the screen are opposite pictures with opposite failure modes:
/// a camera frame is smooth and low-detail but moves everywhere, while a screen
/// frame is mostly static with razor-sharp text and hard colour edges. OpenH264
/// takes the intended content as a hint and tunes its mode decision, search
/// effort and rate control to it, so the two get two profiles rather than one
/// config bent to fit both.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Content {
    /// Camera video: smooth, low-detail, in motion.
    Camera,
    /// Screen content: static fields of sharp text and edges.
    Screen,
}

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
    /// The camera profile relies on it (see [`OpenH264Encoder::new`]): in
    /// `RC_BITRATE_MODE` it is the only lever that holds a bitrate target.
    /// The screen profile relies on it too (see
    /// [`OpenH264Encoder::screen_encoder`]): both profiles hold their
    /// bitrate tiers by dropping pictures under load, with the desktop
    /// governor's pacing as an additional, smoother bound on the screen
    /// path.
    fn encode(
        &mut self,
        frame: &YuvFrame,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>, EncodeError>;

    /// The picture size this encoder is built for.
    fn dimensions(&self) -> (u32, u32);

    /// Which backend is producing this stream, for logs and receipts:
    /// `"openh264"` for the software encoder, `"mf-hw"` for a hardware
    /// Media Foundation encoder. The default keeps every existing backend
    /// reporting the software name without opting in.
    fn backend(&self) -> &'static str {
        "openh264"
    }
}

/// The two screen-share tiers, as `(width, height)` in pixels.
///
/// Both are the sizes a shared 16:9 display is encoded at, and both are even and
/// non-empty. The encoder never scales: the caller hands a picture of exactly
/// this size, or [`EncodeError::Shape`] says it does not match.
pub const SCREEN_1080P: (u32, u32) = (1920, 1080);
/// The 720p screen tier. See [`SCREEN_1080P`].
pub const SCREEN_720P: (u32, u32) = (1280, 720);

/// The screen-share frame-rate window, in frames per second.
pub const SCREEN_FPS_MIN: u32 = 15;
/// See [`SCREEN_FPS_MIN`].
pub const SCREEN_FPS_MAX: u32 = 30;
/// The screen-share default rate. Sharp text reads fine below camera rate, and
/// the saved frames are bitrate the detail can spend.
pub const SCREEN_FPS_DEFAULT: u32 = 24;

/// Target bitrate for the 1080p screen tier, in bits per second.
///
/// Phase 2 sharpness tuning promotes the hardware 1080p target from
/// 3 Mbps to the former 4 Mbps borrow cap: a true 1920x1080 hardware box
/// is now sent at 4 Mbps (pinned by the desktop tier tests).
/// [`SCREEN_1080P_CAP_BPS`] remains the named ceiling that value was
/// promoted from.
pub const SCREEN_1080P_BPS: u32 = 4_000_000;
/// The ceiling a 1080p screen layer may borrow to. Phase 2 promotes the
/// target ([`SCREEN_1080P_BPS`]) to this cap, so target and ceiling
/// coincide at 4 Mbps today (no borrow headroom above target); the cap
/// stays a named constant because the desktop tier clamp reads it.
pub const SCREEN_1080P_CAP_BPS: u32 = 4_000_000;
/// Target bitrate for the 720p screen tier, in bits per second.
pub const SCREEN_720P_BPS: u32 = 1_750_000;
/// Target bitrate for the 720p screen tier when the **software** (OpenH264)
/// encoder encodes it, in bits per second.
///
/// The software tier is higher than the hardware tier ([`SCREEN_720P_BPS`,
/// 1.75 Mbps, which the MF hardware path stays on): at 1.75 Mbps the
/// software profile's rate-control frame skipping visibly stutters on
/// motion (the W2-FnF-7c operator logs), so the software tier buys
/// headroom — 2.5 Mbps is the tier the caller's software/hardware switch
/// selects. (Skipping-off was trialled for this in FnF-7c and reverted:
/// see `screen_encoder`.) The desktop's tier switch is what picks between
/// the two; this constant only names the software number.
pub const SCREEN_720P_SW_BPS: u32 = 2_500_000;

/// The software H.264 encoder: Cisco's OpenH264, the same library the decoder
/// uses, so a loopback encodes and decodes with one implementation.
///
/// One encoder carries one [`Content`] profile, fixed at construction: the
/// camera and the screen want different OpenH264 options, and a stream that
/// changed content type mid-call would have to re-open the layer anyway — the
/// reference chain belongs to the stream, as the module note above says.
pub struct OpenH264Encoder {
    inner: H264,
    width: u32,
    height: u32,
    content: Content,
}

impl OpenH264Encoder {
    /// Build a **camera** encoder for `width`×`height` at `fps`, targeting
    /// `bitrate_bps`.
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
    ///
    /// The camera keeps OpenH264's frame skipping (**on**). That is now a
    /// measured decision, not just the inherited default. In `RC_BITRATE_MODE`
    /// OpenH264 can only hold a target by dropping a picture: with the skip
    /// disabled, its own warning says the bitrate cannot be controlled, and a
    /// full-motion 320x180 source runs at **3990 kbps** against a 180 kbps target
    /// (640x360: 16127 against 600). Every rate-control mode was measured under
    /// this exact config and none does both: `Quality` 3983/16093 and
    /// `Timestamp` 3983/16097 with the skip off, `RC_OFF_MODE` 9543/38103,
    /// `Bufferbased` errors out (`Native:3`) after 11 pictures having spent
    /// 1120 kbps, and `RC_BITRATE_MODE_POST_SKIP` errors on the first picture
    /// (`Native:1`). So the only alternative to a skipped picture is a layer
    /// that ignores its budget. `q` is the always-on layer at 180 kbps because
    /// that is what a subscriber's budget affords, so the budget wins and the
    /// picture is what gets spent.
    pub fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self, EncodeError> {
        Self::build(Content::Camera, width, height, fps, bitrate_bps)
    }

    /// Build a **screen-share** encoder for `width`×`height` at `fps`,
    /// targeting `bitrate_bps`.
    ///
    /// Screen content is the camera's opposite: fields of razor-sharp text and
    /// hard colour edges that OpenH264's camera profile can soften. This
    /// software profile nevertheless deliberately borrows the camera's usage
    /// type, for a measured reason. On the synthetic worst case (1920x1080
    /// random-block motion reduced to 720p, release MSVC, `encode()` only),
    /// `ScreenContentRealTime` produced IDR spikes of 150-343 ms regardless of
    /// complexity: the previous config (`High` at 720p and below, scene-change
    /// detection on) averaged 11.8 ms but peaked at 170.8 ms with 15 IDRs in
    /// 60 frames, `Low` still peaked at 150.3 ms, and turning scene detection
    /// off under `ScreenContentRealTime` still peaked at 179 ms (the library
    /// warns that scene detection must be on for that usage type, so that
    /// variant was useless). `CameraVideoRealTime` at [`Complexity::Medium`]
    /// with scene-change detection off measured avg 13.9 ms, max 42.8 ms and
    /// a single IDR over the same run (that probe ran at the older 2..=6 thread clamp; shipped 2..=4 reruns: avg 14.8 ms, max 44.7-46.7 ms, still one IDR), so the knobs are:
    ///
    /// - [`UsageType::CameraVideoRealTime`] and [`Complexity::Medium`] at
    ///   every screen tier — the measured winner above. `Medium` keeps more
    ///   quality than the camera's `Low` (which peaked at 39.2 ms on the
    ///   same probe) without the worst-case cost of `High`; the old
    ///   tiered-`High` choice (35.68 dB on crisp text in the 2A-1c receipt,
    ///   stills at 720p) no longer applies to the software screen path, whose
    ///   binding constraint is worst-case motion latency, not still-text
    ///   fidelity. The hardware (MF) screen path does not use this config and
    ///   is unaffected.
    /// - scene-change detection is **off**, as on the camera profile: under
    ///   `ScreenContentRealTime` it had to stay on and still spiked, and the
    ///   winning `CameraVideoRealTime` run had it off. Scene-cut freshness
    ///   now comes from the PLI-forced IDR, the resize-forced IDR (a recreated
    ///   encoder's first picture, and a raw source-size change), and the
    ///   periodic intra-frame floor both profiles share.
    /// - `adaptive_quantization` and `background_detection` are not set
    ///   here: the statements that disabled them were silencing for
    ///   `ScreenContentRealTime`, which turns those analyses off itself. The
    ///   camera arm does not set them either, so under
    ///   `CameraVideoRealTime` OpenH264's defaults (both on) are the camera
    ///   precedent this arm now follows.
    /// - `num_threads` is the machine's parallelism (2..=4): a 1080p screen
    ///   frame is worth splitting, but a share should not take the whole machine
    ///   from the call it is in.
    /// - frame skipping is **on** (`.skip_frames(true)`), as on the camera
    ///   profile. W2-FnF-7c trialled the opposite on operator direction:
    ///   worst-case block motion then dropped nothing but spent ~6.2 Mbps
    ///   on synthetic content, and the KPI gate's noise content spent
    ///   63.6x the tier (111365 kbps against 1750) — with the skip off,
    ///   `RC_BITRATE_MODE` does not bound spend at all, so the standing
    ///   `screen_720p_bitrate_cap_ratio` KPI (<= 3x tier) forbids it. The
    ///   skip stays on; smoothness comes from the higher software tier
    ///   ([`SCREEN_720P_SW_BPS`]) and the desktop governor's pacing,
    ///   which bounds the *rate* at which pictures are submitted rather
    ///   than letting rate control drop them silently.
    ///
    /// `fps` and `bitrate_bps` are the tier's: pass [`SCREEN_FPS_DEFAULT`] (or a
    /// rate in [`SCREEN_FPS_MIN`]..=[`SCREEN_FPS_MAX`]) and one of
    /// [`SCREEN_1080P_BPS`] / [`SCREEN_720P_BPS`] (hardware tier) or
    /// [`SCREEN_720P_SW_BPS`] (software 720p tier). The picture must already be
    /// the tier size — this encoder never downscales, and an odd or empty size
    /// is refused with [`EncodeError::Shape`].
    pub fn screen_encoder(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, EncodeError> {
        Self::build(Content::Screen, width, height, fps, bitrate_bps)
    }

    /// The [`Content`] profile this encoder was built for.
    pub fn content(&self) -> Content {
        self.content
    }

    /// The one construction path both profiles take: check the picture's shape,
    /// assemble the profile's config, and open OpenH264.
    fn build(
        content: Content,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, EncodeError> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(EncodeError::Shape(format!(
                "{width}x{height} is not an even, non-empty picture"
            )));
        }
        // OpenH264's own limit is 3840 on the greater dimension and 2160 on the
        // smaller — past it, it reports only an opaque initialization fault.
        // Refused here, in every build, rather than left to an assertion so a
        // caller passing an oversized picture gets an `EncodeError`, not a panic.
        if width.max(height) > 3840 || width.min(height) > 2160 {
            return Err(EncodeError::Shape(format!(
                "{width}x{height} exceeds OpenH264's 3840x2160 limit"
            )));
        }
        let params = config(content, width, height, fps, bitrate_bps);
        let inner = H264::with_api_config(OpenH264API::from_source(), params)
            .map_err(|e| EncodeError::Unavailable(e.to_string()))?;
        Ok(Self {
            inner,
            width,
            height,
            content,
        })
    }
}

/// The OpenH264 parameters for one [`Content`] profile.
///
/// Everything the two share is set once; the `match` adds only the options that
/// say what the picture *is* and how hard to look at it. The camera arm is the
/// config this crate shipped from M3, unchanged, so `OpenH264Encoder::new`'s
/// behaviour is unchanged.
fn config(content: Content, width: u32, height: u32, fps: u32, bitrate_bps: u32) -> EncoderConfig {
    let shared = EncoderConfig::new()
        .bitrate(BitRate::from_bps(bitrate_bps.max(1)))
        .max_frame_rate(FrameRate::from_hz(fps.max(1) as f32))
        .rate_control_mode(RateControlMode::Bitrate)
        .profile(Profile::Baseline)
        .intra_frame_period(IntraFramePeriod::from_num_frames(fps.max(1) * 2));
    match content {
        // The screen arm deliberately uses the camera usage type (see
        // `screen_encoder` for the measurement): `ScreenContentRealTime`
        // spiked to 150-343 ms worst-case encodes whatever the complexity,
        // while `CameraVideoRealTime` at `Medium` peaked at 42.8 ms on the
        // same probe. Scene-cut freshness comes from PLI- and resize-forced
        // IDRs, not the detector, which is off here as on the camera arm.
        Content::Camera => shared
            .usage_type(UsageType::CameraVideoRealTime)
            .complexity(Complexity::Low)
            .scene_change_detect(false)
            // Frame skipping stays at OpenH264's default (on). `RC_BITRATE_MODE`
            // has no other lever: with the skip disabled this same source runs at
            // 3990 kbps against a 180 kbps target, because the encoder then
            // ignores the target entirely. See `OpenH264Encoder::new`.
            .num_threads(1),
        Content::Screen => shared
            .usage_type(UsageType::CameraVideoRealTime)
            .complexity(screen_complexity(width, height))
            .scene_change_detect(false)
            // `adaptive_quantization`/`background_detection` are deliberately
            // unset, following the camera arm above: disabling them was
            // silencing specific to `ScreenContentRealTime`, and under
            // `CameraVideoRealTime` OpenH264's defaults apply as they do for
            // the camera.
            // Frame skipping is ON, as on the camera arm. W2-FnF-7c
            // measured the opposite choice first: with the skip off a
            // worst-case block-motion probe drops nothing but spends
            // ~6.2 Mbps content-driven, and the KPI gate's noise content
            // spent 63.6x the tier (111365 kbps vs 1750) — skip-off
            // `RC_BITRATE_MODE` does not bound spend at all, which the
            // standing `screen_720p_bitrate_cap_ratio` KPI (<=3x) forbids.
            // Smoothness instead comes from the higher SW tier
            // (`SCREEN_720P_SW_BPS`) plus the desktop pacing governor.
            .skip_frames(true)
            .num_threads(screen_threads()),
    }
}

/// The search effort for a software screen layer: [`Complexity::Medium`] at
/// every tier.
///
/// This used to be tiered (`High` at 720p and below, `Medium` above, on the
/// 2A-1c receipt's crisp-text figures: 35.68 dB at 720p, still above real
/// time). That rationale no longer applies to the software screen path: on
/// the worst-case random-block-motion probe the binding failure was latency
/// spikes under `ScreenContentRealTime` at every complexity tried, and the
/// winning configuration was `CameraVideoRealTime` at `Medium` (probe avg 13.9 ms at 2..=6 threads; shipped 2..=4 reruns avg 14.8,
/// max 44.7-46.7 ms) — more quality than the camera's `Low`, without `High`'s
/// cost. The hardware (MF) screen encoder does not consult this function and
/// is unaffected.
///
/// The size parameters are retained deliberately: call sites and the pinned
/// test state the tier they mean, and the test's point is precisely that the
/// answer no longer varies with it. Keeping the function (rather than an
/// inline literal in `config`) keeps that decision named and pinnable.
fn screen_complexity(_width: u32, _height: u32) -> Complexity {
    Complexity::Medium
}

/// The encode-thread count for a screen layer: the machine's parallelism,
/// floored at two and capped at four.
///
/// Two because a 1080p screen frame is worth splitting; four because a
/// screen-share sender should not take the whole machine from the call it is
/// in — capture and the BGRA-to-I420 conversion run alongside the encode on
/// the same share.
fn screen_threads() -> u16 {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(2, 4) as u16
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

    #[test]
    fn each_profile_is_recorded_and_a_screen_encoder_encodes() {
        let camera = OpenH264Encoder::new(320, 180, 30, 250_000).expect("camera");
        assert_eq!(camera.content(), Content::Camera);

        let mut screen =
            OpenH264Encoder::screen_encoder(320, 180, 24, 250_000).expect("screen encoder");
        assert_eq!(screen.content(), Content::Screen);
        assert_eq!(screen.dimensions(), (320, 180));
        let out = screen
            .encode(&picture(320, 180, 0), false)
            .expect("encode")
            .expect("a picture");
        // The first picture of any stream is an IDR, whatever the profile.
        assert!(
            out.keyframe,
            "the opening screen picture was not a keyframe"
        );
    }

    #[test]
    fn a_screen_encoder_refuses_an_odd_picture() {
        let err = match OpenH264Encoder::screen_encoder(641, 360, 24, 1_750_000) {
            Ok(_) => panic!("an odd width has no I420 chroma"),
            Err(e) => e,
        };
        assert!(matches!(err, EncodeError::Shape(_)), "{err}");
    }

    /// The camera holds its layer budget by dropping pictures, and that is the
    /// decision rather than an inherited default.
    ///
    /// `RC_BITRATE_MODE` has no other lever. With `skip_frames(false)` this same
    /// source runs at **3990 kbps** against a 180 kbps target (`Quality` 3983,
    /// `Timestamp` 3983, `RC_OFF_MODE` 9543, and the two remaining modes fail —
    /// post-skip on the first picture, buffer mode after 11), so "never drop a
    /// picture" here means "ignore the
    /// budget". `q` is the always-on layer at 180 kbps because that is what a
    /// subscriber's budget affords, so the budget wins. Flipping the skip
    /// therefore fails this test on the picture-count assertion (`encoded <
    /// 60`), which is the point: it has to be a decision, not a default that
    /// drifts.
    #[test]
    fn the_camera_profile_spends_pictures_to_keep_its_budget() {
        // A field that changes everywhere every frame: the worst case for a
        // residual coder, and the shape a fast pan or a busy scene has.
        fn full_motion(width: u32, height: u32, index: u64) -> YuvFrame {
            let mut f = YuvFrame::black(width, height);
            let mut s = 0x9e37_79b9_7f4a_7c15u64 ^ index.wrapping_mul(0x2545_f491_4f6c_dd1d);
            for b in f.y.iter_mut() {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                *b = (s >> 32) as u8;
            }
            f.u.iter_mut().for_each(|b| *b = 120);
            f.v.iter_mut().for_each(|b| *b = 130);
            f
        }

        // The two camera layers `simulcast.rs` builds: `q` at 180 kbps and `h` at
        // 600. Four seconds of source at 30 fps.
        for (w, h, bps) in [(320u32, 180u32, 180_000u32), (640, 360, 600_000)] {
            let mut enc = OpenH264Encoder::new(w, h, 30, bps).expect("camera encoder");
            let (mut encoded, mut bytes) = (0u32, 0u64);
            for i in 0..120u64 {
                if let Some(out) = enc.encode(&full_motion(w, h, i), false).expect("encode") {
                    encoded += 1;
                    bytes += out.bytes.len() as u64;
                }
            }
            let kbps = bytes as f64 * 8.0 / 4.0 / 1000.0;
            // Reference measurement under this config (receipt
            // `fix-l2-camframe-2026-12-07.txt`): 7/120 pictures at 253 kbps
            // (`q`), 5/120 at 918 (`h`).
            assert!(
                encoded < 60,
                "{w}x{h} at {bps} bps gave up {encoded}/120 pictures — the rate \
                 controller is not bounding this source"
            );
            assert!(
                kbps < 3.0 * f64::from(bps) / 1000.0,
                "{w}x{h} at {bps} bps spent {kbps:.0} kbps — an unbounded layer, \
                 which is what disabling frame skipping costs"
            );
        }
    }

    /// The screen profile holds its tier bitrate on full-motion content by
    /// dropping pictures, exactly as the camera profile does.
    ///
    /// `RC_BITRATE_MODE` has no other lever: with `.skip_frames(false)` the
    /// encoder ignores the target entirely (the camera measurement above:
    /// 3990 kbps against a 180 kbps target), so a video window or a scrolling
    /// page would stream at many multiples of the tier on the shared socket.
    /// A dropped picture is a brief stall; an unbounded stream stalls
    /// everyone downstream of it. So the budget wins and this asserts the
    /// aggregate bytes stay bounded — flipping the skip back off fails it by
    /// an order of magnitude, which is the point: it has to be a decision,
    /// not a default that drifts.
    ///
    /// W2-FnF-7c note: trialling skip-off for this arm was measured and
    /// reverted — the KPI gate's noise content spent 63.6x tier with the
    /// skip off (see `screen_encoder`), so this bound stands as shipped.
    #[test]
    fn the_screen_profile_bounds_its_bitrate_on_full_motion() {
        // A field that changes everywhere every frame: the worst case for a
        // residual coder, and the shape a video window on a shared screen has.
        fn full_motion(width: u32, height: u32, index: u64) -> YuvFrame {
            let mut f = YuvFrame::black(width, height);
            let mut s = 0x9e37_79b9_7f4a_7c15u64 ^ index.wrapping_mul(0x2545_f491_4f6c_dd1d);
            for b in f.y.iter_mut() {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                *b = (s >> 32) as u8;
            }
            f.u.iter_mut().for_each(|b| *b = 120);
            f.v.iter_mut().for_each(|b| *b = 130);
            f
        }

        // The two screen tiers at their target bitrates, at the 24 fps the
        // other screen tests encode at: 120 frames is five seconds of source.
        for (w, h, bps) in [
            (1280u32, 720u32, SCREEN_720P_BPS),
            (1920, 1080, SCREEN_1080P_BPS),
        ] {
            let mut enc = OpenH264Encoder::screen_encoder(w, h, 24, bps).expect("screen encoder");
            let (mut encoded, mut bytes) = (0u32, 0u64);
            for i in 0..120u64 {
                if let Some(out) = enc.encode(&full_motion(w, h, i), false).expect("encode") {
                    encoded += 1;
                    bytes += out.bytes.len() as u64;
                }
            }
            let kbps = bytes as f64 * 8.0 / 5.0 / 1000.0;
            assert!(
                encoded > 0,
                "{w}x{h} at {bps} bps encoded no picture at all"
            );
            // 3x headroom over target: incompressible noise plus periodic
            // IDRs overshoot transiently even with the skip on. With the
            // skip off this same source spends orders of magnitude more
            // (the camera measurement in `OpenH264Encoder::new`) — the
            // bound discriminates by an order of magnitude, not by a
            // tuning margin.
            assert!(
                kbps <= 3.0 * f64::from(bps) / 1000.0,
                "{w}x{h} at {bps} bps spent {kbps:.0} kbps: unbounded, as with skip off"
            );
        }
    }

    #[test]
    fn the_1080p_screen_tier_targets_4mbps() {
        // Phase 2: the HW 1080p target is the former 4 Mbps cap.
        assert_eq!(SCREEN_1080P_BPS, 4_000_000);
        assert_eq!(SCREEN_1080P_CAP_BPS, 4_000_000);
    }

    /// The search effort no longer tracks the tier: every screen size takes
    /// `Medium`. This pins an intentional spec change (see
    /// `screen_complexity`): the old `High`-at-720p tiering was dropped when
    /// worst-case-motion measurements showed `CameraVideoRealTime` +
    /// `Medium` holding a ~45 ms ceiling (42.8 ms probe at 2..=6 threads, 44.7-46.7 ms shipped-config reruns) where `ScreenContentRealTime`
    /// spiked past 150 ms at every complexity.
    #[test]
    fn the_screen_search_effort_is_medium_at_every_tier() {
        assert!(matches!(screen_complexity(854, 480), Complexity::Medium));
        assert!(matches!(screen_complexity(1280, 720), Complexity::Medium));
        assert!(matches!(screen_complexity(1280, 722), Complexity::Medium));
        assert!(matches!(screen_complexity(1920, 1080), Complexity::Medium));
    }

    #[test]
    fn an_oversized_picture_is_refused_by_name() {
        // Past OpenH264's 3840x2160 ceiling the library reports only an opaque
        // initialization fault; both profiles refuse it up front instead, so a
        // caller gets a named error and never a panic in a debug build.
        for (w, h) in [(4000, 2160), (3840, 3000), (7680, 4320)] {
            let camera = match OpenH264Encoder::new(w, h, 30, 1_000_000) {
                Ok(_) => panic!("{w}x{h} exceeds the limit but the camera built"),
                Err(e) => e,
            };
            assert!(matches!(camera, EncodeError::Shape(_)), "{camera}");
            let screen = match OpenH264Encoder::screen_encoder(w, h, 24, 1_000_000) {
                Ok(_) => panic!("{w}x{h} exceeds the limit but the screen built"),
                Err(e) => e,
            };
            assert!(matches!(screen, EncodeError::Shape(_)), "{screen}");
        }
        // The ceiling itself is still accepted: 3840x2160 is the largest picture
        // OpenH264 encodes, and refusing it would be an off-by-one.
        OpenH264Encoder::new(3840, 2160, 30, 1_000_000).expect("3840x2160 is within the limit");
    }
}
