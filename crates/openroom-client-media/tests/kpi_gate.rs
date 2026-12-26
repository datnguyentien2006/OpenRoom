//! W2-L14 hard KPI gates: deterministic probes that print machine-readable
//! metrics for the KPI runner (docs/perf/kpi-thresholds.json).
//!
//! Every probe prints one or more lines of the exact form
//!
//! KPI_METRIC {"id":"...","value":...,"unit":"..."}
//!
//! to stdout (flushed per line). The runner scans for those lines and fails
//! hard on a missing metric, a threshold miss, or a test failure -- so a
//! probe that panics before emitting is a gate failure by design, and a
//! probe that emits a bad number fails on the threshold. Each probe is its
//! own #[test] so one failure does not hide the others' metrics.
//!
//! Every probe returns immediately (pass, no metric) unless OPENROOM_KPI=1: the
//! KPI runner sets it, and ordinary workspace gate steps leave it unset so
//! the timing probes stay fast no-ops there. Run this binary with
//! --nocapture --test-threads=1 when OPENROOM_KPI=1 is set so the wall-time probes
//! do not contend with each other.
//!
//! Only the public openroom_client_media API is used. No ambient state beyond
//! OPENROOM_KPI is read, and every source of variation (gradient, noise) is a
//! fixed-seed deterministic function of the frame index.

use std::io::Write as _;
use std::time::Instant;

use openroom_client_media::decode::{OpenH264, VideoDecoder};
use openroom_client_media::encode::{EncodeError, OpenH264Encoder, SCREEN_720P_BPS, VideoEncoder};
use openroom_client_media::frame::YuvFrame;
use openroom_client_media::hw_codec::{
    AnnexBJoin, AutoH264Encoder, CodecBackend, HwPolicy, i420_to_nv12_into, parse_hw_decode,
    parse_hw_policy, resolve_hw_decode, select_backend,
};
use openroom_client_media::policy::{DecodeState, LayerPolicy, Priority};
use openroom_client_media::pool::FrameBufferPool;

/// The KPI runner sets OPENROOM_KPI=1; anything else (including unset) disables
/// every probe in this binary.
fn kpi_enabled() -> bool {
    std::env::var("OPENROOM_KPI").is_ok_and(|value| value.as_str() == "1")
}

/// Print one KPI_METRIC line to stdout and flush it, so a later panic in the
/// same probe cannot lose a metric that was already earned.
fn emit(id: &str, value: f64, unit: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(
        stdout,
        "KPI_METRIC {{\"id\":\"{id}\",\"value\":{value:.6},\"unit\":\"{unit}\"}}"
    );
    let _ = stdout.flush();
}

// ---------------------------------------------------------------------------
// Probe 1: 25-slot pagination decode reduction (W2-L13 benchmark shape).
// ---------------------------------------------------------------------------

/// The outcome of one pagination run (one priority assignment over the clip).
struct PaginationRun {
    /// Wall time of the decode loop only (decoder creation is outside it).
    elapsed_ms: f64,
    /// Access units the decoder turned into a picture (Ok(Some(_))).
    decoded: u64,
    /// Err returns from the decoder, across every slot fed in this run.
    decode_errors: u64,
    /// Access units the policy gated before the decoder on Hidden slots.
    hidden_skipped: u64,
    /// Decoder invocations made for Hidden slots. Zero by construction when
    /// the gate works; emitted as pagination_25slot_hidden_pli_growth (the
    /// pipeline sweep behaviour behind that name is pinned separately by
    /// the receive loopback test, not here).
    hidden_invocations: u64,
}

