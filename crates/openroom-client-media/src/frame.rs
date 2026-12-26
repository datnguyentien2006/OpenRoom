//! One decoded frame, in the format decoders produce.
//!
//! I420 (three planes, chroma at half resolution in both directions) is what
//! H.264 decoders hand back and what a YUV shader samples. A renderer that wants
//! RGBA has to convert, and that conversion is a CPU walk over every pixel —
//! which is precisely the cost M1 compares against sampling the planes on the
//! GPU. Keeping the frame in I420 until a consumer asks for something else is
//! what makes that comparison honest, and it is also what keeps 25 tiles
//! affordable: 640x360 I420 is 1.5 bytes per pixel, RGBA is 4.
//!
//! [`Nv12Frame`] and [`PackedFrame`] are the two other shapes a producer can
//! hand the renderer without a CPU format conversion: NV12 keeps the chroma
//! interleaved (one `Rg8Unorm` upload instead of a CPU de-interleave), and a
//! packed frame is uploaded as-is when a caller already has RGBA/BGRA.

use std::fmt;
use std::sync::Arc;

use crate::pool::FrameBufferPool;

/// The YUV-to-RGB matrix and luma range a picture was encoded with.
///
/// A decoder emits Rec.601 limited range, which is the default and what
/// [`YuvFrame::to_rgba`] has always used. A caller that knows its source is
/// BT.709, or is full range, can say so and get the matching coefficients. The
/// renderer uploads them as a uniform, so this is the single place the numbers
/// live.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorMatrix {
    /// Rec.601, 16..235 luma (the decoder's default).
    #[default]
    Bt601Limited,
    /// Rec.601, 0..255 luma.
    Bt601Full,
    /// Rec.709, 16..235 luma.
    Bt709Limited,
    /// Rec.709, 0..255 luma.
    Bt709Full,
}

/// The fixed-point coefficients a YUV-to-RGB conversion needs, scaled by 256.
///
/// `R = (y_gain * (Y - y_offset) + rv * (V - 128)) >> 8`, and so on: the same
/// form [`YuvFrame::to_rgba`] spells out for Rec.601 limited range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YuvCoefficients {
    /// Multiplies the luma after subtracting `y_offset`.
    pub y_gain: i32,
    /// Luma black level: 16 limited range, 0 full range.
    pub y_offset: i32,
    /// Red coefficient on the V difference.
    pub rv: i32,
    /// Green coefficient on the U difference.
    pub gu: i32,
    /// Green coefficient on the V difference.
    pub gv: i32,
    /// Blue coefficient on the U difference.
    pub bu: i32,
}

impl ColorMatrix {
    /// The coefficients for this matrix, in the fixed-point form above.
    pub fn coefficients(self) -> YuvCoefficients {
        match self {
            // 255/219 = 1.164 and the standard 601 chroma weights, over 256.
            ColorMatrix::Bt601Limited => YuvCoefficients {
                y_gain: 298,
                y_offset: 16,
                rv: 409,
                gu: 100,
                gv: 208,
                bu: 516,
            },
            ColorMatrix::Bt601Full => YuvCoefficients {
                y_gain: 256,
                y_offset: 0,
                rv: 359,
                gu: 88,
                gv: 183,
                bu: 454,
            },
            // 709 limited shares 601's 219/224 luma stretch, but its own chroma
            // weights are stretched by 255/224 too, exactly as the 601 limited
            // arm is; that is what separates them from the full-range 709 weights
            // below (403/48/120/475).
            ColorMatrix::Bt709Limited => YuvCoefficients {
                y_gain: 298,
                y_offset: 16,
                rv: 459,
                gu: 55,
                gv: 136,
                bu: 541,
            },
            ColorMatrix::Bt709Full => YuvCoefficients {
                y_gain: 256,
                y_offset: 0,
                rv: 403,
                gu: 48,
                gv: 120,
                bu: 475,
            },
        }
    }
}

/// A decoded picture: full-resolution luma, half-resolution chroma.
pub struct YuvFrame {
    pub width: u32,
    pub height: u32,
    /// `width * height` bytes.
    pub y: Vec<u8>,
    /// `(width/2) * (height/2)` bytes.
    pub u: Vec<u8>,
    /// `(width/2) * (height/2)` bytes.
    pub v: Vec<u8>,
    /// The pool the planes came from, if any. Private: it is an ownership fact,
    /// not part of the picture, and comparing two frames ignores it.
    pool: Option<Arc<FrameBufferPool>>,
}

