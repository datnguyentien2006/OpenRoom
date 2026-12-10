//! The video send path: one camera frame, two H.264 simulcast layers, one wire.
//!
//! This is the send-side twin of [`crate::pipeline`]'s receive half, and it is
//! where the product's video policy lives. [`crate::publish`] moves packets and
//! [`crate::encode`] turns a picture into one access unit; neither knows that the
//! product sends *two* pictures of every frame, at two resolutions, and steps the
//! second one down when the CPU cannot afford it. That policy is here.
//!
//! # Two layers, two encoders, two reference chains
//!
//! ADR-0009 fixes the layers: `q` at 180p and `h` at 360p, the two RIDs the SFU's
//! layer policy switches between. A P frame is a delta against
//! what *its own* encoder last produced, so the two layers are two independent
//! streams, each with its own encoder — interleaving them through one would make
//! whichever layer encoded second a delta against the other's picture.
//!
//! # Scaling is the camera's job, not the encoder's
//!
//! The camera delivers one size; the layers are fixed. [`crate::scale`] bridges
//! them, nearest-neighbour and deterministic, so the encoder never sees a filter
//! decision it did not make. The camera's native 640×360 *is* the `h` layer, so
//! `h` is a copy and only `q` resamples.
//!
//! # The governor is consulted, not obeyed blindly
//!
//! [`crate::governor`] decides `h` on or off from the measured cost of the
//! previous frames. This module asks it once per frame ([`EncodeGovernor`]) and
//! encodes exactly what it allows, so an overloaded host sheds `h` rather than
//! queueing behind a frame it cannot finish.

use std::time::{Duration, Instant};

use crate::encode::OpenH264Encoder;
use crate::encode::{EncodeError, EncodedFrame, VideoEncoder};
use crate::frame::YuvFrame;
use crate::governor::{Allowance, EncodeGovernor, Stage};
use crate::scale::scaled_to;

/// The `q` layer: 180p, the layer that must stay alive (ADR-0009).
pub const Q_WIDTH: u32 = 320;
pub const Q_HEIGHT: u32 = 180;
/// The `h` layer: 360p.
pub const H_WIDTH: u32 = 640;
pub const H_HEIGHT: u32 = 360;

/// The video send's bitrate limits: each layer's encoder rate-control target.
///
/// The video counterpart of [`audio::EncodeConfig`](crate::audio::EncodeConfig)'s
/// `bitrate_bps` — the limit is a value the send is *built with*, not a constant
/// in the encoder call (the directive's "bitrate limits from config"). A layer's
/// target is the native analogue of the browser's per-layer `maxBitrate`
/// (`web/src/media.ts`); the SFU's own per-subscriber budget is separate and
/// enforced at the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoConfig {
    /// The `q` (180p) layer's target bitrate, bits per second. Deliberately
    /// modest: `q` is the always-on layer, and the SFU's `h`-to-`q` switch
    /// keeps working at this rate.
    pub q_bitrate_bps: u32,
    /// The `h` (360p) layer's target bitrate.
    pub h_bitrate_bps: u32,
}

impl Default for VideoConfig {
    /// The product's starting point: 180 kbit/s for `q`, 600 kbit/s for `h`.
    fn default() -> Self {
        Self {
            q_bitrate_bps: 180_000,
            h_bitrate_bps: 600_000,
        }
    }
}

/// The least time between two forced keyframes on one layer. A PLI storm (a
/// receiver that keeps asking because its own request crossed a frame in flight)
/// must cost at most one IDR per interval, not one per frame; 300 ms matches the
/// SFU's own retry cadence, so a genuine recovery still lands on the first try.
pub const KEYFRAME_MIN_INTERVAL: Duration = Duration::from_millis(300);

/// Which simulcast layer an access unit belongs to.
///
/// The strings are the RIDs the SDP advertises and the SFU's layer policy parses
/// (`q` = low, `h` = high). They are duplicated here rather than imported: the
/// client must not depend on the server crate, and the two ends are pinned to the
/// same two letters by ADR-0009, not by a shared symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    /// 180p, the always-on layer.
    Q,
    /// 360p, the layer the governor sheds under load.
    H,
}

