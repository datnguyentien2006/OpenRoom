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
//! `h` reads the source frame directly (no copy) and only `q` resamples.
//!
//! # Per-layer cadence
//!
//! The camera runs at 30 fps but neither layer needs a picture every frame:
//! `q` encodes at 15 fps and `h` at 20 fps ([`CAMERA_Q_FPS`] / [`CAMERA_H_FPS`]),
//! a Bresenham-style cadence that spreads each layer's frames evenly. The first
//! frame and any frame with a forced keyframe for a layer always encode, so a
//! PLI/IDR is never delayed.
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

/// Per-layer camera encode cadence at a 30 fps camera source. `q` encodes at
/// 15 fps (every second source frame) and `h` at 20 fps (two of every three);
/// the first frame and any frame carrying a forced keyframe for a layer always
/// encode, so a PLI/IDR is never delayed by the cadence.
pub const CAMERA_Q_FPS: u32 = 15;
pub const CAMERA_H_FPS: u32 = 20;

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

/// Whether `frame` needs rescaling for `layer`: false when the source is
/// already the layer's exact size, in which case the encoder reads the source
/// frame directly instead of a pooled copy of it. Pure, so the no-copy decision
/// is pinned by a unit test without an encoder.
pub(crate) fn needs_scale(width: u32, height: u32, layer: Layer) -> bool {
    let (w, h) = layer.dimensions();
    width != w || height != h
}

/// Whether `layer` is due to encode on source frame `frame_index` (0-based) of
/// a camera running at `source_fps`.
///
/// The first frame and any frame with a forced keyframe for the layer always
/// encode; otherwise a Bresenham-style cadence spreads the layer's frames
/// evenly: `((f * layer_fps) / source_fps)` steps up on the due frames (30→15:
/// 0, 2, 4…; 30→20: 0, 2, 3, 5, 6… — two of every three). Pure, so the cadence
/// is a unit test with no clock or encoder.
pub(crate) fn layer_due(frame_index: u32, layer_fps: u32, source_fps: u32, forced: bool) -> bool {
    if frame_index == 0 || forced {
        return true;
    }
    let source_fps = u64::from(source_fps.max(1));
    let layer_fps = u64::from(layer_fps.min(source_fps as u32));
    let index = u64::from(frame_index);
    ((index * layer_fps) / source_fps) != (((index - 1) * layer_fps) / source_fps)
}

/// Whether a frame counts as a governor skip: the cadence would have encoded
/// `q` on it and the governor's half-rate stage disallowed that encode. A
/// cadence-only skip (`!q_due`) never reached the governor's decision and is
/// not counted, in any stage. Pure, so the definition is pinned by the
/// half-rate test.
fn governor_skipped(q_due: bool, allowance: Allowance) -> bool {
    q_due && !allowance.low
}