impl YuvFrame {
    /// A frame from planes the caller already owns. Unpooled: the planes are
    /// simply dropped when the frame is.
    pub fn from_planes(width: u32, height: u32, y: Vec<u8>, u: Vec<u8>, v: Vec<u8>) -> Self {
        Self {
            width,
            height,
            y,
            u,
            v,
            pool: None,
        }
    }

    /// An all-black frame. Dimensions must be even: I420 has no way to express a
    /// half-pixel of chroma, and every encoder the SFU takes uses even sizes.
    pub fn black(width: u32, height: u32) -> Self {
        assert!(
            width.is_multiple_of(2) && height.is_multiple_of(2),
            "I420 needs even dimensions, got {width}x{height}"
        );
        let luma = (width * height) as usize;
        let chroma = luma / 4;
        Self::from_planes(
            width,
            height,
            vec![16; luma],
            vec![128; chroma],
            vec![128; chroma],
        )
    }

    /// An empty frame sized for `width`x`height`, with its three planes taken
    /// from the process-wide buffer pool. The planes come back at full length; a
    /// recycled plane may still hold the previous frame's bytes, so a producer
    /// overwrites every sample, and the pool takes the buffers back when this
    /// frame is dropped.
    ///
    /// This is the allocation path the camera, screen and decoder conversions
    /// use, so steady-state streaming reuses plane buffers instead of allocating
    /// three fresh `Vec`s per frame.
    pub fn pooled(width: u32, height: u32) -> Self {
        Self::pooled_with(Arc::clone(crate::pool::global()), width, height)
    }

    /// [`pooled`](Self::pooled) against a caller-supplied pool, for tests and for
    /// a caller that wants its own bounded pool.
    pub fn pooled_with(pool: Arc<FrameBufferPool>, width: u32, height: u32) -> Self {
        assert!(
            width.is_multiple_of(2) && height.is_multiple_of(2),
            "I420 needs even dimensions, got {width}x{height}"
        );
        let luma = (width * height) as usize;
        let chroma = luma / 4;
        let mut y = pool.acquire(luma);
        y.resize(luma, 0);
        let mut u = pool.acquire(chroma);
        u.resize(chroma, 0);
        let mut v = pool.acquire(chroma);
        v.resize(chroma, 0);
        Self {
            width,
            height,
            y,
            u,
            v,
            pool: Some(pool),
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
    /// 25 tiles at 640x360 is 23 MB a frame, and re-allocating that at 30 fps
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

            // Chroma is one sample per 2x2 luma block, so its three
            // contributions are computed once and spent on both pixels. Two
            // pixels per iteration also drops half the index arithmetic; at
            // 25 tiles this loop is 11.5 ms of a 13 ms frame - 88 % of the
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

    /// Whether the three planes match the declared size. A malformed frame is
    /// refused by the renderer rather than uploaded.
    pub fn is_valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.width.is_multiple_of(2)
            && self.height.is_multiple_of(2)
            && self.y.len() == self.luma_len()
            && self.u.len() == self.chroma_len()
            && self.v.len() == self.chroma_len()
    }

    /// [`to_rgba`](Self::to_rgba) under a caller-chosen colour matrix. The
    /// default is Rec.601 limited range, what a decoder produces; this exists so
    /// a 709 or full-range source can be measured against the same conversion
    /// the shader performs.
    pub fn to_rgba_with(&self, matrix: ColorMatrix) -> Vec<u8> {
        let mut out = Vec::new();
        self.rgba_into_with(matrix, &mut out);
        out
    }

    /// The generic conversion behind [`to_rgba_with`](Self::to_rgba_with):
    /// fixed-point like [`to_rgba_into`](Self::to_rgba_into), but with the
    /// coefficients of the chosen matrix instead of the constant 601 set.
    pub fn rgba_into_with(&self, matrix: ColorMatrix, out: &mut Vec<u8>) {
        let c = matrix.coefficients();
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

            for (pair, quad) in out_row.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                let u = i32::from(u_row[pair]) - 128;
                let v = i32::from(v_row[pair]) - 128;
                let yr0 = c.y_gain * (i32::from(y_row[pair * 2]) - c.y_offset);
                let yr1 = c.y_gain * (i32::from(y_row[pair * 2 + 1]) - c.y_offset);
                let r = c.rv * v + 128;
                let g = 128 - c.gu * u - c.gv * v;
                let b = c.bu * u + 128;
                quad[0] = clamp8((yr0 + r) >> 8);
                quad[1] = clamp8((yr0 + g) >> 8);
                quad[2] = clamp8((yr0 + b) >> 8);
                quad[4] = clamp8((yr1 + r) >> 8);
                quad[5] = clamp8((yr1 + g) >> 8);
                quad[6] = clamp8((yr1 + b) >> 8);
            }
        }
    }
}