impl Layer {
    /// Both layers, low first: the order the offer and the stats line use.
    pub const ALL: [Layer; 2] = [Layer::Q, Layer::H];

    /// The RTP stream id the SDP and the SFU use.
    pub fn rid(self) -> &'static str {
        match self {
            Layer::Q => "q",
            Layer::H => "h",
        }
    }

    /// The layer's index, `0` for `q` and `1` for `h`: the bit it owns in a PLI
    /// mask and the slot it owns in a per-layer array.
    pub fn index(self) -> usize {
        match self {
            Layer::Q => 0,
            Layer::H => 1,
        }
    }

    /// The bit this layer owns in a two-bit force/debounce mask.
    pub fn bit(self) -> u64 {
        1 << self.index()
    }

    /// The layer's picture size.
    pub fn dimensions(self) -> (u32, u32) {
        match self {
            Layer::Q => (Q_WIDTH, Q_HEIGHT),
            Layer::H => (H_WIDTH, H_HEIGHT),
        }
    }

    /// The layer for a bit index, or `None` if the bit names no layer.
    pub fn of_index(i: usize) -> Option<Layer> {
        match i {
            0 => Some(Layer::Q),
            1 => Some(Layer::H),
            _ => None,
        }
    }

    /// The layer whose RID is `rid`, or `None` if it names no layer. The inverse
    /// of [`rid`](Self::rid), and the parser an incoming PLI uses.
    pub fn of_rid(rid: &str) -> Option<Layer> {
        Layer::ALL.into_iter().find(|l| l.rid() == rid)
    }
}

/// One encoded layer: the access unit and which layer it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerSend {
    pub layer: Layer,
    pub encoded: EncodedFrame,
}

/// The two-layer send policy: scale, encode, and honour the governor.
///
/// The governor is optional. A live send runs it ([`Simulcast::new`]); a caller
/// that owns the cost policy itself may run without one
/// ([`Simulcast::ungoverned`]).
pub struct Simulcast {
    encoders: [Box<dyn VideoEncoder>; 2],
    governor: Option<EncodeGovernor>,
    /// The measured encode time of each layer's last frame, microseconds.
    last_us: [u64; 2],
    /// Encode refusals per layer. A refused frame is dropped and counted, never a
    /// dead stream: a keyframe request repairs the receiver.
    errors: [u64; 2],
    /// Frames the governor did not encode at all (the half-rate stage's skips).
    skipped: u64,
}

impl Simulcast {
    /// Build the two encoders for a send running at `fps`, with the send's
    /// [bitrate limits](VideoConfig).
    ///
    /// An encoder that cannot be built is an error, not a silent downgrade: the
    /// caller decides whether a call without that layer is better than none (the
    /// desktop client stops video and keeps the audio).
    pub fn new(fps: u32, config: VideoConfig) -> Result<Self, EncodeError> {
        Self::build(fps, config, Some(EncodeGovernor::new(fps)))
    }

    /// The two encoders with the shedding governor **disabled**: every frame is
    /// encoded at [`Allowance::FULL`].
    ///
    /// The shedding is a *host-dependent* policy, and the product's live send
    /// wants it. This exists for a caller that measures the cost itself — in
    /// particular a test whose subject is the RTP/SFU path and not the
    /// shedding, since a host slow enough to land in the governor's dead band
    /// keeps `h` shed for the whole call and the test would then be measuring
    /// the host, not the wire.
    pub fn ungoverned(fps: u32, config: VideoConfig) -> Result<Self, EncodeError> {
        Self::build(fps, config, None)
    }