/// Run one clip through one fresh decoder per slot, gating every unit
/// through the policy action before any decoder call -- exactly the
/// pipeline's refused branch. Decoder creation happens before the timer.
fn run_pagination(clip: &[(Vec<u8>, bool)], priorities: &[Priority]) -> PaginationRun {
    let policy = LayerPolicy::default();
    let mut decoders: Vec<OpenH264> = priorities
        .iter()
        .map(|_| OpenH264::new().expect("decoder"))
        .collect();
    let mut states = vec![DecodeState::default(); priorities.len()];
    let mut run = PaginationRun {
        elapsed_ms: 0.0,
        decoded: 0,
        decode_errors: 0,
        hidden_skipped: 0,
        hidden_invocations: 0,
    };

    let started = Instant::now();
    for (au, keyframe) in clip {
        for slot in 0..priorities.len() {
            let action = policy.action(priorities[slot]);
            if !action.decode(*keyframe, &mut states[slot]) {
                if priorities[slot] == Priority::Hidden {
                    run.hidden_skipped += 1;
                }
                continue;
            }
            if priorities[slot] == Priority::Hidden {
                run.hidden_invocations += 1;
            }
            match decoders[slot].decode(au) {
                Ok(Some(_)) => run.decoded += 1,
                Ok(None) => {}
                Err(_) => run.decode_errors += 1,
            }
        }
    }
    run.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    run
}

#[test]
fn kpi_pagination_25slot() {
    if !kpi_enabled() {
        return;
    }

    const WIDTH: u32 = 64;
    const HEIGHT: u32 = 36;
    const FRAMES: usize = 60;
    const SLOTS: usize = 25;
    const VISIBLE: usize = 9;

    // One shared IDR+P clip, encoded once outside every timed region with
    // the public camera encoder: a slowly moving gradient at a generous
    // bitrate for this tiny picture, so the rate controller has no reason
    // to skip a frame (a skipped picture would simply shorten the clip and
    // shrink every count below, which the runner thresholds would catch).
    let mut encoder =
        OpenH264Encoder::new(WIDTH, HEIGHT, 30, 500_000).expect("pagination clip encoder");
    let mut clip: Vec<(Vec<u8>, bool)> = Vec::with_capacity(FRAMES);
    for t in 0..FRAMES {
        let mut frame = YuvFrame::black(WIDTH, HEIGHT);
        let w = WIDTH as usize;
        for row in 0..HEIGHT as usize {
            for col in 0..w {
                frame.y[row * w + col] = ((col + t * 3 + row) % 200 + 16) as u8;
            }
        }
        if let Some(encoded) = encoder.encode(&frame, false).expect("clip encode") {
            clip.push((encoded.bytes, encoded.keyframe));
        }
    }
    eprintln!(
        "kpi pagination: clip_frames={} first_keyframe={}",
        clip.len(),
        clip.first().is_some_and(|(_, keyframe)| *keyframe)
    );

    // Single timed pass per side, mirroring the W2-L13 benchmark: the whole
    // 25-decoder loop once, with decoder creation outside the timer.
    let all_visible = vec![Priority::Visible; SLOTS];
    let all = run_pagination(&clip, &all_visible);

    let mut paginated = vec![Priority::Hidden; SLOTS];
    for priority in &mut paginated[..VISIBLE] {
        *priority = Priority::Visible;
    }
    let page = run_pagination(&clip, &paginated);

    eprintln!(
        "kpi pagination: all_visible decoded={} errors={} elapsed_ms={:.3}",
        all.decoded, all.decode_errors, all.elapsed_ms
    );
    eprintln!(
        "kpi pagination: paginated decoded={} errors={} hidden_skipped={} hidden_invocations={} elapsed_ms={:.3}",
        page.decoded,
        page.decode_errors,
        page.hidden_skipped,
        page.hidden_invocations,
        page.elapsed_ms
    );

    // Derived from the actual counted decodes, never from the expected
    // 1500/540 constants: a regression that decodes the wrong number of
    // pictures moves these numbers (and the exact-count thresholds).
    let decoded_reduction_pct = if all.decoded > 0 {
        (all.decoded - page.decoded) as f64 * 100.0 / all.decoded as f64
    } else {
        0.0
    };
    let wall_reduction_pct = if all.elapsed_ms > 0.0 {
        (1.0 - page.elapsed_ms / all.elapsed_ms) * 100.0
    } else {
        0.0
    };

    emit(
        "pagination_25slot_decoded_reduction_pct",
        decoded_reduction_pct,
        "percent",
    );
    emit(
        "pagination_25slot_wall_reduction_pct",
        wall_reduction_pct,
        "percent",
    );
    emit(
        "pagination_25slot_hidden_decode_skipped",
        page.hidden_skipped as f64,
        "frames",
    );
    emit(
        "pagination_25slot_decode_errors",
        (all.decode_errors + page.decode_errors) as f64,
        "count",
    );
    // Decoder invocations on hidden slots: the policy gate makes this zero
    // by construction. (The pipeline sweep behaviour behind the name is
    // pinned by the receive loopback test; this probe pins the gate.)
    emit(
        "pagination_25slot_hidden_pli_growth",
        page.hidden_invocations as f64,
        "count",
    );
}

