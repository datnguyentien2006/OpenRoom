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

use crate::frame::YuvFrame;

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

#[inline]
fn clamp8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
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
}