    fn build(
        fps: u32,
        config: VideoConfig,
        governor: Option<EncodeGovernor>,
    ) -> Result<Self, EncodeError> {
        let fps = fps.max(1);
        let (qw, qh) = Layer::Q.dimensions();
        let (hw, hh) = Layer::H.dimensions();
        let q = OpenH264Encoder::new(qw, qh, fps, config.q_bitrate_bps)?;
        let h = OpenH264Encoder::new(hw, hh, fps, config.h_bitrate_bps)?;
        Ok(Self {
            encoders: [Box::new(q), Box::new(h)],
            governor,
            last_us: [0; 2],
            errors: [0; 2],
            skipped: 0,
        })
    }

    /// Which backend the `h` layer resolved to, for a stats line. Camera
    /// layers are OpenH264 by construction since W2-L12 (the MF async delay
    /// broke simulcast's synchronous layer contract at 180p/360p, and camera
    /// encode there is negligible), so this returns `"openh264"` today; the
    /// `h` layer is the one whose cost the governor sheds under load.
    pub fn backend(&self) -> &'static str {
        self.encoders[Layer::H.index()].backend()
    }

    /// Encode one camera frame into the layers to send this frame.
    ///
    /// `force` is a bit mask of layers a keyframe was asked for (see
    /// [`Layer::bit`]); a forced layer produces an IDR. Returns the access units
    /// in `q`-then-`h` order; an empty result means the governor skipped the
    /// frame entirely (the half-rate stage), not that the send died.
    pub fn encode(&mut self, frame: &YuvFrame, force: u64) -> Vec<LayerSend> {
        let allowance = match self.governor.as_mut() {
            Some(g) => g.begin_frame(),
            // No governor: encode both layers on every frame, the shape the
            // healthy stage produces.
            None => Allowance::FULL,
        };
        let mut out = Vec::with_capacity(2);
        let mut total_us = 0u64;

        if allowance.low {
            if let Some(send) = self.encode_layer(Layer::Q, frame, force) {
                total_us += self.last_us[Layer::Q.index()];
                out.push(send);
            }
        } else {
            self.skipped += 1;
        }
        if allowance.high
            && let Some(send) = self.encode_layer(Layer::H, frame, force)
        {
            total_us += self.last_us[Layer::H.index()];
            out.push(send);
        }

        // The cost of the frame just encoded decides the shape of the next one.
        if let Some(g) = self.governor.as_mut() {
            g.observe(total_us);
        }
        out
    }

    fn encode_layer(&mut self, layer: Layer, frame: &YuvFrame, force: u64) -> Option<LayerSend> {
        let i = layer.index();
        let (w, h) = layer.dimensions();
        let scaled = scaled_to(frame, w, h);
        let force_here = force & layer.bit() != 0;
        let start = Instant::now();
        let result = self.encoders[i].encode(&scaled, force_here);
        self.last_us[i] = start.elapsed().as_micros() as u64;
        match result {
            Ok(Some(encoded)) => Some(LayerSend { layer, encoded }),
            // The rate controller skipped this picture; the layer sends nothing
            // this frame, which is not a failure.
            Ok(None) => None,
            Err(_) => {
                self.errors[i] += 1;
                None
            }
        }
    }

    /// The governor's stage, for a stats line. An ungoverned send is always
    /// [`Stage::Full`]: it does encode every frame at both layers.
    pub fn stage(&self) -> Stage {
        self.governor
            .as_ref()
            .map_or(Stage::Full, EncodeGovernor::stage)
    }

    /// The governor's smoothed encode time, milliseconds. Zero when ungoverned.
    pub fn governor_ema_ms(&self) -> f64 {
        self.governor.as_ref().map_or(0.0, EncodeGovernor::ema_ms)
    }

    /// The frame budget the governor measures against, milliseconds. Zero when
    /// ungoverned.
    pub fn budget_ms(&self) -> f64 {
        self.governor
            .as_ref()
            .map_or(0.0, EncodeGovernor::budget_ms)
    }

    /// The last frame's encode time for one layer, milliseconds.
    pub fn last_encode_ms(&self, layer: Layer) -> f64 {
        self.last_us[layer.index()] as f64 / 1000.0
    }

    /// Whether the layer was encoded on the last frame (the governor may have
    /// shed `h`, or skipped a frame at the half-rate stage).
    pub fn errors(&self) -> u64 {
        self.errors.iter().sum()
    }

    /// Frames the governor skipped entirely.
    pub fn skipped(&self) -> u64 {
        self.skipped
    }

    /// The layer shape for the next frame, without encoding anything. For a
    /// stats line that wants to name what the governor currently allows.
    pub fn next_allowance(&self) -> Allowance {
        match self.governor.as_ref().map(EncodeGovernor::stage) {
            None | Some(Stage::Full) => Allowance::FULL,
            Some(Stage::HighShed | Stage::LowFrameRate) => Allowance {
                high: false,
                low: true,
            },
        }
    }
}