// ---------------------------------------------------------------------------
// Probe 2: 720p screen encoder bitrate cap under full-motion noise.
// ---------------------------------------------------------------------------

/// One xorshift64* step; deterministic for a given seed.
fn next_noise(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

/// Fill every plane of a frame with full-range pseudo-noise from a seed
/// derived from the frame index: the worst case for a bitrate controller
/// (no temporal redundancy at all), and different for every frame.
fn noise_frame(width: u32, height: u32, index: u32) -> YuvFrame {
    let mut frame = YuvFrame::black(width, height);
    let mut state = 0x9E37_79B9_7F4A_7C15u64
        ^ (u64::from(index).wrapping_add(1)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    if state == 0 {
        state = 0x2545_F491_4F6C_DD1D;
    }
    for plane in [&mut frame.y, &mut frame.u, &mut frame.v] {
        for chunk in plane.chunks_mut(8) {
            let bytes = next_noise(&mut state).to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }
    frame
}

#[test]
fn kpi_screen_720p_bitrate_cap_ratio() {
    if !kpi_enabled() {
        return;
    }

    const FRAMES: usize = 90;
    const WIDTH: u32 = 1280;
    const HEIGHT: u32 = 720;
    const FPS: u32 = 30;

    let mut encoder = OpenH264Encoder::screen_encoder(WIDTH, HEIGHT, FPS, SCREEN_720P_BPS)
        .expect("720p screen encoder");
    let mut total_bytes: u64 = 0;
    let mut encoded_pictures: u64 = 0;
    for index in 0..FRAMES {
        let frame = noise_frame(WIDTH, HEIGHT, index as u32);
        if let Some(encoded) = encoder.encode(&frame, false).expect("screen encode") {
            total_bytes += encoded.bytes.len() as u64;
            encoded_pictures += 1;
        }
    }
    assert!(
        encoded_pictures > 0,
        "the screen encoder produced no pictures in {FRAMES} frames (bitrate ratio would be a vacuous 0)"
    );

    // Average bitrate over the fed frames (skipped pictures contribute
    // their silence), as a multiple of the tier target. The FIX-L8 receipt
    // measured skip-on at ~1.7x this tier with full motion; skip-off ran
    // at tens of megabits, so <=3x is the hard ceiling with margin.
    let kbps = total_bytes as f64 * 8.0 * f64::from(FPS) / FRAMES as f64 / 1000.0;
    let ratio = kbps / (f64::from(SCREEN_720P_BPS) / 1000.0);
    eprintln!("kpi screen720: frames={FRAMES} bytes={total_bytes} kbps={kbps:.1} ratio={ratio:.4}");
    emit("screen_720p_bitrate_cap_ratio", ratio, "ratio");
    assert!(
        ratio <= 3.0,
        "720p screen bitrate cap ratio {ratio:.4} exceeds 3.0 ({kbps:.1} kbps vs {} kbps tier)",
        SCREEN_720P_BPS / 1000
    );
}

// ---------------------------------------------------------------------------
// Probe 3: frame pool steady-state reuse after warmup.
// ---------------------------------------------------------------------------

#[test]
fn kpi_frame_pool_steady_state() {
    if !kpi_enabled() {
        return;
    }

    const LEN: usize = 622_080; // 720 * 576 * 3 / 2
    const CYCLES: usize = 1000;

    let pool = FrameBufferPool::new(8);

    // Warmup: one acquire + release parks a buffer of exactly this length
    // in the pool (acquire returns capacity, so resize to the release
    // length the pool keys on).
    let mut warm = pool.acquire(LEN);
    warm.resize(LEN, 0);
    pool.release(warm);

    let before = pool.stats();
    for _ in 0..CYCLES {
        let mut buf = pool.acquire(LEN);
        buf.resize(LEN, 0);
        pool.release(buf);
    }
    let after = pool.stats();

    let hits = after.hits - before.hits;
    let misses = after.misses - before.misses;
    let total = hits + misses;
    let reuse_pct = if total > 0 {
        hits as f64 * 100.0 / total as f64
    } else {
        0.0
    };
    eprintln!(
        "kpi frame_pool: cycles={CYCLES} hits_delta={hits} misses_delta={misses} reuse_pct={reuse_pct:.4}"
    );
    emit("frame_pool_steady_state_reuse_pct", reuse_pct, "percent");
    emit("frame_pool_steady_state_allocs", misses as f64, "count");
}

// ---------------------------------------------------------------------------
// Probe 4: I420 -> NV12 pack of one 720p frame (correctness + timing).
// ---------------------------------------------------------------------------

#[test]
fn kpi_nv12_pack_720p() {
    if !kpi_enabled() {
        return;
    }

    const WIDTH: u32 = 1280;
    const HEIGHT: u32 = 720;
    const ITERATIONS: usize = 200;

    let mut frame = YuvFrame::black(WIDTH, HEIGHT);
    for (index, byte) in frame.y.iter_mut().enumerate() {
        *byte = (index % 251) as u8;
    }
    for (index, byte) in frame.u.iter_mut().enumerate() {
        *byte = (index % 241) as u8;
    }
    for (index, byte) in frame.v.iter_mut().enumerate() {
        *byte = 255u8.wrapping_sub((index % 239) as u8);
    }

    let luma = (WIDTH * HEIGHT) as usize;
    let chroma = luma / 4;
    let mut dst = vec![0u8; WIDTH as usize * HEIGHT as usize * 3 / 2];

    // Correctness spot-check first: luma copied verbatim, chroma correctly
    // interleaved U,V,U,V at sampled positions across the chroma plane.
    i420_to_nv12_into(&frame, &mut dst).expect("one NV12 pack");
    for index in [0usize, 1, 12345, luma - 2, luma - 1] {
        assert_eq!(dst[index], frame.y[index], "luma byte {index}");
    }
    for index in [0usize, 1, 2, 100, chroma / 2, chroma - 2, chroma - 1] {
        assert_eq!(dst[luma + 2 * index], frame.u[index], "U byte {index}");
        assert_eq!(dst[luma + 2 * index + 1], frame.v[index], "V byte {index}");
    }

    let started = Instant::now();
    for _ in 0..ITERATIONS {
        i420_to_nv12_into(&frame, &mut dst).expect("NV12 pack iteration");
    }
    let ms_per_pack = started.elapsed().as_secs_f64() * 1000.0 / ITERATIONS as f64;
    eprintln!("kpi nv12_pack: iterations={ITERATIONS} ms_per_pack={ms_per_pack:.4}");
    emit("nv12_pack_720p_ms", ms_per_pack, "ms");
}

// ---------------------------------------------------------------------------
// Probe 5: hardware-codec policy matrix + AnnexBJoin invariant.
// ---------------------------------------------------------------------------

#[test]
fn kpi_hw_codec_policy_fallback() {
    if !kpi_enabled() {
        return;
    }

    // parse_hw_policy: unset/garbage -> Auto, "0" -> SoftwareOnly,
    // "hw" -> HardwareOnly.
    assert_eq!(parse_hw_policy(None), HwPolicy::Auto);
    assert_eq!(parse_hw_policy(Some("0")), HwPolicy::SoftwareOnly);
    assert_eq!(parse_hw_policy(Some("hw")), HwPolicy::HardwareOnly);
    assert_eq!(parse_hw_policy(Some("garbage")), HwPolicy::Auto);

    // parse_hw_decode: opt-in only (resolve_hw_decode(_, false)).
    assert!(parse_hw_decode(Some("1")));
    assert!(!parse_hw_decode(None));

    // resolve_hw_decode: explicit truthy/falsy win, unset/auto/unknown take
    // the caller's platform default (a bool here; the runtime default is off).
    assert!(resolve_hw_decode(None, true));
    assert!(!resolve_hw_decode(None, false));
    assert!(!resolve_hw_decode(Some("0"), true));
    assert!(!resolve_hw_decode(Some("off"), true));
    assert!(!resolve_hw_decode(Some("sw"), true));
    assert!(resolve_hw_decode(Some("1"), false));
    assert!(resolve_hw_decode(Some("auto"), true));
    assert!(!resolve_hw_decode(Some("auto"), false));

    // select_backend matrix: Auto+hw -> MfHardware, Auto+none -> OpenH264,
    // SoftwareOnly+hw -> OpenH264, HardwareOnly+none -> Err(Unavailable).
    assert_eq!(
        select_backend(HwPolicy::Auto, true).expect("auto+hw"),
        CodecBackend::MfHardware
    );
    assert_eq!(
        select_backend(HwPolicy::Auto, false).expect("auto, no hw"),
        CodecBackend::OpenH264
    );
    assert_eq!(
        select_backend(HwPolicy::SoftwareOnly, true).expect("sw+hw"),
        CodecBackend::OpenH264
    );
    let forced_err = select_backend(HwPolicy::HardwareOnly, false)
        .expect_err("hardware-only with no hardware must fail");
    assert!(
        matches!(forced_err, EncodeError::Unavailable(_)),
        "{forced_err}"
    );

    // AnnexBJoin: an IDR that arrives without its parameter sets gets the
    // cached SPS/PPS prepended; garbage yields None. Mirrors the hw_codec
    // unit test expectations (same byte strings).
    let sps: &[u8] = &[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f, 0xac];
    let pps: &[u8] = &[0, 0, 0, 1, 0x68, 0xeb, 0xef, 0x2c];
    let idr: &[u8] = &[0, 0, 1, 0x65, 0x88, 0x84, 0x00, 0x33];
    let mut complete: Vec<u8> = Vec::new();
    complete.extend_from_slice(sps);
    complete.extend_from_slice(pps);
    complete.extend_from_slice(idr);

    let mut joiner = AnnexBJoin::new();
    let (out, keyframe) = joiner.process(&complete).expect("complete IDR AU");
    assert!(keyframe);
    assert_eq!(out, complete, "already-complete IDR is byte-identical");

    let (out, keyframe) = joiner.process(idr).expect("bare IDR AU");
    assert!(keyframe);
    assert_eq!(out, complete, "bare IDR gets cached SPS/PPS prepended");

    assert!(AnnexBJoin::new().process(&[]).is_none());
    assert!(
        AnnexBJoin::new()
            .process(&[0xde, 0xad, 0xbe, 0xef])
            .is_none()
    );
    assert!(AnnexBJoin::new().process(&[0, 0, 1]).is_none());

    // Auto construction never errors: Auto absorbs a missing/failing
    // hardware encoder and resolves to OpenH264 (or to the hardware backend
    // where one is compiled in and builds). The env is deliberately not
    // mutated here (not allowed safely in edition 2024, and unnecessary: the pure
    // parse/select matrix above pins the env-independent behaviour).
    let encoder = AutoH264Encoder::new(320, 180, 30, 600_000)
        .expect("AutoH264Encoder::new under Auto must not error");
    match encoder.resolved_backend() {
        CodecBackend::OpenH264 | CodecBackend::MfHardware => {}
        other => panic!("unexpected resolved backend {other:?}"),
    }
    eprintln!(
        "kpi hw_policy: resolved_backend={}",
        encoder.resolved_backend().name()
    );

    // All asserts above passed; emit exactly 1. Any panic earlier leaves
    // the metric missing, which the runner treats as a gate failure.
    emit("hw_codec_policy_fallback_ok", 1.0, "bool1");
}

// ---------------------------------------------------------------------------
// Probe 6: live Media Foundation hardware encode (Windows, feature-gated).
// ---------------------------------------------------------------------------

#[test]
fn kpi_windows_mf_hw_720p_encode() {
    if !kpi_enabled() {
        return;
    }

    #[cfg(not(all(
        target_os = "windows",
        any(
            feature = "camera-mf",
            feature = "screen-wgc",
            feature = "audio-device"
        )
    )))]
    {
        eprintln!(
            "kpi windows_mf_hw: codec_mf not compiled into this build; skipping              (metrics are scoped to windows-msvc by the thresholds manifest)"
        );
    }

    #[cfg(all(
        target_os = "windows",
        any(
            feature = "camera-mf",
            feature = "screen-wgc",
            feature = "audio-device"
        )
    ))]
    {
        use std::time::Duration;

        use openroom_client_media::codec_mf::MfH264Encoder;

        const WIDTH: u32 = 1280;
        const HEIGHT: u32 = 720;
        const FPS: u32 = 30;
        const FRAMES: usize = 60;

        // Construction failure emits nothing, by design: on the windows
        // tier a missing KPI is a hard gate failure with this line as the
        // explanation, never a faked zero.
        let mut encoder = match MfH264Encoder::new(WIDTH, HEIGHT, FPS, 1_750_000) {
            Ok(encoder) => encoder,
            Err(err) => {
                eprintln!("kpi windows_mf_hw: MfH264Encoder::new unavailable: {err}");
                return;
            }
        };
        eprintln!("kpi windows_mf_hw: backend={}", encoder.backend());

        let mut fed: u64 = 0;
        let mut returned_some: u64 = 0;
        let mut returned_none: u64 = 0;
        let mut max_buffered: u64 = 0;
        let mut encode_total = Duration::ZERO;

        for index in 0..FRAMES {
            // Deterministic moving gradient: black frame + per-frame fill.
            let mut frame = YuvFrame::black(WIDTH, HEIGHT);
            let w = WIDTH as usize;
            for row in 0..HEIGHT as usize {
                for col in 0..w {
                    frame.y[row * w + col] = ((col + row + index * 3) % 256) as u8;
                }
            }

            let started = Instant::now();
            let out = encoder.encode(&frame, false).expect("MF encode");
            encode_total += started.elapsed();

            fed += 1;
            match out {
                Some(_) => returned_some += 1,
                None => returned_none += 1,
            }
            // Frames fed but not yet returned as output, measured right
            // after the call under the encoder's pending-first contract.
            // A None return does not reduce this (the fed frame is still
            // outstanding until an AU comes back), so a wedged encoder
            // accumulates buffered frames instead of hiding behind drops.
            let buffered = fed.saturating_sub(returned_some);
            max_buffered = max_buffered.max(buffered);
        }

        assert!(
            returned_some > 0,
            "the MF encoder returned no pictures in {FRAMES} frames (avg/buffered would be vacuous)"
        );
        let avg_ms = encode_total.as_secs_f64() * 1000.0 / FRAMES as f64;
        eprintln!(
            "kpi windows_mf_hw: frames={FRAMES} returned_some={returned_some} returned_none={returned_none} avg_ms={avg_ms:.4} max_buffered={max_buffered}"
        );
        emit("windows_mf_hw_720p_encode_ms_avg", avg_ms, "ms");
        emit(
            "windows_mf_hw_max_buffered_frames",
            max_buffered as f64,
            "frames",
        );
    }
}
