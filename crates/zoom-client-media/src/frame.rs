//! One decoded frame, in the format decoders produce.
//!
//! I420 (three planes, chroma at half resolution in both directions) is what
//! H.264 decoders hand back and what a YUV shader samples. A renderer that wants
//! RGBA has to convert, and that conversion is a CPU walk over every pixel —
//! which is precisely the cost M1 compares against sampling the planes on the
//! GPU. Keeping the frame in I420 until a consumer asks for something else is
//! what makes that comparison honest, and it is also what keeps 25 tiles
//! affordable: 640×360 I420 is 1.5 bytes per pixel, RGBA is 4.

/// A decoded picture: full-resolution luma, half-resolution chroma.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YuvFrame {
    pub width: u32,
    pub height: u32,
    /// `width * height` bytes.
    pub y: Vec<u8>,
    /// `(width/2) * (height/2)` bytes.
    pub u: Vec<u8>,
    /// `(width/2) * (height/2)` bytes.
    pub v: Vec<u8>,
}

impl YuvFrame {
    /// An all-black frame. Dimensions must be even: I420 has no way to express a
    /// half-pixel of chroma, and every encoder the SFU takes uses even sizes.
    pub fn black(width: u32, height: u32) -> Self {
        assert!(
            width.is_multiple_of(2) && height.is_multiple_of(2),
            "I420 needs even dimensions, got {width}x{height}"
        );
        let luma = (width * height) as usize;
        let chroma = luma / 4;
        Self {
            width,
            height,
            y: vec![16; luma],
            u: vec![128; chroma],
            v: vec![128; chroma],
        }
    }

    pub fn luma_len(&self) -> usize {
        (self.width * self.height) as usize
    }

    pub fn chroma_len(&self) -> usize {
        self.luma_len() / 4
    }

    /// The whole frame as RGBA, for a renderer that wants pixels rather than
    /// planes. Rec.601 limited-range coefficients: the same mapping a video
    /// shader would do, on the CPU, which is the point of measuring it.
    pub fn to_rgba(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.luma_len() * 4);
        let stride = self.width as usize;
        let cstride = (self.width / 2) as usize;
        for row in 0..self.height as usize {
            for col in 0..self.width as usize {
                let y = f32::from(self.y[row * stride + col]);
                let ci = (row / 2) * cstride + col / 2;
                let u = f32::from(self.u[ci]) - 128.0;
                let v = f32::from(self.v[ci]) - 128.0;
                let c = 1.164 * (y - 16.0);
                let r = (c + 1.596 * v).clamp(0.0, 255.0);
                let g = (c - 0.392 * u - 0.813 * v).clamp(0.0, 255.0);
                let b = (c + 2.017 * u).clamp(0.0, 255.0);
                out.extend_from_slice(&[r as u8, g as u8, b as u8, 255]);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_is_a_valid_i420_frame() {
        let f = YuvFrame::black(640, 360);
        assert_eq!(f.y.len(), f.luma_len());
        assert_eq!(f.u.len(), f.chroma_len());
        assert_eq!(f.v.len(), f.chroma_len());
        assert_eq!(f.luma_len(), 640 * 360);
    }

    #[test]
    fn odd_dimensions_are_refused_rather_than_silently_dropped() {
        let panicked = std::panic::catch_unwind(|| YuvFrame::black(641, 360)).is_err();
        assert!(panicked, "641 wide should not be accepted");
    }

    #[test]
    fn conversion_is_full_size_rgba() {
        let f = YuvFrame::black(4, 2);
        let rgba = f.to_rgba();
        assert_eq!(rgba.len(), 4 * 2 * 4);
        // Limited-range black is (0,0,0), and alpha is opaque.
        assert_eq!(&rgba[0..4], &[0, 0, 0, 255]);
    }

    #[test]
    fn conversion_maps_chroma_to_colour() {
        let mut f = YuvFrame::black(2, 2);
        // Full-range white luma, neutral chroma.
        f.y.iter_mut().for_each(|b| *b = 235);
        let rgba = f.to_rgba();
        // 1.164 * (235 - 16) is 254.9, so full-scale white lands one step under
        // 255 — the standard's own rounding, not an off-by-one here.
        assert!(
            rgba[0] >= 250 && rgba[1] >= 250 && rgba[2] >= 250,
            "{rgba:?}"
        );

        // Push V up: red should rise above green, and blue should not.
        let mut warm = f.clone();
        warm.v.iter_mut().for_each(|b| *b = 200);
        let warm_rgba = warm.to_rgba();
        assert!(warm_rgba[0] >= warm_rgba[1], "red >= green on +V");
        assert!(warm_rgba[0] > warm_rgba[2], "red > blue on +V");
    }
}