/// The rate limit between forced keyframes on one layer.
///
/// A PLI arrives as a bit mask (a receiver may ask for one layer or both at
/// once); [`admit`](Self::admit) returns the layers allowed to force a keyframe
/// *now*, folding the rest into a suppression count so a storm is visible rather
/// than silently ignored. It takes the instant from the caller, so the limit is a
/// unit test with no sleeping.
pub struct KeyframeDebounce {
    last: [Option<Instant>; 2],
    min: Duration,
    /// Requests that arrived inside the interval and were not honoured.
    pub suppressed: u64,
}

impl KeyframeDebounce {
    /// A debounce with the product's interval.
    pub fn new() -> Self {
        Self::with_interval(KEYFRAME_MIN_INTERVAL)
    }

    pub fn with_interval(min: Duration) -> Self {
        Self {
            last: [None; 2],
            min,
            suppressed: 0,
        }
    }

    /// Given the layers a keyframe was asked for (`want` bits), return the layers
    /// allowed to force one now, recording each admitted layer's instant.
    pub fn admit(&mut self, want: u64, now: Instant) -> u64 {
        let mut out = 0u64;
        for layer in Layer::ALL {
            let i = layer.index();
            if want & layer.bit() == 0 {
                continue;
            }
            let due = self.last[i].is_none_or(|t| now.duration_since(t) >= self.min);
            if due {
                self.last[i] = Some(now);
                out |= layer.bit();
            } else {
                self.suppressed += 1;
            }
        }
        out
    }
}