/// The governor's allowance for one source frame.
///
/// In the half-rate stage (`Stage::LowFrameRate`) the governor alternates its
/// `low` slots with a tick advanced by `begin_frame`. Advancing that tick on a
/// frame where `q` is not due would lock its allowed slots onto the frames the
/// layer cadence skips (`q` is due on even frames; a tick advanced on every
/// source frame allows odd ones), so no layer would encode, `observe` would
/// never run, and the send would sit in `LowFrameRate` forever. The tick is
/// therefore advanced only on frames where `q` is due. `Full` and `HighShed`
/// are stateless and take `begin_frame` every frame as before.
fn frame_allowance(governor: Option<&mut EncodeGovernor>, q_due: bool) -> Allowance {
    match governor {
        Some(g) => {
            if g.stage() == Stage::LowFrameRate && !q_due {
                Allowance {
                    high: false,
                    low: false,
                }
            } else {
                g.begin_frame()
            }
        }
        // No governor: encode the due layers, the shape the healthy stage
        // produces.
        None => Allowance::FULL,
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
    /// The source frame rate the send was built for, and the 0-based index of
    /// the next source frame handed to [`encode`](Self::encode). Together they
    /// drive the per-layer cadence ([`layer_due`]).
    fps: u32,
    frame_index: u32,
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
            fps,
            frame_index: 0,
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
    /// [`Layer::bit`]); a forced layer produces an IDR and bypasses the layer
    /// cadence. Each layer is encoded only on its own due frames
    /// ([`CAMERA_Q_FPS`]/[`CAMERA_H_FPS`], first frame always encoded), so a
    /// call may return zero, one or two layers. Returns the access units in
    /// `q`-then-`h` order; an empty result means neither layer was due (or the
    /// governor skipped the frame), not that the send died.
    pub fn encode(&mut self, frame: &YuvFrame, force: u64) -> Vec<LayerSend> {
        let index = self.frame_index;
        self.frame_index = self.frame_index.wrapping_add(1);
        let q_due = layer_due(index, CAMERA_Q_FPS, self.fps, force & Layer::Q.bit() != 0);
        let h_due = layer_due(index, CAMERA_H_FPS, self.fps, force & Layer::H.bit() != 0);
        let allowance = frame_allowance(self.governor.as_mut(), q_due);
        let mut out = Vec::with_capacity(2);
        let mut total_us = 0u64;
        let mut attempted = false;

        if governor_skipped(q_due, allowance) {
            self.skipped += 1;
        } else if q_due {
            attempted = true;
            if let Some(send) = self.encode_layer(Layer::Q, frame, force) {
                total_us += self.last_us[Layer::Q.index()];
                out.push(send);
            }
        }
        if allowance.high && h_due {
            attempted = true;
            if let Some(send) = self.encode_layer(Layer::H, frame, force) {
                total_us += self.last_us[Layer::H.index()];
                out.push(send);
            }
        }

        // The cost of the frame just encoded decides the shape of the next one.
        // A frame where no layer was due feeds no sample: a cadence skip is
        // not evidence that encoding became cheap.
        if attempted && let Some(g) = self.governor.as_mut() {
            g.observe(total_us);
        }
        out
    }

    fn encode_layer(&mut self, layer: Layer, frame: &YuvFrame, force: u64) -> Option<LayerSend> {
        let i = layer.index();
        let (w, h) = layer.dimensions();
        let force_here = force & layer.bit() != 0;
        let start = Instant::now();
        // A source already at the layer's size goes straight to the encoder;
        // only a mismatched frame pays `scaled_to`'s pooled copy + resample.
        let result = if needs_scale(frame.width, frame.height, layer) {
            let scaled = scaled_to(frame, w, h);
            self.encoders[i].encode(&scaled, force_here)
        } else {
            self.encoders[i].encode(frame, force_here)
        };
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
    /// [`Stage::Full`]: it never sheds a layer (each layer still follows its
    /// own cadence).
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

    /// The last encoded frame's encode time for one layer, milliseconds
    /// (unchanged across a frame where the layer was not due).
    pub fn last_encode_ms(&self, layer: Layer) -> f64 {
        self.last_us[layer.index()] as f64 / 1000.0
    }

    /// Encoder refusals across both layers; the governor's shed/skip state is
    /// separate ([`skipped`](Self::skipped)).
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
    fn a_low_frame_rate_stage_keeps_producing_q_and_can_promote() {
        // Drive the governor into LowFrameRate: 8 over-budget samples in Full
        // step down to HighShed, 8 more step down to LowFrameRate (the 30 fps
        // budget is 33.3 ms; 40 ms is over the 75% high water).
        let mut g = EncodeGovernor::new(30);
        for _ in 0..16 {
            g.observe(40_000);
        }
        assert_eq!(
            g.stage(),
            Stage::LowFrameRate,
            "governor did not reach the half-rate stage"
        );
        // Source frames with q due on even indexes (15 fps cadence at 30 fps):
        // the half-rate stage must allow every second q-due frame — never zero.
        // The old free-running tick advanced on non-due frames too and could
        // land its allowed slots on the skipped ones, freezing the send.
        let mut allowed_q = 0;
        let mut skipped_q = 0;
        let mut due_q = 0;
        for index in 0..20u32 {
            let q_due = layer_due(index, CAMERA_Q_FPS, 30, false);
            if !q_due {
                continue;
            }
            due_q += 1;
            let allowance = frame_allowance(Some(&mut g), q_due);
            if governor_skipped(q_due, allowance) {
                skipped_q += 1;
            }
            if allowance.low {
                allowed_q += 1;
                g.observe(1_000);
            }
        }
        assert_eq!(due_q, 10);
        assert_eq!(
            allowed_q, 5,
            "the half-rate stage must encode every other q-due frame, got {allowed_q}"
        );
        assert_eq!(
            skipped_q, 5,
            "only governor-suppressed q-due frames count as skips (cadence skips do not)"
        );
        // With enough cheap observed frames it leaves LowFrameRate (the
        // under-run threshold is 45 samples).
        let mut promoted = g.stage() != Stage::LowFrameRate;
        for index in 20..260u32 {
            if promoted {
                break;
            }
            let q_due = layer_due(index, CAMERA_Q_FPS, 30, false);
            if !q_due {
                continue;
            }
            let allowance = frame_allowance(Some(&mut g), q_due);
            if allowance.low {
                g.observe(1_000);
                promoted = g.stage() != Stage::LowFrameRate;
            }
        }
        assert!(
            promoted,
            "cheap frames never promoted the governor out of LowFrameRate"
        );
    }

    #[test]
    fn an_exact_size_h_layer_is_not_copied() {
        // A 640x360 source is already the `h` layer: the encoder reads the
        // source frame directly (no `scaled_to` clone); `q` still scales, and
        // any other source size scales to both.
        assert!(!needs_scale(H_WIDTH, H_HEIGHT, Layer::H));
        assert!(needs_scale(H_WIDTH, H_HEIGHT, Layer::Q));
        assert!(needs_scale(800, 448, Layer::H));
        assert!(needs_scale(Q_WIDTH, Q_HEIGHT, Layer::H));
        assert!(!needs_scale(Q_WIDTH, Q_HEIGHT, Layer::Q));
        // The encoder still produces the layer's picture through the no-copy
        // path: a first frame at exact `h` size encodes and is an IDR.
        let mut s = Simulcast::ungoverned(30, VideoConfig::default()).expect("simulcast");
        let out = s.encode(&moving(H_WIDTH, H_HEIGHT, 0), 0);
        let h = out.iter().find(|l| l.layer == Layer::H).expect("h layer");
        assert!(h.encoded.keyframe);
        assert!(!h.encoded.bytes.is_empty());
    }

    #[test]
    fn layer_cadence_spreads_frames_evenly_and_first_frame_always_encodes() {
        // First frame always encodes (both layers).
        for layer_fps in [CAMERA_Q_FPS, CAMERA_H_FPS] {
            assert!(layer_due(0, layer_fps, 30, false));
            assert!(layer_due(0, layer_fps, 30, true));
        }
        // 30 -> 15: every second frame, starting at 0.
        let q: Vec<u32> = (0..10)
            .filter(|&f| layer_due(f, CAMERA_Q_FPS, 30, false))
            .collect();
        assert_eq!(q, vec![0, 2, 4, 6, 8]);
        // 30 -> 20: two of every three frames, evenly spread.
        let h: Vec<u32> = (0..9)
            .filter(|&f| layer_due(f, CAMERA_H_FPS, 30, false))
            .collect();
        assert_eq!(h, vec![0, 2, 3, 5, 6, 8]);
        // A forced keyframe bypasses the cadence on any frame.
        for f in 0..10 {
            assert!(layer_due(f, CAMERA_Q_FPS, 30, true), "forced q at {f}");
            assert!(layer_due(f, CAMERA_H_FPS, 30, true), "forced h at {f}");
        }
        // A source slower than the layer encodes every frame.
        for f in 0..5 {
            assert!(layer_due(f, CAMERA_H_FPS, 10, false));
        }
    }

    #[test]
    fn encode_honours_the_layer_cadence_and_forced_keyframes_bypass_it() {
        let mut s = Simulcast::ungoverned(30, VideoConfig::default()).expect("simulcast");
        let mut q_frames = Vec::new();
        let mut h_frames = Vec::new();
        for i in 0..6u32 {
            let out = s.encode(&moving(H_WIDTH, H_HEIGHT, i), 0);
            for send in &out {
                match send.layer {
                    Layer::Q => q_frames.push(i),
                    Layer::H => h_frames.push(i),
                }
            }
        }
        assert_eq!(q_frames, vec![0, 2, 4], "q should encode at 15 fps");
        assert_eq!(h_frames, vec![0, 2, 3, 5], "h should encode at 20 fps");

        // Frame 1 is due for neither layer by cadence; a forced `h` keyframe
        // still encodes immediately and reaches only `h`.
        let mut s = Simulcast::ungoverned(30, VideoConfig::default()).expect("simulcast");
        let _ = s.encode(&moving(H_WIDTH, H_HEIGHT, 0), 0);
        let forced = s.encode(&moving(H_WIDTH, H_HEIGHT, 1), Layer::H.bit());
        assert_eq!(forced.len(), 1, "only the forced layer encodes off-cadence");
        assert_eq!(forced[0].layer, Layer::H);
        assert!(forced[0].encoded.keyframe);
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
