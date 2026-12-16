//! Whole-GOP throttling against a **real** H.264 reference chain.
//!
//! ADR-0028's claim is that this policy — `Throttle` decodes whole GOPs and
//! drops whole GOPs, deciding once at each keyframe — can never hand a decoder
//! an orphaned unit, so a throttled stream produces **no** self-inflicted
//! decode errors and therefore no keyframe requests. The policy's own unit tests
//! pin the *schedule*; they cannot pin the claim, because a schedule over
//! synthetic shapes has no reference chain to break.
//!
//! This test closes that gap deterministically, with no UDP and no timing: an
//! OpenH264 encoder produces a clip with real P-frames (an IDR every [`GOP`]
//! frames), and [`STREAMS`] independent decoders — one per slot, exactly as
//! [`openroom_client_media::pipeline::Pipeline`] holds them — are driven through it
//! under the policy. The contrast is in the same file: the unit-alternating
//! scheme ADR-0028 replaced is run over the same clip and is asserted to tear.
//!
//! `STREAMS = 40` is the load the decision owner named: 40 synthetic publishers
//! in one process, each with its own reference state, so the claim is measured
//! at scale rather than on one stream. The clip is configured to be
//! deterministic — no frame skipping, no scene-change IDRs, rate control off —
//! so the only IDRs are the ones the schedule puts there.

use openh264::OpenH264API;
use openh264::encoder::{Encoder, EncoderConfig, IntraFramePeriod, RateControlMode};

use openroom_client_media::decode::{OpenH264, VideoDecoder};
use openroom_client_media::frame::YuvFrame;
use openroom_client_media::policy::{DecodeAction, DecodeState};

/// GOP length in frames. 30 at 30 fps is one second — both the freeze a dropped
/// GOP costs and the time to recover at the next IDR.
const GOP: usize = 30;
/// Frames in the clip: four GOPs, so `Throttle` keeps two and drops two.
const FRAMES: usize = GOP * 4;
/// One decoder per slot, as the pipeline holds them: "40 synthetic publishers".
const STREAMS: usize = 40;
const WIDTH: u32 = 320;
const HEIGHT: u32 = 180;

/// A picture that changes every frame, so P-frames carry real residual and a
/// dropped reference is a genuine miss rather than a no-op.
fn picture(t: usize) -> YuvFrame {
    let mut f = YuvFrame::black(WIDTH, HEIGHT);
    let w = WIDTH as usize;
    let h = HEIGHT as usize;
    for row in 0..h {
        for col in 0..w {
            f.y[row * w + col] = ((col + t * 3) % 200 + 16) as u8;
        }
    }
    let cw = w / 2;
    let ch = h / 2;
    for row in 0..ch {
        for col in 0..cw {
            let on = (col + t) % 8 < 4;
            f.u[row * cw + col] = if on { 90 } else { 160 };
            f.v[row * cw + col] = if on { 200 } else { 100 };
        }
    }
    f
}

/// The H.264 NAL unit types in an Annex-B access unit, in order.
fn nal_types(au: &[u8]) -> Vec<u8> {
    let mut types = Vec::new();
    let mut i = 0;
    while i + 4 <= au.len() {
        if au[i..i + 4] == [0, 0, 0, 1] {
            if let Some(&b) = au.get(i + 4) {
                types.push(b & 0x1f);
            }
            i += 4;
        } else {
            i += 1;
        }
    }
    types
}

/// Whether an access unit carries an IDR slice (NAL type 5).
fn carries_idr(au: &[u8]) -> bool {
    nal_types(au).contains(&5)
}

/// Encode `FRAMES` pictures, an IDR every `GOP`. Returns each access unit with
/// whether it is a keyframe.
fn encode_clip() -> Vec<(Vec<u8>, bool)> {
    let config = EncoderConfig::new()
        .skip_frames(false)
        .scene_change_detect(false)
        .rate_control_mode(RateControlMode::Off)
        .intra_frame_period(IntraFramePeriod::from_num_frames(GOP as u32));
    let mut enc = Encoder::with_api_config(OpenH264API::from_source(), config).expect("encoder");

    let mut out = Vec::with_capacity(FRAMES);
    for i in 0..FRAMES {
        let key = i % GOP == 0;
        let bs = enc.encode(&picture(i)).expect("encode");
        let au = bs.to_vec();
        // The schedule and the bitstream must agree: a keyframe here means the
        // encoder put an IDR in this unit, and a non-keyframe means it did not.
        assert_eq!(
            carries_idr(&au),
            key,
            "the encoder's IDR schedule does not match the test's (frame {i})"
        );
        out.push((au, key));
    }
    // The clip is only useful if the reference chain is real: a non-keyframe
    // must be a non-IDR slice (type 1), or the contrast test below could not
    // tear and this would be measuring nothing.
    assert!(
        out[1..GOP].iter().any(|(au, _)| nal_types(au).contains(&1)),
        "the encoder produced no inter frames: the clip has no reference chain"
    );
    out
}

