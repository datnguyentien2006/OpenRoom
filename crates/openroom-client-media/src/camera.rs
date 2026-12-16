//! Camera helpers that are the same on every platform.
//!
//! The two backends (`crate::camera_v4l` on Linux, `crate::camera_mf` on
//! Windows) differ in everything about how they reach a device and in
//! nothing about what a device hands back: a buffer of packed or planar YUV
//! that has to become the [`YuvFrame`] the rest of the client speaks. That part
//! lives here, once, so it is tested once and both backends share it — and so
//! the conversion is testable on a machine with no camera at all, which is
//! every machine this project measures on.
//!
//! All three functions are pure: bytes in, frame out, no device and no state. A
//! buffer that is too short for the geometry it claims yields `None` rather
//! than a panic, because a short read from a camera is a dropped frame, not a
//! crash.

use crate::frame::YuvFrame;

/// Pack a planar `YUV420` image (three planes, Y then U then V) into I420.
///
/// This is V4L2's `V4L2_PIX_FMT_YUV420`: the planes are contiguous, chroma is
/// half width and height, and the luma stride may exceed the width because the
/// driver pads rows to an alignment. The chroma planes therefore start after
/// the *padded* luma plane, at half that stride. Returns `None` if `src` is too
/// short for the geometry.
pub fn planar_yuv420_to_i420(src: &[u8], width: u32, height: u32, stride: u32) -> Option<YuvFrame> {
    let (w, h) = (width as usize, height as usize);
    if w % 2 != 0 || h % 2 != 0 || w == 0 || h == 0 {
        return None;
    }
    let (cw, ch) = (w / 2, h / 2);
    let stride = (stride.max(width)) as usize;
    let cstride = stride / 2;
    // Checked plane sizes: a hostile geometry from a bogus device mode must
    // yield None, never wrap into a short length check and then index out
    // of bounds.
    let y_len = stride.checked_mul(h)?;
    let c_len = cstride.checked_mul(ch)?;
    let total = y_len.checked_add(c_len.checked_mul(2)?)?;
    if src.len() < total {
        return None;
    }
    // The planes come from the recycle pool and are filled in place, so a
    // steady-state camera stream reuses its buffers instead of allocating three
    // `Vec`s every frame.
    let mut frame = YuvFrame::pooled(width, height);
    for row in 0..h {
        let off = row.checked_mul(stride)?;
        frame.y[row * w..(row + 1) * w].copy_from_slice(&src[off..off + w]);
    }
    for row in 0..ch {
        let off = y_len.checked_add(row.checked_mul(cstride)?)?;
        frame.u[row * cw..(row + 1) * cw].copy_from_slice(&src[off..off + cw]);
        let voff = y_len.checked_add(c_len.checked_add(row.checked_mul(cstride)?)?)?;
        frame.v[row * cw..(row + 1) * cw].copy_from_slice(&src[voff..voff + cw]);
    }
    Some(frame)
}

/// Convert a packed `YUYV` (`YUY2`) image to I420.
///
/// YUYV stores `Y0 U0 Y1 V0` per pixel pair, so one chroma sample is shared by
/// two pixels. I420 wants chroma averaged over a 2×2 block; the two rows of a
/// block each carry their own U/V here, and the second row's value is taken as
/// the block's (a later write wins), which is the usual cheap conversion and
/// loses nothing a viewer notices. Both backends ask for this format because it
/// is what many UVC webcams produce natively. Returns `None` if `src` is short
/// or the size is odd. Rows are read at the caller-supplied byte stride:
/// a driver may pad each row past the packed width, and a stride below the
/// packed row width is refused. Pass the packed row width (width * 2) for
/// a tightly packed buffer.
pub fn packed_yuyv_to_i420(src: &[u8], width: u32, height: u32, stride: u32) -> Option<YuvFrame> {
    let (w, h) = (width as usize, height as usize);
    if w % 2 != 0 || h % 2 != 0 || w == 0 || h == 0 {
        return None;
    }
    let cw = w / 2;
    // The packed row is width * 2 bytes; the supplied stride must cover it
    // (checked, so a near-u32::MAX width is refused rather than wrapping).
    let packed_row = width.checked_mul(2)?;
    if stride < packed_row {
        return None;
    }
    let row_len = stride as usize;
    let total = row_len.checked_mul(h)?;
    if src.len() < total {
        return None;
    }
    // Pooled planes, written in place: see `planar_yuv420_to_i420`.
    let mut frame = YuvFrame::pooled(width, height);
    for row in 0..h {
        let off = row.checked_mul(row_len)?;
        let srow = &src[off..off + row_len];
        let yrow = row * w;
        for pair in 0..cw {
            let s = pair * 4;
            frame.y[yrow + pair * 2] = srow[s];
            frame.y[yrow + pair * 2 + 1] = srow[s + 2];
            let crow = (row / 2) * cw + pair;
            frame.u[crow] = srow[s + 1];
            frame.v[crow] = srow[s + 3];
        }
    }
    Some(frame)
}