impl Default for KeyframeDebounce {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: u32, height: u32, shift: u8) -> YuvFrame {
        let mut f = YuvFrame::black(width, height);
        for (i, b) in f.y.iter_mut().enumerate() {
            *b = 16 + ((i as u32 + u32::from(shift)) % 200) as u8;
        }
        f.u.iter_mut().for_each(|b| *b = 90);
        f.v.iter_mut().for_each(|b| *b = 200);
        f
    }

    /// A picture with a small moving square: consecutive steps are a P frame's
    /// worth of change, not a scene cut, so the encoder keeps predicting instead
    /// of inserting an intra frame of its own.
    fn moving(width: u32, height: u32, step: u32) -> YuvFrame {
        let mut f = YuvFrame::black(width, height);
        f.y.iter_mut().for_each(|b| *b = 60);
        let size = 24u32;
        let span = width.saturating_sub(size).max(1);
        let x0 = (8 + step * 4) % span;
        for dy in 0..size {
            for dx in 0..size {
                let (x, y) = (x0 + dx, 8 + dy);
                if x < width && y < height {
                    f.y[(y * width + x) as usize] = 200;
                }
            }
        }
        f
    }

    #[test]
    fn one_frame_produces_both_layers_at_their_own_resolution() {
        let mut s = Simulcast::new(30, VideoConfig::default()).expect("simulcast");
        let out = s.encode(&picture(H_WIDTH, H_HEIGHT, 0), 0);
        assert_eq!(out.len(), 2, "both layers, got {:?}", out.len());
        assert_eq!(out[0].layer, Layer::Q);
        assert_eq!(out[1].layer, Layer::H);
        // The first picture of each stream is an IDR, so a receiver can start.
        assert!(out[0].encoded.keyframe, "q did not start with a keyframe");
        assert!(out[1].encoded.keyframe, "h did not start with a keyframe");
        // The two layers are different pictures, not one encoded twice.
        assert_ne!(out[0].encoded.bytes, out[1].encoded.bytes);
    }

    #[test]
    fn a_forced_keyframe_reaches_the_named_layer_only() {
        let mut s = Simulcast::new(30, VideoConfig::default()).expect("simulcast");
        let _ = s.encode(&moving(H_WIDTH, H_HEIGHT, 0), 0);
        let _ = s.encode(&moving(H_WIDTH, H_HEIGHT, 1), 0);
        // Both layers are now past their first IDR; a plain frame is a delta.
        let delta = s.encode(&moving(H_WIDTH, H_HEIGHT, 2), 0);
        for send in &delta {
            assert!(!send.encoded.keyframe, "{:?} keyed unrequested", send.layer);
        }

        // Force only `h`.
        let forced = s.encode(&moving(H_WIDTH, H_HEIGHT, 3), Layer::H.bit());
        let q = forced.iter().find(|l| l.layer == Layer::Q);
        let h = forced.iter().find(|l| l.layer == Layer::H);
        assert!(q.is_none_or(|l| !l.encoded.keyframe), "q was forced with h");
        assert!(
            h.expect("h was not encoded").encoded.keyframe,
            "h was not forced"
        );
    }

    #[test]
    fn a_source_that_is_not_a_layer_size_is_scaled_to_both() {
        // A 640x360 camera is exactly `h`; `q` halves. Both must still decode to
        // their declared size, which the encode geometry check enforces.
        let mut s = Simulcast::new(30, VideoConfig::default()).expect("simulcast");
        // 640x360 -> q 320x180 and h 640x360.
        let out = s.encode(&picture(640, 360, 0), 0);
        assert_eq!(out.len(), 2);
        // A source of another (even) size scales to both.
        let mut s = Simulcast::new(30, VideoConfig::default()).expect("simulcast");
        let out = s.encode(&picture(800, 448, 0), 0);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn an_overloaded_send_sheds_the_high_layer_and_still_returns_the_low() {
        let mut s = Simulcast::new(30, VideoConfig::default()).expect("simulcast");
        // A large source makes each encode cost real time; loop enough frames
        // that a slow host sheds. (The governor's own timing is a unit test;
        // this pins that `Simulcast` honours it and keeps `q`.)
        for i in 0..400u32 {
            let out = s.encode(&moving(H_WIDTH, H_HEIGHT, i), 0);
            let has_q = out.iter().any(|l| l.layer == Layer::Q);
            let has_h = out.iter().any(|l| l.layer == Layer::H);
            if !has_h {
                // Once shed, `q` must still be produced (except a skipped
                // half-rate frame, which returns empty).
                assert!(has_q || out.is_empty(), "a shed frame lost both layers");
            }
        }
        assert_eq!(s.errors(), 0, "the encoder refused frames");
    }

    #[test]
    fn a_keyframe_request_is_admitted_once_per_interval() {
        let mut d = KeyframeDebounce::with_interval(Duration::from_millis(300));
        let t0 = Instant::now();
        assert_eq!(d.admit(Layer::Q.bit(), t0), Layer::Q.bit());
        // Inside the interval: suppressed.
        assert_eq!(d.admit(Layer::Q.bit(), t0 + Duration::from_millis(100)), 0);
        assert_eq!(d.suppressed, 1);
        // Past the interval: admitted again.
        assert_eq!(
            d.admit(Layer::Q.bit(), t0 + Duration::from_millis(350)),
            Layer::Q.bit()
        );
    }

    #[test]
    fn a_keyframe_request_for_both_layers_is_admitted_per_layer() {
        let mut d = KeyframeDebounce::new();
        let t0 = Instant::now();
        assert_eq!(d.admit(Layer::Q.bit() | Layer::H.bit(), t0), 0b11);
        // A second request inside the window is suppressed for both.
        assert_eq!(
            d.admit(
                Layer::Q.bit() | Layer::H.bit(),
                t0 + Duration::from_millis(50)
            ),
            0
        );
        assert_eq!(d.suppressed, 2);
    }
}
