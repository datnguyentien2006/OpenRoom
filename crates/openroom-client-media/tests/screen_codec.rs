//! The screen-share encoder against the decoder, on crisp synthetic text.
//!
//! The camera's own tests feed a moving gradient, which is exactly the easy
//! content a screen encoder is *not* for: low entropy, soft edges, no fine
//! detail to lose. This file feeds the hard content — a light field of
//! near-black glyphs on a fixed cell grid, scrolled a few rows a frame — and
//! round-trips it through [`OpenH264Encoder::screen_encoder`] into
//! [`openroom_client_media::decode::OpenH264`], once per size the product ships.
//!
//! What it pins:
//!
//! - Every produced access unit decodes to a picture of exactly the encoded
//!   size. A stride or chroma-plane mistake would shear the text and change the
//!   plane lengths, so the size checks catch it without eyeballing pixels.
//! - The opening access unit is an IDR, so a receiver can start at frame zero.
//! - The decoded luma keeps a wide min/max spread: a blur, a black frame, or an
//!   encoder that gave up on the detail cannot pass.
//! - A forced keyframe mid-stream is an IDR that decodes.
//!
//! The source is a pure function of the frame index, so the run is
//! deterministic and fast enough for `cargo test`.

use openroom_client_media::decode::{OpenH264, VideoDecoder};
use openroom_client_media::encode::{
    Content, OpenH264Encoder, SCREEN_720P, SCREEN_720P_BPS, SCREEN_1080P, SCREEN_1080P_BPS,
    SCREEN_FPS_DEFAULT, VideoEncoder,
};
use openroom_client_media::frame::YuvFrame;

/// Four 5×7 letters as bitmaps, bit 4 the leftmost pixel. A fixed table rather
/// than a font crate: the test needs sharp, known edges, not typography.
const GLYPHS: [[u8; 7]; 4] = [
    // A
    [
        0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
    ],
    // C
    [
        0b01111, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b01111,
    ],
    // E
    [
        0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
    ],
    // R
    [
        0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
    ],
];

/// Glyph ink and paper, near the ends of limited range, so an encoder that
/// cares more about motion than contrast cannot quietly wash the text out.
const INK: u8 = 16;
const PAPER: u8 = 235;

/// The text cell: a 5×7 glyph inset in a 12×16 cell, so glyphs sit on a grid
/// with a horizontal and vertical gap the way real text does.
const CELL_W: usize = 12;
const CELL_H: usize = 16;
const GLYPH_W: usize = 5;
const GLYPH_H: usize = 7;

/// Rows the picture scrolls per frame — a few, so consecutive frames differ but
/// the field stays mostly static, which is what screen content looks like.
const SCROLL_STEP: u32 = 3;

/// A deterministic crisp-text picture: sharp near-black glyphs on a light field,
/// shifted down by `scroll` rows. Pure in `(width, height, scroll)`.
fn crisp_text(width: u32, height: u32, scroll: u32) -> YuvFrame {
    // black() asserts even dimensions and fills chroma with neutral 128.
    let mut frame = YuvFrame::black(width, height);
    frame.y.fill(PAPER);

    let w = width as usize;
    let scroll = scroll as usize % CELL_H;
    for (y, row) in frame.y.chunks_mut(w).enumerate() {
        let glyph_row = (y + scroll) % CELL_H;
        if glyph_row >= GLYPH_H {
            continue; // the gap between text rows stays paper
        }
        for (x, pixel) in row.iter_mut().enumerate() {
            let gx = x % CELL_W;
            if gx >= GLYPH_W {
                continue; // the gap between glyphs stays paper
            }
            let glyph = &GLYPHS[(x / CELL_W) % GLYPHS.len()];
            if (glyph[glyph_row] >> (GLYPH_W - 1 - gx)) & 1 == 1 {
                *pixel = INK;
            }
        }
    }
    frame
}

