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
    let mut y = vec![0u8; w * h];
    let mut u = vec![0u8; cw * ch];
    let mut v = vec![0u8; cw * ch];

    // Luma is per pixel: Y = 16 + (66 R + 129 G + 25 B) / 256, the BT.601
    // limited-range luma, with the `+ 128` doing the rounding before the shift.
    for row in 0..h {
        let srow = &src[row * stride..row * stride + row_bytes];
        let yrow = row * w;
        for col in 0..w {
            let p = col * 4;
            let b = i32::from(srow[p]);
            let g = i32::from(srow[p + 1]);
            let r = i32::from(srow[p + 2]);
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
            let b =
                (i32::from(row0[p]) + i32::from(row1[p]) + i32::from(row0[q]) + i32::from(row1[q]))
                    / 4;
            let g = (i32::from(row0[p + 1])
                + i32::from(row1[p + 1])
                + i32::from(row0[q + 1])
                + i32::from(row1[q + 1]))
                / 4;
            let r = (i32::from(row0[p + 2])
                + i32::from(row1[p + 2])
                + i32::from(row0[q + 2])
                + i32::from(row1[q + 2]))
                / 4;
            u[by * cw + bx] = clamp8(((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128);
            v[by * cw + bx] = clamp8(((112 * r - 94 * g - 18 * b + 128) >> 8) + 128);
        }
    }

    Some(YuvFrame {
        width,
        height,
        y,
        u,
        v,
    })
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
/// The pixels take the same BT.601 mapping as [`bgra_to_i420`]: the reduced
/// image is built first and converted by the one converter, so a pass-through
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
    if out_w == width && out_h == height {
        // Nothing to reduce: hand the buffer straight to the plain converter so
        // the pass-through is literally the same code, not merely equal.
        return bgra_to_i420(src, width, height, stride);
    }
    if out_w == 0 || out_h == 0 || !out_w.is_multiple_of(2) || !out_h.is_multiple_of(2) {
        return None;
    }
    if out_w > width || out_h > height {
        // Upscaling is the encoder's or the compositor's job, never this
        // converter's; asking for more pixels than exist is a caller bug.
        return None;
    }

    let (w, h) = (width as usize, height as usize);
    let row_bytes = w.checked_mul(4)?;
    let stride = stride as usize;
    if stride < row_bytes || src.len() < stride.checked_mul(h)? {
        return None;
    }

    let (ow, oh) = (out_w as usize, out_h as usize);
    let mut reduced = vec![0u8; ow * oh * 4];
    for oy in 0..oh {
        // Integer block edges, so the same caller-independent mapping is used
        // for every row and no division sits in the pixel loop. A non-integer
        // ratio (1921 source columns into 1920) leaves one block a pixel
        // wider, which is the average doing its job rather than an error.
        let y0 = oy * h / oh;
        let y1 = ((oy + 1) * h / oh).clamp(y0 + 1, h);
        for ox in 0..ow {
            let x0 = ox * w / ow;
            let x1 = ((ox + 1) * w / ow).clamp(x0 + 1, w);
            let (mut sum_b, mut sum_g, mut sum_r, mut n) = (0u64, 0u64, 0u64, 0u64);
            for y in y0..y1 {
                let row = &src[y * stride..y * stride + row_bytes];
                for px in row[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                    sum_b += u64::from(px[0]);
                    sum_g += u64::from(px[1]);
                    sum_r += u64::from(px[2]);
                    n += 1;
                }
            }
            let out = &mut reduced[(oy * ow + ox) * 4..(oy * ow + ox) * 4 + 4];
            out[0] = (sum_b / n) as u8;
            out[1] = (sum_g / n) as u8;
            out[2] = (sum_r / n) as u8;
            out[3] = 255;
        }
    }

    bgra_to_i420(&reduced, out_w, out_h, out_w * 4)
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
}
