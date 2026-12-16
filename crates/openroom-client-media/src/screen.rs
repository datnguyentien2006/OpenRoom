//! The screen path's pixel conversion: what a capture backend hands back,
//! turned into the [`YuvFrame`] the encoder speaks.
//!
//! Windows Graphics Capture produces a Direct3D 11 texture in BGRA8 — the
//! desktop's native layout, one byte each of blue, green, red and alpha per
//! pixel. The encoder, the SFU and every consumer in this client speak I420.
//! The bridge is one pure function, kept here rather than in `screen_wgc` for
//! the same reason the camera converters live in [`crate::camera`]: it is
//! testable on a machine with no display, which is every machine this project
//! measures on, and the Windows backend is not compiled by the gate.
//!
//! The colour mapping is BT.601 limited range (16–235 luma, 16–240 chroma), the
//! same range the H.264 encoders in this tree expect from a camera's YUV. A
//! screen full of white text lands near 235, not 255, exactly as a camera's
//! would; the decoder's inverse maps it back.
//!
//! Chroma is averaged over each 2×2 block rather than taken from its top-left
//! pixel. At 4:2:0 a block shares one U and one V, and averaging is what keeps
//! a coloured edge from shifting hue as the picture scrolls.

use crate::frame::{YuvFrame, clamp8};

/// Convert a BGRA8 (or BGRX8 — the alpha byte is ignored) image to I420.
///
/// `stride` is the producer's row pitch in bytes and may exceed `width * 4`;
/// every row is read from `stride` bytes into the buffer. Returns `None` for an
/// odd size (I420 cannot express half a chroma sample), a stride narrower than
/// the row, or a buffer too short for the geometry it claims — a short read is a
/// dropped frame, not a reason to panic.
pub fn bgra_to_i420(src: &[u8], width: u32, height: u32, stride: u32) -> Option<YuvFrame> {
    packed_to_i420(src, width, height, stride, PixelOrder::Bgr)
}

/// Which channel is first in a packed 4-byte-per-pixel image, as PipeWire's SPA
/// formats spell it. The fourth byte (`x` or `A`) is ignored: a screen share has
/// no alpha, and Windows Graphics Capture's BGRA reaches the converter the same
/// way. A PipeWire screen stream may negotiate any of the four layouts, so the
/// byte the blue channel sits in is a parameter rather than a fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelOrder {
    /// Blue, green, red — the SPA `BGRx` (8) and `BGRA` (12) layouts.
    Bgr,
    /// Red, green, blue — the SPA `RGBx` (7) and `RGBA` (11) layouts.
    Rgb,
}