impl Drop for YuvFrame {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.take() {
            pool.release(std::mem::take(&mut self.y));
            pool.release(std::mem::take(&mut self.u));
            pool.release(std::mem::take(&mut self.v));
        }
    }
}

impl Clone for YuvFrame {
    /// A deep copy. A pooled frame makes its copy through the pool, so the copy
    /// checks buffers out (and returns them on drop) exactly like any other
    /// pooled frame — a plain `Vec` copy would hand buffers back that the pool
    /// never lent, which would drive the `live` counter negative. An unpooled
    /// frame copies plainly, and so does a pooled frame whose plane lengths no
    /// longer match its declared size (a truncated plane): the pooled copy's
    /// `copy_from_slice` would panic on the mismatch.
    fn clone(&self) -> Self {
        match &self.pool {
            Some(pool)
                if self.y.len() == self.luma_len()
                    && self.u.len() == self.chroma_len()
                    && self.v.len() == self.chroma_len() =>
            {
                let mut copy = Self::pooled_with(Arc::clone(pool), self.width, self.height);
                copy.y.copy_from_slice(&self.y);
                copy.u.copy_from_slice(&self.u);
                copy.v.copy_from_slice(&self.v);
                copy
            }
            _ => Self::from_planes(
                self.width,
                self.height,
                self.y.clone(),
                self.u.clone(),
                self.v.clone(),
            ),
        }
    }
}

impl PartialEq for YuvFrame {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width
            && self.height == other.height
            && self.y == other.y
            && self.u == other.u
            && self.v == other.v
    }
}

impl Eq for YuvFrame {}

impl fmt::Debug for YuvFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("YuvFrame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("y", &self.y)
            .field("u", &self.u)
            .field("v", &self.v)
            .finish()
    }
}

/// A semi-planar NV12 picture: full-resolution luma, then interleaved chroma.
///
/// NV12 stores `U` and `V` for a 2x2 block in one two-byte pair, so the chroma
/// plane is `width * height / 2` bytes and a renderer uploads it as a single
/// `Rg8Unorm` texture. That removes the CPU de-interleave `nv12_to_i420` does
/// today; the bytes on the bus are the same 1.5 per pixel as I420.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nv12Frame {
    pub width: u32,
    pub height: u32,
    /// `width * height` bytes.
    pub y: Vec<u8>,
    /// `(width/2) * (height/2) * 2` bytes: `U, V` per 2x2 block.
    pub uv: Vec<u8>,
}

impl Nv12Frame {
    /// An all-black NV12 frame (Y = 16, chroma neutral).
    pub fn black(width: u32, height: u32) -> Self {
        assert!(
            width.is_multiple_of(2) && height.is_multiple_of(2),
            "NV12 needs even dimensions, got {width}x{height}"
        );
        let luma = (width * height) as usize;
        Self {
            width,
            height,
            y: vec![16; luma],
            uv: vec![128; luma / 2],
        }
    }

    pub fn luma_len(&self) -> usize {
        (self.width * self.height) as usize
    }

    pub fn chroma_len(&self) -> usize {
        self.luma_len() / 2
    }

    /// A frame from planes the caller already owns (the native NV12 layout).
    pub fn from_planes(width: u32, height: u32, y: Vec<u8>, uv: Vec<u8>) -> Self {
        Self {
            width,
            height,
            y,
            uv,
        }
    }