/// Drive every stream and return `(decode errors, decoded frames)`.
fn run(
    clip: &[(Vec<u8>, bool)],
    mut keep: impl FnMut(usize, bool, &mut DecodeState) -> bool,
) -> (u64, u64) {
    let mut decoders: Vec<_> = (0..STREAMS)
        .map(|_| OpenH264::new().expect("decoder"))
        .collect();
    let mut states = [DecodeState::default(); STREAMS];
    let mut errors = 0u64;
    let mut frames = 0u64;
    for (i, (au, key)) in clip.iter().enumerate() {
        for (s, dec) in decoders.iter_mut().enumerate() {
            if !keep(i, *key, &mut states[s]) {
                continue;
            }
            match dec.decode(au) {
                Ok(Some(_)) => frames += 1,
                // An access unit that carries only parameter sets returns no
                // picture; that is not a refusal.
                Ok(None) => {}
                Err(_) => errors += 1,
            }
        }
    }
    assert_eq!(decoders.len(), STREAMS);
    (errors, frames)
}

#[test]
fn whole_gop_throttling_never_hands_a_decoder_an_orphan() {
    let clip = encode_clip();

    // The policy's own schedule, one `DecodeState` per stream.
    let (errors, frames) = run(&clip, |_, key, state| {
        DecodeAction::Throttle.decode(key, state)
    });

    assert_eq!(
        errors, 0,
        "a whole-GOP throttle handed a decoder an orphaned unit: {errors} refusals \
         over {STREAMS} streams — each one a keyframe request the SFU would have \
         to answer (ADR-0027's tear)",
    );

    // Alternating by GOP: two of the four kept, so half the frames decode, and
    // the kept half is whole (no partial GOP).
    let per_stream = frames / STREAMS as u64;
    assert_eq!(
        per_stream,
        (FRAMES / 2) as u64,
        "a throttle must keep whole, alternating GOPs"
    );
}

#[test]
fn a_stream_resumes_at_the_next_idr_not_before() {
    let clip = encode_clip();

    // Force the tear's precondition: a stream that has just dropped may only
    // resume at a keyframe. `Skip` for exactly one non-keyframe, then `Full`:
    // `Full` must refuse that orphaned unit and resume on the IDR.
    let mut decoder = OpenH264::new().expect("decoder");
    let mut state = DecodeState::default();

    let mut resumed_at: Option<usize> = None;
    for (i, (au, key)) in clip.iter().enumerate() {
        let action = if i == 1 {
            DecodeAction::Skip
        } else {
            DecodeAction::Full
        };
        let keep = action.decode(*key, &mut state);
        if keep && i > 1 && resumed_at.is_none() {
            resumed_at = Some(i);
        }
        if keep {
            assert!(
                decoder.decode(au).is_ok(),
                "Full decoded unit {i} whose reference Skip took away"
            );
        }
    }

    // The next keyframe after index 1 is the IDR at `GOP`; that is the recovery.
    assert_eq!(
        resumed_at,
        Some(GOP),
        "the stream did not wait for the next IDR after a drop"
    );
}

#[test]
fn the_unit_alternating_scheme_it_replaced_does_tear() {
    // The bug ADR-0028 fixed, kept as a control so this file proves the fix and
    // not merely that a decoder is forgiving: drop every other *unit* (the old
    // `skips(index)`) and the decoder meets P-frames whose references are gone.
    let clip = encode_clip();

    let (errors, _) = run(&clip, |i, _, _| i % 2 == 0);

    assert!(
        errors > 0,
        "unit-alternating did not tear, so this control proves nothing",
    );
}