/// Encode `frames` crisp-text pictures through a screen encoder for `size`,
/// decode every access unit, and check geometry, keyframing and luma spread.
fn round_trip_screen(size: (u32, u32), bitrate_bps: u32, frames: u32) {
    let (width, height) = size;
    let mut encoder =
        OpenH264Encoder::screen_encoder(width, height, SCREEN_FPS_DEFAULT, bitrate_bps)
            .expect("screen encoder");
    assert_eq!(encoder.content(), Content::Screen);
    assert_eq!(encoder.dimensions(), (width, height));

    let mut decoder = OpenH264::new().expect("decoder");

    let mut produced: u32 = 0;
    let mut decoded: u32 = 0;
    let mut opening_keyframe = false;
    let mut luma_lo = u8::MAX;
    let mut luma_hi = u8::MIN;

    for i in 0..frames {
        let source = crisp_text(width, height, i * SCROLL_STEP);
        let Some(access_unit) = encoder.encode(&source, false).expect("encode") else {
            continue; // the rate controller skipped this picture; nothing to decode
        };
        produced += 1;
        if produced == 1 {
            opening_keyframe = access_unit.keyframe;
        }

        let picture = decoder
            .decode(&access_unit.bytes)
            .expect("decode")
            .expect("every access unit decodes to one picture");

        // Exact geometry: a stride or chroma error shears the rows and the plane
        // lengths stop matching, so this fails rather than looking merely odd.
        assert_eq!(
            (picture.width, picture.height),
            (width, height),
            "frame {i}: decoded geometry changed"
        );
        assert_eq!(
            picture.y.len(),
            (width * height) as usize,
            "frame {i}: luma plane size"
        );
        assert_eq!(
            picture.u.len(),
            ((width / 2) * (height / 2)) as usize,
            "frame {i}: u plane size"
        );
        assert_eq!(
            picture.v.len(),
            picture.u.len(),
            "frame {i}: chroma planes differ"
        );

        decoded += 1;
        luma_lo = luma_lo.min(*picture.y.iter().min().expect("non-empty"));
        luma_hi = luma_hi.max(*picture.y.iter().max().expect("non-empty"));
    }

    assert!(produced > 0, "the screen encoder produced no access unit");
    assert!(opening_keyframe, "the opening access unit was not an IDR");
    assert_eq!(
        decoded, produced,
        "every produced access unit should decode to one picture"
    );
    // Sharp 16..235 text: a blur or a black frame cannot keep this spread.
    assert!(
        u16::from(luma_hi) > u16::from(luma_lo) + 100,
        "decoded luma is flat: {luma_lo}..{luma_hi}"
    );
}

#[test]
fn screen_720p_survives_sixty_frames_of_crisp_text() {
    round_trip_screen(SCREEN_720P, SCREEN_720P_BPS, 60);
}

#[test]
fn screen_1080p_survives_sixty_frames_of_crisp_text() {
    round_trip_screen(SCREEN_1080P, SCREEN_1080P_BPS, 60);
}

#[test]
fn a_forced_keyframe_mid_run_is_an_idr_that_decodes() {
    let (width, height) = SCREEN_720P;
    let mut encoder =
        OpenH264Encoder::screen_encoder(width, height, SCREEN_FPS_DEFAULT, SCREEN_720P_BPS)
            .expect("screen encoder");
    let mut decoder = OpenH264::new().expect("decoder");

    // A short delta chain first, so the forced picture is not simply the stream
    // start (which is an IDR anyway).
    for i in 0..5u32 {
        let source = crisp_text(width, height, i * SCROLL_STEP);
        if let Some(access_unit) = encoder.encode(&source, false).expect("encode") {
            let _ = decoder.decode(&access_unit.bytes).expect("decode");
        }
    }

    let forced = encoder
        .encode(&crisp_text(width, height, 5 * SCROLL_STEP), true)
        .expect("encode")
        .expect("a forced picture is never skipped");
    assert!(forced.keyframe, "force_keyframe did not produce an IDR");

    let picture = decoder
        .decode(&forced.bytes)
        .expect("decode")
        .expect("the forced IDR decodes to a picture");
    assert_eq!((picture.width, picture.height), (width, height));
}