/// Convert a packed 4-byte-per-pixel image to I420. [`bgra_to_i420`] is this
/// with [`PixelOrder::Bgr`]; the colour mapping and the input contract are
/// identical, and the only difference is which byte holds red and which holds
/// blue. The screen path's Linux backend negotiates one of the four SPA orders,
/// so the layout is a parameter rather than a fact.
pub fn packed_to_i420(
    src: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    order: PixelOrder,
) -> Option<YuvFrame> {
    // The blue and red byte offsets inside one pixel; green is always the
    // middle byte. Indexing by these instead of hardcoding 0/2 is what lets one
    // converter speak both layouts without a second copy of the maths.
    let (b_off, r_off) = match order {
        PixelOrder::Bgr => (0usize, 2usize),
        PixelOrder::Rgb => (2usize, 0usize),
    };
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 {
        return None;
    }
    let row_bytes = w.checked_mul(4)?;
    let stride = stride as usize;
    if stride < row_bytes || src.len() < stride.checked_mul(h)? {
        return None;
    }

    let (cw, ch) = (w / 2, h / 2);
    // A pooled frame; the loops below write every sample of every plane, so
    // whatever the recycled planes hold is wholly overwritten before publishing.
    let mut frame = YuvFrame::pooled(width, height);
    let y = &mut frame.y;
    let u = &mut frame.u;
    let v = &mut frame.v;

    // Luma is per pixel: Y = 16 + (66 R + 129 G + 25 B) / 256, the BT.601
    // limited-range luma, with the `+ 128` doing the rounding before the shift.
    for row in 0..h {
        let srow = &src[row * stride..row * stride + row_bytes];
        let yrow = row * w;
        for col in 0..w {
            let p = col * 4;
            let b = i32::from(srow[p + b_off]);
            let g = i32::from(srow[p + 1]);
            let r = i32::from(srow[p + r_off]);
            y[yrow + col] = clamp8(((66 * r + 129 * g + 25 * b + 128) >> 8) + 16);
        }
    }

    // Chroma is one sample per 2×2 block: average the block's B, G and R, then
    // apply the same BT.601 chroma matrix.
    for by in 0..ch {
        let row0 = &src[(by * 2) * stride..(by * 2) * stride + row_bytes];
        let row1 = &src[(by * 2 + 1) * stride..(by * 2 + 1) * stride + row_bytes];
        for bx in 0..cw {
            let p = bx * 2 * 4;
            let q = p + 4;
            let b = (i32::from(row0[p + b_off])
                + i32::from(row1[p + b_off])
                + i32::from(row0[q + b_off])
                + i32::from(row1[q + b_off]))
                / 4;
            let g = (i32::from(row0[p + 1])
                + i32::from(row1[p + 1])
                + i32::from(row0[q + 1])
                + i32::from(row1[q + 1]))
                / 4;
            let r = (i32::from(row0[p + r_off])
                + i32::from(row1[p + r_off])
                + i32::from(row0[q + r_off])
                + i32::from(row1[q + r_off]))
                / 4;
            u[by * cw + bx] = clamp8(((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128);
            v[by * cw + bx] = clamp8(((112 * r - 94 * g - 18 * b + 128) >> 8) + 128);
        }
    }

    Some(frame)
}

/// Fit `(width, height)` into a `max_width`×`max_height` box without upscaling,
/// keeping the source's aspect ratio and flooring both axes to even.
///
/// I420 cannot express a half chroma sample, so an odd axis has to go; and a
/// display mode can be one pixel off the box (`1921×1081` into a `1920×1080`
/// send size), so the floor is not hypothetical.
///
/// One scale factor is used for both axes. Clamping each axis independently
/// would turn a 16:10 laptop (`1920×1200`) or a 21:9 ultrawide into the 16:9
/// box's shape and squash the picture; a uniform fit leaves it smaller than the
/// box on one axis instead, and the player scales it to fit.
pub fn fit_even(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    if width == 0 || height == 0 || max_width < 2 || max_height < 2 {
        return (2, 2);
    }
    if width <= max_width && height <= max_height {
        return (even_min2(width), even_min2(height));
    }
    // `max_width * height <= max_height * width` is `max_width/width <=
    // max_height/height` without the division: the width is then the binding
    // axis, and the height follows the same scale. A u64 product because both
    // factors are u32 (a 7680×4320 source still fits).
    let (w, h) =
        if u64::from(max_width) * u64::from(height) <= u64::from(max_height) * u64::from(width) {
            (
                max_width,
                (u64::from(height) * u64::from(max_width) / u64::from(width)) as u32,
            )
        } else {
            (
                (u64::from(width) * u64::from(max_height) / u64::from(height)) as u32,
                max_height,
            )
        };
    (even_min2(w), even_min2(h))
}

/// Floor to even, never below 2: an I420 axis of 0 or 1 has no chroma sample to
/// carry, and every encoder in this tree takes only even, non-empty sizes.
#[inline]
fn even_min2(v: u32) -> u32 {
    (v & !1).max(2)
}

/// Box-downscale a BGRA8 image to `out_w`×`out_h`, then convert to I420.
///
/// This is the screen capture source's resize: a 4K or QHD display is
/// captured at its own size and converted at the encode size, and averaging
/// *every* source pixel in an output pixel's block — rather than dropping the
/// ones between — is what keeps fine text and a moving cursor from aliasing as
/// the picture shrinks. A source that hands back its native frame instead is
/// rescaled by the caller.
/// `out_w`/`out_h` must be even and no larger than the source.
///
/// An odd source size is accepted here even though [`bgra_to_i420`] refuses
/// one: the box average is exactly what absorbs a display mode that is a pixel
/// off the box, which is the case [`fit_even`] produces. The remaining input
/// checks — a stride narrower than a row, a buffer too short for the geometry
/// it claims — match [`bgra_to_i420`] and return `None` rather than panic.
///
/// The pixels take the same BT.601 mapping as [`bgra_to_i420`], applied in
/// one pass over the source straight into the I420 planes (see
/// [`packed_to_i420_fit`]): the result is byte-identical to reducing first
/// and converting the reduced image, and a pass-through
/// (`out_w == width && out_h == height`) is byte-identical to calling
/// [`bgra_to_i420`] directly.
pub fn bgra_to_i420_fit(
    src: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    out_w: u32,
    out_h: u32,
) -> Option<YuvFrame> {
    packed_to_i420_fit(src, width, height, stride, out_w, out_h, PixelOrder::Bgr)
}

/// Box-downscale a packed 4-byte-per-pixel image to `out_w`×`out_h`, then
/// convert to I420. [`bgra_to_i420_fit`] is this with [`PixelOrder::Bgr`], so
/// its doc and its input contract (an odd source size is accepted, the output
/// must be even and no larger than the source, a short buffer returns `None`)
/// describe both. The channel order is the only difference: the box average
/// reads the blue and red bytes at the offsets `order` names — a fixed BGR
/// here would swap the channels of an RGB image.
pub fn packed_to_i420_fit(
    src: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    out_w: u32,
    out_h: u32,
    order: PixelOrder,
) -> Option<YuvFrame> {
    if out_w == width && out_h == height {
        // Nothing to reduce: hand the buffer straight to the plain converter so
        // the pass-through is literally the same code, not merely equal.
        return packed_to_i420(src, width, height, stride, order);
    }
    if out_w == 0 || out_h == 0 || !out_w.is_multiple_of(2) || !out_h.is_multiple_of(2) {
        return None;
    }
    if out_w > width || out_h > height {
        // Upscaling is the encoder's or the compositor's job, never this
        // converter's; asking for more pixels than exist is a caller bug.
        return None;
    }

    let (b_off, r_off) = match order {
        PixelOrder::Bgr => (0usize, 2usize),
        PixelOrder::Rgb => (2usize, 0usize),
    };
    let (w, h) = (width as usize, height as usize);
    let row_bytes = w.checked_mul(4)?;
    let stride = stride as usize;
    if stride < row_bytes || src.len() < stride.checked_mul(h)? {
        return None;
    }

    let (ow, oh) = (out_w as usize, out_h as usize);
    let (cw, ch) = (ow / 2, oh / 2);
    // A pooled frame; the loops below write every sample of every plane, so
    // whatever the recycled planes hold is wholly overwritten before return.
    let mut frame = YuvFrame::pooled(out_w, out_h);

    // One pass over the source, straight into the planes. Each output pixel's
    // block is averaged exactly as the two-pass version averaged it into its
    // scratch image — per-channel sums over the block count, truncating —
    // and luma is that truncated average through the same BT.601 formula
    // [`packed_to_i420`] uses. Chroma then averages the four truncated block
    // averages of a 2x2 output group (the `/ 4` below), which is exactly what
    // [`packed_to_i420`] did to the reduced image: replicating both
    // truncations is what keeps this byte-identical to the two-pass output,
    // where one division over the whole 2x2 footprint could differ by one.
    // The 2x2 groups tile the output — and so the source — without overlap,
    // so every source pixel is read once and no scratch image is allocated.
    // Output-row bands: a tall output is split by chroma rows (each band
    // starts on a whole 2x2 group, so bands never share a source pixel or an
    // output sample) and converted on scoped threads; a small output stays
    // on the calling thread and spawns nothing. The split is safe by
    // construction — each plane is cut with `chunks_mut` into disjoint band
    // slices and the source is shared read-only — so the output is
    // byte-identical to the single-threaded walk either way.
    let band = I420FitBand {
        w,
        h,
        stride,
        row_bytes,
        ow,
        oh,
        cw,
        b_off,
        r_off,
    };
    let workers = if oh >= 360 {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 4)
    } else {
        1
    };
    let bands = workers.min(ch);
    if bands <= 1 {
        fill_i420_fit_band(src, band, 0, &mut frame.y, &mut frame.u, &mut frame.v);
    } else {
        let band_by = ch.div_ceil(bands);
        let y_bands: Vec<&mut [u8]> = frame.y.chunks_mut(band_by * 2 * ow).collect();
        let u_bands: Vec<&mut [u8]> = frame.u.chunks_mut(band_by * cw).collect();
        let v_bands: Vec<&mut [u8]> = frame.v.chunks_mut(band_by * cw).collect();
        debug_assert_eq!(y_bands.len(), u_bands.len());
        debug_assert_eq!(u_bands.len(), v_bands.len());
        std::thread::scope(|scope| {
            for (band_index, ((y_band, u_band), v_band)) in
                y_bands.into_iter().zip(u_bands).zip(v_bands).enumerate()
            {
                let by_start = band_index * band_by;
                let _ = scope.spawn(move || {
                    fill_i420_fit_band(src, band, by_start, y_band, u_band, v_band);
                });
            }
        });
    }

    Some(frame)
}

/// The geometry and channel offsets one [`packed_to_i420_fit`] band walks:
/// source size and pitch, output size, chroma width, and the blue/red byte
/// offsets `order` named. Bundled so the band worker stays readable instead
/// of taking a dozen scalar parameters.
#[derive(Clone, Copy)]
struct I420FitBand {
    w: usize,
    h: usize,
    stride: usize,
    row_bytes: usize,
    ow: usize,
    oh: usize,
    cw: usize,
    b_off: usize,
    r_off: usize,
}

/// Fill one band of output rows of [`packed_to_i420_fit`]: the chroma rows
/// starting at `by_start`, into the band slices of the three planes.
///
/// The slices are local to the band — `y` holds two luma rows per chroma
/// row (`band_ch * 2 * ow` bytes), `u`/`v` hold `band_ch * cw` — while
/// every source coordinate is absolute, computed from `by_start` exactly as
/// the unsplit walk computed it. That is what makes a banded conversion
/// byte-identical to the single-threaded one: same blocks, same truncations,
/// disjoint writes.
fn fill_i420_fit_band(
    src: &[u8],
    band: I420FitBand,
    by_start: usize,
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
) {
    let I420FitBand {
        w,
        h,
        stride,
        row_bytes,
        ow,
        oh,
        cw,
        b_off,
        r_off,
    } = band;
    let band_ch = u.len() / cw;
    debug_assert_eq!(v.len(), u.len());
    debug_assert_eq!(y.len(), band_ch * 2 * ow);
    for local_by in 0..band_ch {
        let by = by_start + local_by;
        for bx in 0..cw {
            let (mut sum_b, mut sum_g, mut sum_r) = (0i32, 0i32, 0i32);
            for dy in 0..2 {
                // Integer block edges, so the same caller-independent mapping
                // is used for every row and no division sits in the pixel
                // loop. A non-integer ratio (1921 source columns into 1920)
                // leaves one block a pixel wider, which is the average doing
                // its job rather than an error.
                let oy = by * 2 + dy;
                let y0 = oy * h / oh;
                let y1 = ((oy + 1) * h / oh).clamp(y0 + 1, h);
                for dx in 0..2 {
                    let ox = bx * 2 + dx;
                    let x0 = ox * w / ow;
                    let x1 = ((ox + 1) * w / ow).clamp(x0 + 1, w);
                    let (mut block_b, mut block_g, mut block_r, mut n) = (0u64, 0u64, 0u64, 0u64);
                    for sy in y0..y1 {
                        let row = &src[sy * stride..sy * stride + row_bytes];
                        for px in row[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                            block_b += u64::from(px[b_off]);
                            block_g += u64::from(px[1]);
                            block_r += u64::from(px[r_off]);
                            n += 1;
                        }
                    }
                    let b = (block_b / n) as i32;
                    let g = (block_g / n) as i32;
                    let r = (block_r / n) as i32;
                    y[(local_by * 2 + dy) * ow + ox] =
                        clamp8(((66 * r + 129 * g + 25 * b + 128) >> 8) + 16);
                    sum_b += b;
                    sum_g += g;
                    sum_r += r;
                }
            }
            let b = sum_b / 4;
            let g = sum_g / 4;
            let r = sum_r / 4;
            u[local_by * cw + bx] = clamp8(((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128);
            v[local_by * cw + bx] = clamp8(((112 * r - 94 * g - 18 * b + 128) >> 8) + 128);
        }
    }
}

/// Drain a frame producer to its newest item, dropping every intermediate
/// on the floor.
///
/// `next` yields `Some` items while there is something to take and `None`
/// when it is exhausted (or, for a non-blocking pull, when nothing new has
/// arrived): the first `None` stops the drain and whatever has been taken
/// so far is the answer. Each item taken after the first overwrites the
/// previous one, dropping it — for a WGC capture frame that drop is what
/// closes it and returns its buffer to the pool, so draining to the latest
/// frame costs no pool buffers. An empty producer drains to `None`.
///
/// This is the send path's answer to a producer that outran its consumer:
/// while the capture thread was busy converting and encoding, newer frames
/// queued behind the one it is converting, and only the newest is worth
/// converting at all.
pub fn drain_to_latest<T>(mut next: impl FnMut() -> Option<T>) -> Option<T> {
    let mut latest = next()?;
    while let Some(frame) = next() {
        latest = frame;
    }
    Some(latest)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2×2 block of one colour: luma per pixel, one chroma sample.
    fn block(r: u8, g: u8, b: u8) -> YuvFrame {
        let mut src = Vec::with_capacity(16);
        for _ in 0..4 {
            src.extend_from_slice(&[b, g, r, 255]);
        }
        bgra_to_i420(&src, 2, 2, 8).expect("a 2x2 block")
    }

    #[test]
    fn red_maps_to_high_v_and_low_u() {
        let f = block(255, 0, 0);
        // BT.601 limited range: Y 82, U 90, V 240.
        assert_eq!(f.y, vec![82, 82, 82, 82]);
        assert_eq!(f.u, vec![90]);
        assert_eq!(f.v, vec![240]);
    }

    #[test]
    fn blue_maps_to_high_u_and_low_v() {
        let f = block(0, 0, 255);
        // BT.601 integer: U 240, V 110 (the V coefficient on blue is small,
        // so blue sits closer to neutral in V than red does in U).
        assert_eq!(f.u, vec![240]);
        assert_eq!(f.v, vec![110]);
    }

    #[test]
    fn white_is_full_scale_luma_with_neutral_chroma() {
        let f = block(255, 255, 255);
        assert_eq!(f.y, vec![235, 235, 235, 235]);
        assert_eq!(f.u, vec![128]);
        assert_eq!(f.v, vec![128]);
    }

    #[test]
    fn a_padded_stride_is_skipped_per_row() {
        // Two rows of two pixels, each row 12 bytes (8 of pixels, 4 of pad).
        let mut src = vec![0u8; 24];
        for row in 0..2usize {
            for col in 0..2usize {
                let p = row * 12 + col * 4;
                src[p..p + 4].copy_from_slice(&[0, 0, 255, 255]); // red
            }
            // The pad must not leak into the next row's pixels.
            src[row * 12 + 8..row * 12 + 12].fill(255);
        }
        let f = bgra_to_i420(&src, 2, 2, 12).expect("padded frame");
        assert_eq!(f.y, vec![82; 4]);
    }

    #[test]
    fn odd_sizes_and_short_buffers_are_refused() {
        assert!(bgra_to_i420(&[0u8; 32], 3, 2, 12).is_none());
        assert!(bgra_to_i420(&[0u8; 32], 2, 3, 8).is_none());
        assert!(bgra_to_i420(&[0u8; 15], 2, 2, 8).is_none());
        // A stride narrower than one row cannot describe the image; refuse it
        // rather than silently widening and reading the wrong bytes.
        assert!(bgra_to_i420(&[0u8; 32], 2, 2, 4).is_none());
        assert!(bgra_to_i420(&[], 0, 0, 0).is_none());
    }

    /// A BGRA8 buffer from `(B, G, R)` triples; alpha is opaque and ignored by
    /// the converter.
    fn bgra(pixels: &[(u8, u8, u8)]) -> Vec<u8> {
        let mut out = Vec::with_capacity(pixels.len() * 4);
        for &(b, g, r) in pixels {
            out.extend_from_slice(&[b, g, r, 255]);
        }
        out
    }

    #[test]
    fn fit_even_downsizes_into_the_box_without_upscaling() {
        assert_eq!(fit_even(3840, 2160, 1920, 1080), (1920, 1080));
        assert_eq!(fit_even(2560, 1440, 1920, 1080), (1920, 1080));
        // A pixel over the box on both axes: the uniform scale is the height's
        // (the tighter ratio), so the width comes out just under 1920.
        assert_eq!(fit_even(1921, 1081, 1920, 1080), (1918, 1080));
        // A source already inside the box is left at its own size: a 1080p
        // monitor into the 1080p send size is not upscaled to nothing and back.
        assert_eq!(fit_even(1920, 1080, 1920, 1080), (1920, 1080));
        assert_eq!(fit_even(1000, 500, 1920, 1080), (1000, 500));
    }

    #[test]
    fn fit_even_keeps_a_sixteen_by_ten_picture_its_shape() {
        // A common laptop panel. Clamping each axis would return 1920x1080
        // and squash it by 10%; the uniform fit shortens the width instead.
        let (w, h) = fit_even(1920, 1200, 1920, 1080);
        assert_eq!((w, h), (1728, 1080));
        assert_eq!(w * 1200, h * 1920, "the fit changed the picture's shape");
        // And an ultrawide stays ultrawide, letterboxed inside the box: the
        // width is the binding axis, and the height follows it (803.7 floored
        // to 802 by the even rule, so the shape is preserved to one pixel).
        assert_eq!(fit_even(3440, 1440, 1920, 1080), (1920, 802));
    }

    #[test]
    fn fit_even_floors_to_even_and_keeps_a_minimum_of_two() {
        assert_eq!(fit_even(101, 101, 1920, 1080), (100, 100));
        // A 1-pixel axis has no chroma sample; even (and I420) demands 2.
        assert_eq!(fit_even(1, 1, 1920, 1080), (2, 2));
    }

    #[test]
    fn fit_even_keeps_a_sixteen_by_nine_aspect_when_the_box_is_the_same() {
        // The real case: a display that is the same shape as the encode box is
        // scaled, not distorted — the same aspect ratio survives the fit.
        for (w, h) in [(3840, 2160), (2560, 1440), (1920, 1080)] {
            let (fw, fh) = fit_even(w, h, 1920, 1080);
            assert_eq!(
                fw * h,
                fh * w,
                "{w}x{h} came out {fw}x{fh}, a different shape"
            );
        }
    }

    #[test]
    fn fit_even_does_not_return_the_source_size_unchanged() {
        // Negative proof: the old behaviour was to hand the source dimensions
        // back untouched. A 4K source into a 1080p box must not do that, or the
        // encoder would be sent a size it has no budget for.
        assert_ne!(fit_even(3840, 2160, 1920, 1080), (3840, 2160));
        assert_eq!(fit_even(3840, 2160, 1920, 1080), (1920, 1080));

        // And an odd dimension must not slip through: the fit is even on both
        // axes, which the identity `!= source` above would not have caught.
        let (w, h) = fit_even(1921, 1081, 1920, 1080);
        assert!(
            w % 2 == 0 && h % 2 == 0,
            "odd dimension slipped through: {w}x{h}"
        );
    }

    #[test]
    fn a_fit_pass_through_is_identical_to_the_plain_converter() {
        // A non-uniform picture, so a converter that skipped a channel or a row
        // would show up as a difference rather than as two equal constants.
        let mut src = Vec::new();
        for i in 0..16u8 {
            src.extend_from_slice(&[i, 255 - i, i * 2, 255]);
        }
        let plain = bgra_to_i420(&src, 4, 4, 16).expect("the plain converter");
        let fit = bgra_to_i420_fit(&src, 4, 4, 16, 4, 4).expect("the pass-through fit");
        assert_eq!(fit, plain, "a same-size fit changed the bytes");
    }

    #[test]
    fn a_uniform_image_survives_downscaling_unchanged() {
        // Every source pixel is the same colour, so the box average of any
        // block is that colour: the reduced frame must equal the converter's
        // output for the same colour at the smaller size.
        let red = bgra(&[(0, 0, 255); 16]);
        let down = bgra_to_i420_fit(&red, 4, 4, 16, 2, 2).expect("downscale");
        let direct = bgra_to_i420(&bgra(&[(0, 0, 255); 4]), 2, 2, 8).expect("2x2 red");
        assert_eq!(down, direct);
    }

    #[test]
    fn the_box_average_blends_a_split_image() {
        // Left half red, right half blue at 4x4, downscaled to 4x2 so each
        // output column keeps its source colour (only the rows are averaged).
        // The result must equal the converter run on that known reduction, and
        // the two halves must keep different chroma.
        let mut src = Vec::with_capacity(64);
        for _ in 0..4 {
            for x in 0..4 {
                if x < 2 {
                    src.extend_from_slice(&[0, 0, 255, 255]); // red
                } else {
                    src.extend_from_slice(&[255, 0, 0, 255]); // blue
                }
            }
        }
        let f = bgra_to_i420_fit(&src, 4, 4, 16, 4, 2).expect("split image");

        let mut reduced = Vec::with_capacity(32);
        for _ in 0..2 {
            for x in 0..4 {
                if x < 2 {
                    reduced.extend_from_slice(&[0, 0, 255, 255]); // red
                } else {
                    reduced.extend_from_slice(&[255, 0, 0, 255]); // blue
                }
            }
        }
        let expected = bgra_to_i420(&reduced, 4, 2, 16).expect("the known reduction");
        assert_eq!(f, expected, "the box average did not match the reduction");
        assert!(
            f.u[0] < f.u[1],
            "the red and blue halves share a chroma block"
        );
    }

    #[test]
    fn an_odd_source_downscales_to_an_even_fit() {
        // A 3-wide source (a display mode a pixel off a 16:9 box) reduces to an
        // even 2-wide output. The plain converter refuses the odd size; the fit
        // exists to absorb exactly that.
        let red = bgra(&[(0, 0, 255); 6]);
        assert!(bgra_to_i420(&red, 3, 2, 12).is_none());
        let f = bgra_to_i420_fit(&red, 3, 2, 12, 2, 2).expect("odd source");
        assert_eq!((f.width, f.height), (2, 2));
        assert_eq!(f.y, vec![82; 4]);
    }

    #[test]
    fn a_fit_refuses_an_odd_or_oversized_output_and_a_bad_buffer() {
        let src = [0u8; 4 * 4 * 4];
        // Odd output on either axis.
        assert!(bgra_to_i420_fit(&src, 4, 4, 16, 3, 4).is_none());
        assert!(bgra_to_i420_fit(&src, 4, 4, 16, 4, 3).is_none());
        // Asking for more output than the source has.
        assert!(bgra_to_i420_fit(&src, 4, 4, 16, 6, 4).is_none());
        assert!(bgra_to_i420_fit(&src, 4, 4, 16, 4, 6).is_none());
        // A stride narrower than one row, and a buffer too short: same refusals
        // as the plain converter.
        assert!(bgra_to_i420_fit(&src, 4, 4, 4, 2, 2).is_none());
        assert!(bgra_to_i420_fit(&[0u8; 32], 4, 4, 16, 4, 4).is_none());
    }

    #[test]
    fn the_rgb_order_reads_red_and_blue_where_it_says() {
        // A packed RGBx image of pure red: the bytes are R,G,B,x. Read as `Rgb`
        // it must equal the Bgr converter on the equivalent BGRA bytes of red.
        let mut rgb = Vec::new();
        for _ in 0..4 {
            rgb.extend_from_slice(&[255, 0, 0, 255]);
        }
        let as_rgb = packed_to_i420(&rgb, 2, 2, 8, PixelOrder::Rgb).expect("rgbx red");
        let as_bgr = bgra_to_i420(&bgra(&[(0, 0, 255); 4]), 2, 2, 8).expect("bgra red");
        assert_eq!(as_rgb, as_bgr, "an RGBx red did not convert as a red");

        // And the order is not ignored: read as `Bgr`, the same red-first bytes
        // name blue, which is the picture the equivalent blue-first bytes make.
        let mislabeled = packed_to_i420(&rgb, 2, 2, 8, PixelOrder::Bgr).expect("mislabeled");
        assert_ne!(mislabeled.u, as_rgb.u);
        let as_bgr_blue = bgra_to_i420(&bgra(&[(255, 0, 0); 4]), 2, 2, 8).expect("bgra blue");
        assert_eq!(
            mislabeled, as_bgr_blue,
            "the red-first bytes did not read as blue-first"
        );
    }

    #[test]
    fn the_rgb_fit_path_keeps_the_channel_order() {
        // A red/blue split downscaled to half must land on the same two chroma
        // blocks through the fit as the Bgr path does for the equivalent BGRA
        // split, which only holds if the fit reads R and B at the offsets
        // `order` names.
        let mut rgb = Vec::with_capacity(64);
        for _ in 0..4 {
            for x in 0..4 {
                if x < 2 {
                    rgb.extend_from_slice(&[255, 0, 0, 255]); // red
                } else {
                    rgb.extend_from_slice(&[0, 0, 255, 255]); // blue
                }
            }
        }
        let fit = packed_to_i420_fit(&rgb, 4, 4, 16, 4, 2, PixelOrder::Rgb).expect("rgbx fit");
        let mut bgr = Vec::with_capacity(64);
        for _ in 0..4 {
            for x in 0..4 {
                if x < 2 {
                    bgr.extend_from_slice(&[0, 0, 255, 255]); // red
                } else {
                    bgr.extend_from_slice(&[255, 0, 0, 255]); // blue
                }
            }
        }
        let expected = bgra_to_i420_fit(&bgr, 4, 4, 16, 4, 2).expect("bgra fit");
        assert_eq!(fit, expected, "the rgb fit did not match the bgr fit");
    }

    #[test]
    fn a_short_or_odd_buffer_is_refused_in_either_order() {
        // The same bounds contract the Bgr path keeps, in the Rgb order: a short
        // buffer, an odd width and a fit that cannot describe its block all
        // return `None` rather than reading past the end.
        assert!(packed_to_i420(&[0u8; 15], 2, 2, 8, PixelOrder::Rgb).is_none());
        assert!(packed_to_i420(&[0u8; 32], 3, 2, 12, PixelOrder::Rgb).is_none());
        assert!(packed_to_i420_fit(&[0u8; 32], 4, 4, 16, 2, 2, PixelOrder::Rgb).is_none());
    }

    /// The one-pass fit is byte-identical to the two-pass one it replaced: a
    /// box average into a scratch image, then [`packed_to_i420`] over it.
    ///
    /// The reference below is that two-pass implementation, kept in the test
    /// so the equivalence is proven rather than assumed — in particular the
    /// double truncation (per-output-pixel average, then the 2x2 chroma
    /// average over the truncated averages) that a naive one-pass average
    /// over the whole chroma footprint would not replicate.
    #[test]
    fn the_one_pass_fit_matches_the_two_pass_reference() {
        // The old two-pass implementation: box-average every channel to a
        // scratch image in the input's own order, then run the plain
        // converter over the scratch.
        fn reference_two_pass(
            src: &[u8],
            width: u32,
            height: u32,
            stride: u32,
            out_w: u32,
            out_h: u32,
            order: PixelOrder,
        ) -> Option<YuvFrame> {
            let (b_off, r_off) = match order {
                PixelOrder::Bgr => (0usize, 2usize),
                PixelOrder::Rgb => (2usize, 0usize),
            };
            let (w, h) = (width as usize, height as usize);
            let row_bytes = w * 4;
            let stride = stride as usize;
            let (ow, oh) = (out_w as usize, out_h as usize);
            let mut reduced = vec![0u8; ow * oh * 4];
            for oy in 0..oh {
                let y0 = oy * h / oh;
                let y1 = ((oy + 1) * h / oh).clamp(y0 + 1, h);
                for ox in 0..ow {
                    let x0 = ox * w / ow;
                    let x1 = ((ox + 1) * w / ow).clamp(x0 + 1, w);
                    let (mut sum_b, mut sum_g, mut sum_r, mut n) = (0u64, 0u64, 0u64, 0u64);
                    for y in y0..y1 {
                        let row = &src[y * stride..y * stride + row_bytes];
                        for px in row[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                            sum_b += u64::from(px[b_off]);
                            sum_g += u64::from(px[1]);
                            sum_r += u64::from(px[r_off]);
                            n += 1;
                        }
                    }
                    let out = &mut reduced[(oy * ow + ox) * 4..(oy * ow + ox) * 4 + 4];
                    out[b_off] = (sum_b / n) as u8;
                    out[1] = (sum_g / n) as u8;
                    out[r_off] = (sum_r / n) as u8;
                    out[3] = 255;
                }
            }
            packed_to_i420(&reduced, out_w, out_h, out_w * 4, order)
        }

        fn solid(width: u32, height: u32) -> Vec<u8> {
            let mut out = Vec::with_capacity((width * height * 4) as usize);
            for _ in 0..width * height {
                out.extend_from_slice(&[30, 180, 120, 255]);
            }
            out
        }

        fn gradient(width: u32, height: u32) -> Vec<u8> {
            let mut out = Vec::with_capacity((width * height * 4) as usize);
            for y in 0..height {
                for x in 0..width {
                    out.extend_from_slice(&[
                        ((x * 37 + y * 11) % 256) as u8,
                        ((x * 17 + y * 53) % 256) as u8,
                        ((x * 91 + y * 7) % 256) as u8,
                        255,
                    ]);
                }
            }
            out
        }

        fn pseudo_random(width: u32, height: u32) -> Vec<u8> {
            let mut out = Vec::with_capacity((width * height * 4) as usize);
            let mut s = 0x9e37_79b9_7f4a_7c15u64;
            for _ in 0..width * height {
                let mut px = [255u8; 4];
                for slot in px.iter_mut().take(3) {
                    s ^= s << 13;
                    s ^= s >> 7;
                    s ^= s << 17;
                    *slot = (s >> 32) as u8;
                }
                out.extend_from_slice(&px);
            }
            out
        }

        // Solid, gradient and pseudo-random sources at an even downscale, an
        // odd source the fit exists to absorb, and a larger block average.
        for (w, h, ow, oh) in [(6u32, 4u32, 4u32, 2u32), (5, 3, 4, 2), (8, 8, 4, 4)] {
            for src in [solid(w, h), gradient(w, h), pseudo_random(w, h)] {
                let fit = packed_to_i420_fit(&src, w, h, w * 4, ow, oh, PixelOrder::Bgr)
                    .expect("the one-pass fit");
                let expected = reference_two_pass(&src, w, h, w * 4, ow, oh, PixelOrder::Bgr)
                    .expect("the two-pass reference");
                assert_eq!(fit, expected, "{w}x{h} -> {ow}x{oh} diverged");
            }
        }

        // The channel order goes through the same one pass: the same bytes
        // read as RGBx must match the reference read in the same order.
        let src = pseudo_random(8, 8);
        let fit = packed_to_i420_fit(&src, 8, 8, 32, 4, 4, PixelOrder::Rgb).expect("rgb fit");
        let expected =
            reference_two_pass(&src, 8, 8, 32, 4, 4, PixelOrder::Rgb).expect("rgb reference");
        assert_eq!(fit, expected, "the rgb one-pass fit diverged");
    }

    /// A tall fit (output height at the 360-row parallel threshold) is
    /// byte-identical to the two-pass reference: box-average into a scratch
    /// image, then the plain converter. The exact 2x source makes every
    /// output pixel the average of its 2x2 block, so the reference needs no
    /// general block-edge maths; a band boundary that dropped, duplicated or
    /// shifted rows would diverge here.
    #[test]
    fn a_tall_fit_matches_the_two_pass_reference() {
        // Deterministic pseudo-random 1280x720 source, reduced to 640x360.
        let (sw, sh, ow, oh) = (1280usize, 720usize, 640usize, 360usize);
        let mut src = Vec::with_capacity(sw * sh * 4);
        let mut s = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..sw * sh {
            let mut px = [255u8; 4];
            for slot in px.iter_mut().take(3) {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                *slot = (s >> 32) as u8;
            }
            src.extend_from_slice(&px);
        }
        // The two-pass reference at exactly 2x: average each 2x2 block into
        // the scratch image (BGRA order), then run the plain converter.
        let mut reduced = vec![0u8; ow * oh * 4];
        for oy in 0..oh {
            for ox in 0..ow {
                let (mut sum_b, mut sum_g, mut sum_r) = (0u32, 0u32, 0u32);
                for dy in 0..2 {
                    for dx in 0..2 {
                        let p = ((oy * 2 + dy) * sw + (ox * 2 + dx)) * 4;
                        sum_b += u32::from(src[p]);
                        sum_g += u32::from(src[p + 1]);
                        sum_r += u32::from(src[p + 2]);
                    }
                }
                let out = (oy * ow + ox) * 4;
                reduced[out] = (sum_b / 4) as u8;
                reduced[out + 1] = (sum_g / 4) as u8;
                reduced[out + 2] = (sum_r / 4) as u8;
                reduced[out + 3] = 255;
            }
        }
        let expected = bgra_to_i420(&reduced, ow as u32, oh as u32, (ow * 4) as u32)
            .expect("the two-pass reference");
        let fit = bgra_to_i420_fit(
            &src,
            sw as u32,
            sh as u32,
            (sw * 4) as u32,
            ow as u32,
            oh as u32,
        )
        .expect("the tall fit");
        assert_eq!(
            fit, expected,
            "the tall (banded) fit diverged from the two-pass reference"
        );
    }

    #[test]
    fn drain_to_latest_keeps_only_the_newest() {
        use std::cell::Cell;
        use std::rc::Rc;

        struct Counted {
            id: u32,
            drops: Rc<Cell<usize>>,
        }

        impl Drop for Counted {
            fn drop(&mut self) {
                self.drops.set(self.drops.get() + 1);
            }
        }

        let drops = Rc::new(Cell::new(0usize));
        let mut ids = [1u32, 2, 3].into_iter();
        let newest = drain_to_latest(|| {
            ids.next().map(|id| Counted {
                id,
                drops: Rc::clone(&drops),
            })
        })
        .expect("a newest frame");

        assert_eq!(newest.id, 3, "the drain did not return the last frame");
        assert_eq!(drops.get(), 2, "the intermediates were not dropped");

        let none: Option<Counted> = drain_to_latest(|| None);
        assert!(none.is_none(), "an empty producer is not an empty drain");
    }
}