    /// Whether the planes match the declared size. A malformed frame is refused
    /// by the renderer rather than uploaded.
    pub fn is_valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.width.is_multiple_of(2)
            && self.height.is_multiple_of(2)
            && self.y.len() == self.luma_len()
            && self.uv.len() == self.chroma_len()
    }

    /// The picture as RGBA, Rec.601 limited range: the CPU mirror the renderer's
    /// NV12 path is measured against. Chroma is interleaved `U, V` per 2x2 block.
    pub fn to_rgba(&self) -> Vec<u8> {
        self.to_rgba_with(ColorMatrix::default())
    }

    /// [`to_rgba`](Self::to_rgba) under a caller-chosen colour matrix.
    pub fn to_rgba_with(&self, matrix: ColorMatrix) -> Vec<u8> {
        let mut out = Vec::new();
        self.to_rgba_into(&mut out, matrix);
        out
    }

    /// The conversion behind [`to_rgba_with`](Self::to_rgba_with), writing into
    /// a reused buffer: fixed-point integer arithmetic over 2x2 chroma blocks
    /// (one `U, V` pair shared by both pixels of each pair, as in
    /// [`YuvFrame::to_rgba_into`]), so a caller that converts every frame does
    /// not allocate per frame.
    pub fn to_rgba_into(&self, out: &mut Vec<u8>, matrix: ColorMatrix) {
        let c = matrix.coefficients();
        let w = self.width as usize;
        let pixels = w * self.height as usize;
        out.clear();
        out.resize(pixels * 4, 255);

        for row in 0..self.height as usize {
            let yrow = row * w;
            let uvrow = (row / 2) * w;
            let out_row = &mut out[yrow * 4..(yrow + w) * 4];
            for (pair, quad) in out_row.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                let uv = uvrow + pair * 2;
                let u = i32::from(self.uv[uv]) - 128;
                let v = i32::from(self.uv[uv + 1]) - 128;
                let yr0 = c.y_gain * (i32::from(self.y[yrow + pair * 2]) - c.y_offset);
                let yr1 = c.y_gain * (i32::from(self.y[yrow + pair * 2 + 1]) - c.y_offset);
                let r = c.rv * v + 128;
                let g = 128 - c.gu * u - c.gv * v;
                let b = c.bu * u + 128;
                // Alpha (index 3 and 7) is already 255 from the resize.
                quad[0] = clamp8((yr0 + r) >> 8);
                quad[1] = clamp8((yr0 + g) >> 8);
                quad[2] = clamp8((yr0 + b) >> 8);
                quad[4] = clamp8((yr1 + r) >> 8);
                quad[5] = clamp8((yr1 + g) >> 8);
                quad[6] = clamp8((yr1 + b) >> 8);
            }
        }
    }
}

/// The byte order of a [`PackedFrame`]'s four-byte pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackedOrder {
    /// Red, green, blue, alpha.
    Rgba,
    /// Blue, green, red, alpha.
    Bgra,
}

/// A packed 4-byte-per-pixel picture. Uploaded as one `Rgba8Unorm`/`Bgra8Unorm`
/// texture with no conversion; a caller that already has RGBA or BGRA avoids a
/// CPU walk to I420.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackedFrame {
    pub width: u32,
    pub height: u32,
    pub order: PackedOrder,
    pub pixels: Vec<u8>,
}

impl PackedFrame {
    /// A black, opaque packed frame.
    pub fn black(width: u32, height: u32, order: PackedOrder) -> Self {
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Self {
            width,
            height,
            order,
            pixels,
        }
    }

    pub fn byte_len(&self) -> usize {
        (self.width * self.height * 4) as usize
    }

    /// Whether `pixels` matches the declared size.
    pub fn is_valid(&self) -> bool {
        self.width > 0 && self.height > 0 && self.pixels.len() == self.byte_len()
    }

    /// The picture as RGBA. A packed frame is already RGB, so this only swaps
    /// the channels of a BGRA source; no matrix is involved.
    pub fn to_rgba(&self) -> Vec<u8> {
        let mut out = self.pixels.clone();
        if self.order == PackedOrder::Bgra {
            for px in out.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }
        out
    }
}

/// A picture in any of the three shapes a producer can hand the renderer
/// without a CPU format conversion: planar I420, semi-planar NV12, or packed
/// RGBA/BGRA. The renderer uploads the planes as they are and does the colour
/// conversion in the fragment shader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    /// Three planes: Y, U, V.
    I420(YuvFrame),
    /// Two planes: Y, then interleaved UV.
    Nv12(Nv12Frame),
    /// One packed four-byte-per-pixel plane.
    Packed(PackedFrame),
}

