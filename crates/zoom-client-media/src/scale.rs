//! Rescaling one I420 picture to another size.
//!
//! The camera produces one size; the product's two simulcast layers are fixed
//! sizes (q 320×180, h 640×360, ADR-0009). Something has to bridge the two, and
//! that something is deliberately dumb: nearest-neighbour on each plane.
//!
//! # Why nearest-neighbour
//!
//! The encoder decides quality; the scaler must not look like a quality
//! decision of its own. A bilinear/area filter would blur the picture before the
//! encoder ever sees it, and at 180p that blur is visible as a softness the
//! bitrate cannot recover. Nearest-neighbour is also a pure function with no
//! floating point, so two runs of the same frame are byte-identical — the
//! property the send-path tests rely on.
//!
//! The cost is that a hard edge can alias on a large downscale. The camera's
//! native size on this product is 640×360, which is exactly the `h` layer, so
//! `h` is a copy and only `q` halves — a 2:1 box on a 4:2:0 frame, where
//! nearest-neighbour is the same as taking every other sample.

use crate::frame::YuvFrame;

/// Scale `src` to `width`×`height`, nearest-neighbour, chroma at half rate.
///
/// Dimensions must be even (I420 cannot express half a chroma sample). A frame
/// already at the target size is cloned unchanged, so `h` on a 640×360 camera
/// costs a copy rather than a resample.
pub fn scaled_to(src: &YuvFrame, width: u32, height: u32) -> YuvFrame {
    assert!(
        width.is_multiple_of(2) && height.is_multiple_of(2) && width > 0 && height > 0,
        "I420 needs even, non-empty dimensions, got {width}x{height}"
    );
    if src.width == width && src.height == height {
        return src.clone();
    }

    let mut out = YuvFrame {
        width,
        height,
        y: vec![0; (width * height) as usize],
        u: vec![0; ((width / 2) * (height / 2)) as usize],
        v: vec![0; ((width / 2) * (height / 2)) as usize],
    };

    // Luma: one source column per destination column, chosen by the same
    // integer ratio the chroma planes use.
    scale_plane(
        &src.y,
        src.width as usize,
        src.height as usize,
        &mut out.y,
        width as usize,
        height as usize,
    );
    let cw = (width / 2) as usize;
    let ch = (height / 2) as usize;
    scale_plane(
        &src.u,
        (src.width / 2) as usize,
        (src.height / 2) as usize,
        &mut out.u,
        cw,
        ch,
    );
    scale_plane(
        &src.v,
        (src.width / 2) as usize,
        (src.height / 2) as usize,
        &mut out.v,
        cw,
        ch,
    );
    out
}

/// Copy `dst_h` rows of `dst_w` samples from `src`, picking the nearest source
/// sample for each destination sample.
fn scale_plane(src: &[u8], src_w: usize, src_h: usize, dst: &mut [u8], dst_w: usize, dst_h: usize) {
    // Precompute the source column for each destination column: the inner loop
    // then does no division, and every row uses the same mapping.
    let mut cols = Vec::with_capacity(dst_w);
    for x in 0..dst_w {
        cols.push(x * src_w / dst_w);
    }
    for y in 0..dst_h {
        let sy = y * src_h / dst_h;
        let src_row = &src[sy * src_w..sy * src_w + src_w];
        let dst_row = &mut dst[y * dst_w..y * dst_w + dst_w];
        for (x, &sx) in cols.iter().enumerate() {
            dst_row[x] = src_row[sx];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_identity_scale_is_byte_identical() {
        let mut f = YuvFrame::black(8, 6);
        f.y.iter_mut().enumerate().for_each(|(i, b)| *b = i as u8);
        assert_eq!(scaled_to(&f, 8, 6), f);
    }

    #[test]
    fn a_downscale_keeps_the_geometry_and_the_gradient() {
        let mut f = YuvFrame::black(8, 6);
        for y in 0..6usize {
            for x in 0..8usize {
                f.y[y * 8 + x] = (x * 20) as u8;
            }
        }
        let small = scaled_to(&f, 4, 4);
        assert_eq!((small.width, small.height), (4, 4));
        assert_eq!(small.y.len(), 16);
        assert_eq!(small.u.len(), 4);
        // The left column is still darker than the right, so the gradient (not a
        // constant) survived the resample.
        assert!(small.y[0] < small.y[3], "{} vs {}", small.y[0], small.y[3]);
    }

    #[test]
    fn a_half_scale_takes_every_other_sample() {
        // 2:1 on both axes: destination (x,y) is source (2x, 2y).
        let mut f = YuvFrame::black(4, 4);
        for (i, b) in f.y.iter_mut().enumerate() {
            *b = i as u8;
        }
        let small = scaled_to(&f, 2, 2);
        assert_eq!(small.y, vec![0, 2, 8, 10]);
    }

    #[test]
    fn odd_targets_are_refused_rather_than_silently_dropped() {
        let f = YuvFrame::black(8, 6);
        let panicked = std::panic::catch_unwind(|| scaled_to(&f, 5, 6)).is_err();
        assert!(panicked, "an odd width should not be accepted");
    }
}