/// Convert a semi-planar `NV12` image (a luma plane, then interleaved `UV`) to
/// I420. Media Foundation produces `NV12` on several devices, so the Windows
/// backend accepts it as a second choice; V4L2 exposes it too.
pub fn nv12_to_i420(src: &[u8], width: u32, height: u32, stride: u32) -> Option<YuvFrame> {
    let (w, h) = (width as usize, height as usize);
    if w % 2 != 0 || h % 2 != 0 || w == 0 || h == 0 {
        return None;
    }
    let (cw, ch) = (w / 2, h / 2);
    let stride = (stride.max(width)) as usize;
    // Checked plane sizes, as in planar_yuv420_to_i420: overflow is None.
    let y_len = stride.checked_mul(h)?;
    // The UV plane is interleaved and shares the luma stride.
    let uv_len = stride.checked_mul(ch)?;
    let total = y_len.checked_add(uv_len)?;
    if src.len() < total {
        return None;
    }
    // Pooled planes, written in place: see `planar_yuv420_to_i420`.
    let mut frame = YuvFrame::pooled(width, height);
    for row in 0..h {
        let off = row.checked_mul(stride)?;
        frame.y[row * w..(row + 1) * w].copy_from_slice(&src[off..off + w]);
    }
    for row in 0..ch {
        let off = y_len.checked_add(row.checked_mul(stride)?)?;
        for pair in 0..cw {
            frame.u[row * cw + pair] = src[off + pair * 2];
            frame.v[row * cw + pair] = src[off + pair * 2 + 1];
        }
    }
    Some(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_planar_frame_copies_with_a_padded_stride() {
        // 4x2, luma stride 6 (two pad bytes per row), chroma stride 3.
        let (w, h, stride) = (4u32, 2u32, 6u32);
        let mut src = vec![0u8; (stride * h + 2 * (stride / 2) * (h / 2)) as usize];
        for (i, b) in src.iter_mut().enumerate() {
            *b = i as u8;
        }
        let f = planar_yuv420_to_i420(&src, w, h, stride).expect("planar frame");
        assert_eq!((f.width, f.height), (4, 2));
        assert_eq!(f.y.len(), 8);
        // Row 0 is the first four bytes; row 1 skips the two pad bytes.
        assert_eq!(&f.y[..4], &[0, 1, 2, 3]);
        assert_eq!(&f.y[4..], &[6, 7, 8, 9]);
        assert_eq!(f.u.len(), 2);
        assert_eq!(f.v.len(), 2);
    }

    #[test]
    fn a_short_planar_buffer_is_no_frame_not_a_panic() {
        assert!(planar_yuv420_to_i420(&[0u8; 10], 4, 2, 4).is_none());
        assert!(planar_yuv420_to_i420(&[], 3, 2, 3).is_none());
    }

    #[test]
    fn a_yuyv_pair_becomes_two_luma_and_one_chroma() {
        // One 2x2 block: two YUYV pairs. Row 1's chroma is taken as the block's.
        let src = [10u8, 20, 30, 40, 50, 60, 70, 80];
        let f = packed_yuyv_to_i420(&src, 2, 2, 4).expect("yuyv frame");
        assert_eq!(f.y, vec![10, 30, 50, 70]);
        assert_eq!(f.u, vec![60]);
        assert_eq!(f.v, vec![80]);
    }

    #[test]
    fn an_odd_yuyv_size_is_refused() {
        assert!(packed_yuyv_to_i420(&[0u8; 8], 3, 2, 6).is_none());
    }

    #[test]
    fn nv12_deinterleaves_the_uv_plane() {
        // 4x2: luma 0..8, then UV rows of (U,V) pairs.
        let mut src = vec![0u8; 8 + 4];
        for (i, b) in src.iter_mut().enumerate() {
            *b = i as u8;
        }
        let f = nv12_to_i420(&src, 4, 2, 4).expect("nv12 frame");
        assert_eq!(f.y, vec![0, 1, 2, 3, 4, 5, 6, 7]);
        // UV plane bytes 8..12 → U = 8,10 ; V = 9,11
        assert_eq!(f.u, vec![8, 10]);
        assert_eq!(f.v, vec![9, 11]);
    }

    #[test]
    fn a_padded_yuyv_stride_is_honoured() {
        // 2x2 packed rows are 4 bytes; stride 6 pads each row with 2 bytes.
        let src = [10u8, 20, 30, 40, 99, 99, 50, 60, 70, 80, 99, 99];
        let f = packed_yuyv_to_i420(&src, 2, 2, 6).expect("padded yuyv frame");
        assert_eq!(f.y, vec![10, 30, 50, 70]);
        assert_eq!(f.u, vec![60]);
        assert_eq!(f.v, vec![80]);
    }

    #[test]
    fn a_yuyv_stride_below_the_packed_row_is_refused() {
        assert!(packed_yuyv_to_i420(&[0u8; 8], 2, 2, 3).is_none());
        assert!(packed_yuyv_to_i420(&[0u8; 8], 2, 2, 0).is_none());
    }

    #[test]
    fn overflowing_geometry_is_none_not_a_panic() {
        const HUGE: u32 = u32::MAX - 1;
        assert!(planar_yuv420_to_i420(&[], HUGE, HUGE, HUGE).is_none());
        assert!(nv12_to_i420(&[], HUGE, HUGE, HUGE).is_none());
        assert!(packed_yuyv_to_i420(&[], HUGE, HUGE, u32::MAX).is_none());
    }
}