impl Frame {
    /// The picture's width in pixels.
    pub fn width(&self) -> u32 {
        match self {
            Frame::I420(f) => f.width,
            Frame::Nv12(f) => f.width,
            Frame::Packed(f) => f.width,
        }
    }

    /// The picture's height in pixels.
    pub fn height(&self) -> u32 {
        match self {
            Frame::I420(f) => f.height,
            Frame::Nv12(f) => f.height,
            Frame::Packed(f) => f.height,
        }
    }

    /// Whether the planes match the declared size.
    pub fn is_valid(&self) -> bool {
        match self {
            Frame::I420(f) => f.is_valid(),
            Frame::Nv12(f) => f.is_valid(),
            Frame::Packed(f) => f.is_valid(),
        }
    }

    /// The picture as RGBA, Rec.601 limited range.
    pub fn to_rgba(&self) -> Vec<u8> {
        self.to_rgba_with(ColorMatrix::default())
    }

    /// The picture as RGBA under a caller-chosen colour matrix. A packed frame
    /// carries RGB already, so the matrix does not apply to it.
    pub fn to_rgba_with(&self, matrix: ColorMatrix) -> Vec<u8> {
        match self {
            Frame::I420(f) => f.to_rgba_with(matrix),
            Frame::Nv12(f) => f.to_rgba_with(matrix),
            Frame::Packed(f) => f.to_rgba(),
        }
    }
}

