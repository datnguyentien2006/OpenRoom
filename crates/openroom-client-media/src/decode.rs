//! Decoding: one encoded access unit in, one picture out.
//!
//! The transport hands over H.264 access units exactly as the publisher sent
//! them — Annex B, start codes intact (measured, not assumed: the receive test
//! asserts the first four bytes of a forwarded keyframe). Turning those into
//! pixels is a separate step with its own failure modes, so it has its own
//! module, its own trait and its own tests: a transport bug must not be
//! mistakable for a decoder bug, and the reverse.
//!
//! # One decoder per stream
//!
//! H.264 state — the parameter sets, the reference picture list — belongs to a
//! *stream*, not to a session. A [`VideoDecoder`] therefore belongs to one
//! participant's video, and sharing one across two tiles would decode garbage
//! the moment their frames interleave. That is a property of the format, not of
//! this API, so it is stated here rather than enforced by a type.
//!
//! # The report the milestone asks for
//!
//! M2's gate is a decode report split by software and hardware. [`DecodePath`]
//! is that split as a type: a decoder says what it is, and a report adds up the
//! frames each path produced. At this milestone only [`DecodePath::Software`]
//! exists — OpenH264 — because a hardware path needs a device this build cannot
//! assume; the split exists so that adding one is a new implementation rather
//! than a new report format.

use openh264::decoder::Decoder as H264;
use openh264::formats::YUVSource;

use crate::frame::YuvFrame;

/// Where the decode work happened. The M2 gate reports frames per path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodePath {
    /// A CPU codec. OpenH264 on every platform today, at every resolution.
    Software,
    /// A platform video API: VA-API on Linux, Media Foundation on Windows.
    /// Nothing produces this yet; it exists so the report has somewhere to
    /// count hardware frames when something does.
    Hardware,
}

impl DecodePath {
    /// Every path, in the order [`crate::report::DecodeReport`]'s arrays use.
    pub const ALL: [Self; 2] = [Self::Software, Self::Hardware];

    /// This path's slot in a per-path array.
    pub fn index(self) -> usize {
        match self {
            Self::Software => 0,
            Self::Hardware => 1,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Software => "software",
            Self::Hardware => "hardware",
        }
    }
}

