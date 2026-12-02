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
    ///
    /// Allocates a fresh buffer. A frame loop that converts every frame should
    /// call [`to_rgba_into`](Self::to_rgba_into) instead and keep the buffer:
    /// 25 tiles at 640×360 is 23 MB a frame, and re-allocating that at 30 fps
    /// measures the allocator as much as the conversion.
    pub fn to_rgba(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.to_rgba_into(&mut out);
        out
    }

    /// The conversion behind [`to_rgba`](Self::to_rgba), writing into an
    /// existing buffer.
    ///
    /// Fixed-point rather than `f32`: the coefficients are the standard's
    /// 298/409/100/208/516 over 256, which is what a C decoder's colour
    /// conversion does. The `f32` version this replaced spent most of its time
    /// on float multiplies for an 8-bit result, and a measurement of the
    /// *renderer* must not be a measurement of that.
    pub fn to_rgba_into(&self, out: &mut Vec<u8>) {
        let pixels = self.luma_len();
        out.clear();
        out.resize(pixels * 4, 255);
        let stride = self.width as usize;
        let cstride = (self.width / 2) as usize;

        for row in 0..self.height as usize {
            let y_row = &self.y[row * stride..(row + 1) * stride];
            let c_row = (row / 2) * cstride;
            let u_row = &self.u[c_row..c_row + cstride];
            let v_row = &self.v[c_row..c_row + cstride];
            let out_row = &mut out[row * stride * 4..(row + 1) * stride * 4];

            // Chroma is one sample per 2×2 luma block, so its three
            // contributions are computed once and spent on both pixels. Two
            // pixels per iteration also drops half the index arithmetic; at
            // 25 tiles this loop is 11.5 ms of a 13 ms frame — 88 % of the
            // budget, measured by `examples/convert_cost.rs`.
            for (pair, quad) in out_row.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                let u = i32::from(u_row[pair]) - 128;
                let v = i32::from(v_row[pair]) - 128;
                let r0 = 409 * v + 128;
                let g0 = 128 - 100 * u - 208 * v;
                let b0 = 516 * u + 128;

                let y0 = LUMA[y_row[pair * 2] as usize];
                let y1 = LUMA[y_row[pair * 2 + 1] as usize];

                // Alpha (index 3 and 7) is already 255 from the resize.
                quad[0] = clamp8((y0 + r0) >> 8);
                quad[1] = clamp8((y0 + g0) >> 8);
                quad[2] = clamp8((y0 + b0) >> 8);
                quad[4] = clamp8((y1 + r0) >> 8);
                quad[5] = clamp8((y1 + g0) >> 8);
                quad[6] = clamp8((y1 + b0) >> 8);
            }
        }
    }
}

/// The plane layout `YuvFrame` already has, said in the terms a codec library
/// speaks: dimensions, a stride per plane, and three slices.
///
/// Both directions use it — the decoder's output is copied into a `YuvFrame`
/// through these accessors, and the encoder (M3) takes a `YuvFrame` through
/// them. The stride is the frame's width because a `YuvFrame` is packed: no
/// row padding, which is the point of owning a frame instead of borrowing a
/// decoder's buffer.
impl openh264::formats::YUVSource for YuvFrame {
    fn dimensions(&self) -> (usize, usize) {
        (self.width as usize, self.height as usize)
    }

    fn strides(&self) -> (usize, usize, usize) {
        let w = self.width as usize;
        (w, w / 2, w / 2)
    }

    fn y(&self) -> &[u8] {
        &self.y
    }

    fn u(&self) -> &[u8] {
        &self.u
    }

    fn v(&self) -> &[u8] {
        &self.v
    }
}

/// `298 * (y - 16)` for every luma byte: one table read replaces a multiply and
/// a subtract for each pixel.
const LUMA: [i32; 256] = {
    let mut table = [0i32; 256];
    let mut i = 0;
    while i < 256 {
        table[i] = 298 * (i as i32 - 16);
        i += 1;
    }
    table
};

#[inline]
pub(crate) fn clamp8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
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
    fn the_reused_buffer_says_exactly_what_the_fresh_one_says() {
        let mut f = YuvFrame::black(8, 4);
        f.y.iter_mut()
            .enumerate()
            .for_each(|(i, b)| *b = (i % 235) as u8);
        f.u.iter_mut().for_each(|b| *b = 90);
        f.v.iter_mut().for_each(|b| *b = 180);

        let fresh = f.to_rgba();
        // A buffer that starts dirty and too large: the contract is that every
        // byte is rewritten, not just the ones that differ.
        let mut reused = vec![7u8; fresh.len() + 64];
        f.to_rgba_into(&mut reused);
        assert_eq!(reused.len(), fresh.len());
        assert_eq!(reused, fresh);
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

        // Push V up from a mid-grey luma: red should rise above green, and blue
        // should not. The base is mid-grey on purpose — on the white above, blue
        // is already saturated at 255, so +V cannot lift red past it and only
        // drops green. A mid value leaves red, green and blue all free to move.
        let mut warm = YuvFrame::black(2, 2);
        warm.y.iter_mut().for_each(|b| *b = 128);
        warm.v.iter_mut().for_each(|b| *b = 200);
        let warm_rgba = warm.to_rgba();
        assert!(warm_rgba[0] >= warm_rgba[1], "red >= green on +V");
        assert!(warm_rgba[0] > warm_rgba[2], "red > blue on +V");
    }
}