/// The plane layout `YuvFrame` already has, said in the terms a codec library
/// speaks: dimensions, a stride per plane, and three slices.
///
/// Both directions use it - the decoder's output is copied into a `YuvFrame`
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
        assert!(
            rgba[0] >= 250 && rgba[1] >= 250 && rgba[2] >= 250,
            "{rgba:?}"
        );

        let mut warm = YuvFrame::black(2, 2);
        warm.y.iter_mut().for_each(|b| *b = 128);
        warm.v.iter_mut().for_each(|b| *b = 200);
        let warm_rgba = warm.to_rgba();
        assert!(warm_rgba[0] >= warm_rgba[1], "red >= green on +V");
        assert!(warm_rgba[0] > warm_rgba[2], "red > blue on +V");
    }

    #[test]
    fn a_pooled_frame_returns_its_planes_when_dropped() {
        let pool = Arc::new(FrameBufferPool::new(8));
        let (y_len, c_len) = ((8 * 4) as usize, (4 * 2) as usize);
        {
            let frame = YuvFrame::pooled_with(Arc::clone(&pool), 8, 4);
            assert_eq!(frame.y.len(), y_len);
            assert_eq!(frame.u.len(), c_len);
        }
        // Dropping the frame returns all three planes; the bucket sizes match.
        assert_eq!(pool.free_count(y_len), 1, "luma plane recycled");
        assert_eq!(pool.free_count(c_len), 2, "both chroma planes recycled");
        assert_eq!(pool.stats().live, 0);
    }

    #[test]
    fn a_cloned_pooled_frame_keeps_the_pool_balanced() {
        // A clone of a pooled frame takes its own buffers from the pool, so
        // dropping it returns what it borrowed. A plain `Vec` copy would return
        // buffers the pool never lent, and `live` would go negative.
        let pool = Arc::new(FrameBufferPool::new(8));
        let frame = YuvFrame::pooled_with(Arc::clone(&pool), 8, 4);
        let live = pool.stats().live;
        assert_eq!(live, 3, "the original borrowed three planes");
        let copy = frame.clone();
        assert_eq!(pool.stats().live, live + 3, "the clone borrowed three more");
        assert_eq!(copy, frame, "the clone is the same picture");
        drop(copy);
        assert_eq!(pool.stats().live, live, "the clone returned its three");
        drop(frame);
        assert_eq!(pool.stats().live, 0, "everything is back");
    }

    #[test]
    fn cloning_a_pooled_frame_with_mismatched_plane_lengths_does_not_panic() {
        // A pooled frame whose luma plane was truncated to a length the declared
        // size no longer matches: the pooled clone's `copy_from_slice` would
        // panic, so the clone falls back to a plain copy.
        let pool = Arc::new(FrameBufferPool::new(8));
        let mut frame = YuvFrame::pooled_with(Arc::clone(&pool), 4, 2);
        frame.y.truncate(1);
        let clone = frame.clone();
        assert_eq!(clone.y, frame.y, "the short plane is copied as-is");
        assert_eq!(clone.width, 4);
    }

    #[test]
    fn pooled_and_black_frames_compare_equal_when_the_pixels_match() {
        // A pooled frame and an unpooled one with the same bytes are equal: the
        // pool is an ownership detail, not part of the picture.
        let a = YuvFrame::black(4, 2);
        let b = YuvFrame::from_planes(4, 2, a.y.clone(), a.u.clone(), a.v.clone());
        assert_eq!(a, b);
    }

    #[test]
    fn malformed_nv12_and_packed_frames_are_rejected() {
        let mut frame = Nv12Frame::black(4, 2);
        assert!(frame.is_valid());
        frame.uv.truncate(1);
        assert!(!frame.is_valid(), "a short chroma plane is not valid");

        let mut packed = PackedFrame::black(3, 3, PackedOrder::Bgra);
        assert!(packed.is_valid());
        packed.pixels.truncate(3);
        assert!(!packed.is_valid(), "a short packed plane is not valid");
    }

    /// A flat I420 picture: every luma byte `y`, every chroma byte `u`/`v`.
    fn i420_from(width: u32, height: u32, y: u8, u: u8, v: u8) -> YuvFrame {
        let mut f = YuvFrame::black(width, height);
        f.y.fill(y);
        f.u.fill(u);
        f.v.fill(v);
        f
    }

    /// The same picture in NV12: one `u, v` pair per 2x2 block.
    fn nv12_from(width: u32, height: u32, y: u8, u: u8, v: u8) -> Nv12Frame {
        let mut f = Nv12Frame::black(width, height);
        f.y.fill(y);
        for pair in f.uv.as_chunks_mut::<2>().0 {
            pair[0] = u;
            pair[1] = v;
        }
        f
    }

    #[test]
    fn each_colour_matrix_puts_black_and_white_where_the_standard_does() {
        for matrix in [
            ColorMatrix::Bt601Limited,
            ColorMatrix::Bt601Full,
            ColorMatrix::Bt709Limited,
            ColorMatrix::Bt709Full,
        ] {
            let full = matches!(matrix, ColorMatrix::Bt601Full | ColorMatrix::Bt709Full);
            let (black_y, white_y) = if full { (0u8, 255u8) } else { (16u8, 235u8) };
            let black = i420_from(2, 2, black_y, 128, 128).to_rgba_with(matrix);
            assert_eq!(&black[0..3], &[0, 0, 0], "{matrix:?} black is not black");
            let white = i420_from(2, 2, white_y, 128, 128).to_rgba_with(matrix);
            assert!(
                white[0..3].iter().all(|c| *c >= 254),
                "{matrix:?} white is not white: {white:?}"
            );
        }
    }

    #[test]
    fn the_709_and_601_matrices_disagree_on_a_coloured_pixel() {
        // Magenta-ish chroma: maximal +V, minimal U.
        let frame = i420_from(2, 2, 128, 16, 240);
        let r601 = frame.to_rgba_with(ColorMatrix::Bt601Limited);
        let r709 = frame.to_rgba_with(ColorMatrix::Bt709Limited);
        assert_ne!(r601[0..3], r709[0..3], "601 and 709 must differ on chroma");
        for rgb in [r601, r709] {
            assert!(rgb[0] > rgb[1], "red should beat green on +V: {rgb:?}");
        }
    }

    #[test]
    fn the_709_limited_matrix_uses_limited_range_chroma() {
        // 709 limited is not 709 full: a 16..235 source stretches its chroma by
        // 255/224, so the two arms carry different weights. This pins the
        // limited arm exactly, on a mid-tone that does not clip.
        assert_eq!(
            ColorMatrix::Bt709Limited.coefficients(),
            YuvCoefficients {
                y_gain: 298,
                y_offset: 16,
                rv: 459,
                gu: 55,
                gv: 136,
                bu: 541,
            }
        );
        let frame = i420_from(2, 2, 100, 128, 200);
        assert_eq!(
            &frame.to_rgba_with(ColorMatrix::Bt709Limited)[0..3],
            &[227, 60, 98],
            "709 limited chroma is the 255/224 stretch, not the full-range one"
        );
        assert_eq!(
            &frame.to_rgba_with(ColorMatrix::Bt709Full)[0..3],
            &[213, 66, 100],
            "709 full leaves the mid-tone unstretched"
        );
    }

    #[test]
    fn a_full_range_matrix_does_not_stretch_or_clip_the_luma() {
        // Mid-grey luma is mid-grey in full range, but lifted towards white in
        // limited range (16 is black), which is why the range is carried.
        let full = i420_from(2, 2, 128, 128, 128).to_rgba_with(ColorMatrix::Bt601Full);
        assert_eq!(full[0], 128);
        let limited = i420_from(2, 2, 128, 128, 128).to_rgba_with(ColorMatrix::Bt601Limited);
        assert!(
            limited[0] > 128,
            "limited range lifts 128 towards white: {limited:?}"
        );
    }

    #[test]
    fn nv12_and_i420_of_the_same_picture_agree() {
        for matrix in [ColorMatrix::Bt601Limited, ColorMatrix::Bt709Full] {
            let i = i420_from(8, 4, 100, 90, 200);
            let n = nv12_from(8, 4, 100, 90, 200);
            assert_eq!(
                i.to_rgba_with(matrix),
                n.to_rgba_with(matrix),
                "{matrix:?}: the I420 and NV12 paths disagree"
            );
        }
    }

    #[test]
    fn nv12_reused_buffer_matches_fresh_conversion() {
        let mut f = Nv12Frame::black(8, 4);
        f.y.iter_mut()
            .enumerate()
            .for_each(|(i, b)| *b = (i % 235) as u8);
        for (i, pair) in f.uv.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            pair[0] = (60 + i * 3) as u8;
            pair[1] = (200 - i * 2) as u8;
        }
        for matrix in [
            ColorMatrix::Bt601Limited,
            ColorMatrix::Bt601Full,
            ColorMatrix::Bt709Limited,
            ColorMatrix::Bt709Full,
        ] {
            let fresh = f.to_rgba_with(matrix);
            // A buffer that starts dirty and too large: every byte is rewritten.
            let mut reused = vec![7u8; fresh.len() + 64];
            f.to_rgba_into(&mut reused, matrix);
            assert_eq!(reused.len(), fresh.len());
            assert_eq!(reused, fresh, "{matrix:?}: reused buffer disagrees");
        }
    }

    #[test]
    fn a_bgra_packed_frame_swaps_to_rgba() {
        let mut bgra = PackedFrame::black(2, 1, PackedOrder::Bgra);
        bgra.pixels[0..4].copy_from_slice(&[10, 20, 30, 255]);
        assert_eq!(&bgra.to_rgba()[0..4], &[30, 20, 10, 255]);
        let mut rgba = PackedFrame::black(2, 1, PackedOrder::Rgba);
        rgba.pixels[0..4].copy_from_slice(&[10, 20, 30, 255]);
        assert_eq!(
            &rgba.to_rgba()[0..4],
            &[10, 20, 30, 255],
            "RGBA is unchanged"
        );
    }

    #[test]
    fn short_or_over_long_planes_are_invalid_for_every_format() {
        let mut i = YuvFrame::black(4, 2);
        assert!(Frame::I420(i.clone()).is_valid());
        i.v.push(0);
        assert!(!Frame::I420(i).is_valid(), "an over-long plane is invalid");

        let mut n = Nv12Frame::black(4, 2);
        assert!(Frame::Nv12(n.clone()).is_valid());
        n.uv.truncate(2);
        assert!(
            !Frame::Nv12(n).is_valid(),
            "a short NV12 chroma plane is invalid"
        );

        let mut p = PackedFrame::black(4, 2, PackedOrder::Rgba);
        assert!(Frame::Packed(p.clone()).is_valid());
        p.pixels.truncate(4);
        assert!(
            !Frame::Packed(p).is_valid(),
            "a short packed plane is invalid"
        );
    }

    #[test]
    fn odd_dimensions_are_refused_by_the_planar_constructors() {
        assert!(std::panic::catch_unwind(|| Nv12Frame::black(5, 4)).is_err());
        assert!(std::panic::catch_unwind(|| YuvFrame::black(4, 5)).is_err());
    }
}