/// Why a decoded picture could not be produced.
#[derive(Debug)]
pub enum DecodeError {
    /// The decoder could not be created at all — a build or allocation fault,
    /// not a bad frame.
    Unavailable(String),
    /// The bitstream was rejected. One bad access unit is not a dead stream:
    /// the caller drops it and asks for a keyframe.
    Bitstream(String),
    /// A picture whose geometry I420 cannot express, or whose planes came back
    /// shorter than the geometry says. Either way the frame is unusable.
    Shape(String),
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(e) => write!(f, "no decoder: {e}"),
            Self::Bitstream(e) => write!(f, "undecodable access unit: {e}"),
            Self::Shape(e) => write!(f, "unusable picture: {e}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// One stream's video decoder.
pub trait VideoDecoder {
    /// Which path this implementation uses, for the decode report.
    fn path(&self) -> DecodePath;

    /// Decode one access unit.
    ///
    /// `Ok(None)` is not an error: H.264 access units that carry only parameter
    /// sets or a redundant slice produce no picture, and a decoder is allowed to
    /// be one frame behind. `Err` means this unit was dropped, which the caller
    /// answers with a keyframe request rather than by tearing the stream down.
    fn decode(&mut self, access_unit: &[u8]) -> Result<Option<YuvFrame>, DecodeError>;
}

/// The software H.264 decoder: Cisco's OpenH264.
pub struct OpenH264 {
    inner: H264,
}

impl OpenH264 {
    pub fn new() -> Result<Self, DecodeError> {
        let inner = H264::new().map_err(|e| DecodeError::Unavailable(e.to_string()))?;
        Ok(Self { inner })
    }
}

impl VideoDecoder for OpenH264 {
    fn path(&self) -> DecodePath {
        DecodePath::Software
    }

    fn decode(&mut self, access_unit: &[u8]) -> Result<Option<YuvFrame>, DecodeError> {
        let picture = self
            .inner
            .decode(access_unit)
            .map_err(|e| DecodeError::Bitstream(e.to_string()))?;
        picture.as_ref().map(frame_from).transpose()
    }
}

/// Copy a decoder's planes into an owned [`YuvFrame`], standing up its stride.
///
/// The decoder pads rows to a macroblock boundary, so `stride` is usually wider
/// than `width` and the tail of each row is not picture. Copying row by row is
/// what keeps that padding out of the frame; a straight `extend_from_slice` of
/// the whole plane would shear the picture by `stride - width` bytes per row,
/// which looks like a decode bug and is not one.
fn frame_from(yuv: &impl YUVSource) -> Result<YuvFrame, DecodeError> {
    let (width, height) = yuv.dimensions();
    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(DecodeError::Shape(format!(
            "{width}x{height} is not an even, non-empty picture"
        )));
    }
    let (stride_y, stride_c, _) = yuv.strides();
    let cwidth = width / 2;
    let cheight = height / 2;

    // A pooled frame: `copy_rows` appends, so each plane is cleared first to
    // reuse the buffer it came with rather than grow a fresh allocation every
    // decoded frame.
    let mut frame = YuvFrame::pooled(width as u32, height as u32);
    frame.y.clear();
    frame.u.clear();
    frame.v.clear();

    copy_rows(yuv.y(), stride_y, width, height, &mut frame.y)?;
    copy_rows(yuv.u(), stride_c, cwidth, cheight, &mut frame.u)?;
    copy_rows(yuv.v(), stride_c, cwidth, cheight, &mut frame.v)?;
    Ok(frame)
}

/// Append `rows` rows of `width` bytes, each starting `stride` bytes apart.
fn copy_rows(
    plane: &[u8],
    stride: usize,
    width: usize,
    rows: usize,
    out: &mut Vec<u8>,
) -> Result<(), DecodeError> {
    // Checked up front: a short plane is a decoder fault, and finding it with a
    // slice panic inside the render loop would take the tile down with it.
    let need = (rows - 1) * stride + width;
    if plane.len() < need {
        return Err(DecodeError::Shape(format!(
            "plane is {} bytes, layout says {need}",
            plane.len()
        )));
    }
    for row in 0..rows {
        let start = row * stride;
        out.extend_from_slice(&plane[start..start + width]);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openh264::encoder::Encoder;

    /// A picture with real structure — a horizontal gradient with a coloured
    /// right half — so a decoder that returns black, or a conversion that
    /// shears the rows, cannot pass.
    fn test_picture(width: u32, height: u32) -> YuvFrame {
        let mut f = YuvFrame::black(width, height);
        for row in 0..height as usize {
            for col in 0..width as usize {
                f.y[row * width as usize + col] = (16 + col * 3 % 200) as u8;
            }
        }
        let cw = (width / 2) as usize;
        let ch = (height / 2) as usize;
        for row in 0..ch {
            for col in 0..cw {
                let right = col * 2 >= width as usize / 2;
                f.u[row * cw + col] = if right { 90 } else { 128 };
                f.v[row * cw + col] = if right { 200 } else { 128 };
            }
        }
        f
    }

    #[test]
    fn a_picture_survives_encode_and_decode() {
        // 66x50 on purpose: even dimensions that are *not* a multiple of 16, so
        // the decoder's stride is wider than the picture and the row copy is
        // exercised. A straight plane copy would shear this.
        let source = test_picture(66, 50);
        let mut encoder = Encoder::new().expect("encoder");
        let bitstream = encoder.encode(&source).expect("encode");
        let bytes = bitstream.to_vec();
        assert!(!bytes.is_empty(), "the encoder produced nothing");

        let mut decoder = OpenH264::new().expect("decoder");
        assert_eq!(decoder.path(), DecodePath::Software);

        let decoded = decoder
            .decode(&bytes)
            .expect("decode")
            .expect("the keyframe produced a picture");
        assert_eq!((decoded.width, decoded.height), (66, 50));
        assert_eq!(decoded.y.len(), 66 * 50);
        assert_eq!(decoded.u.len(), 33 * 25);

        // Lossy, so not byte-equal — but the left half must be dark on the red
        // difference plane and the right half strongly positive. A sheared
        // conversion, or a black frame, fails one of these.
        let u_left: u32 = decoded.u[..16].iter().map(|&b| u32::from(b)).sum();
        let u_right: u32 = decoded.u[decoded.u.len() - 16..]
            .iter()
            .map(|&b| u32::from(b))
            .sum();
        assert!(
            u_right + 200 < u_left,
            "chroma did not follow the picture: left {u_left}, right {u_right}"
        );

        // And the luma must not be a constant: the gradient has to survive.
        let lo = *decoded.y.iter().min().expect("non-empty");
        let hi = *decoded.y.iter().max().expect("non-empty");
        assert!(hi > lo + 20, "luma came back flat: {lo}..{hi}");
    }

    #[test]
    fn a_bad_access_unit_is_an_error_rather_than_a_panic() {
        let mut decoder = OpenH264::new().expect("decoder");
        // Not H.264 at all. The decoder may report an error or decline to
        // produce a picture; what it must not do is take the thread down.
        let junk = [0xde, 0xad, 0xbe, 0xef, 0x00, 0x11];
        match decoder.decode(&junk) {
            Ok(None) | Err(_) => {}
            Ok(Some(_)) => panic!("garbage decoded into a picture"),
        }
        // And it still works afterwards: one bad unit does not poison the stream.
        let source = test_picture(32, 32);
        let mut encoder = Encoder::new().expect("encoder");
        let bytes = encoder.encode(&source).expect("encode").to_vec();
        assert!(
            decoder.decode(&bytes).expect("decode").is_some(),
            "the decoder did not recover after a bad unit"
        );
    }
}
