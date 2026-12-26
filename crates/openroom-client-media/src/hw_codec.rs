//! Hardware-codec policy and orchestration: which H.264 backend encodes and
//! decodes a stream, and how the product falls back when hardware says no.
//!
//! OpenH264 stays the backend that is always there. This module is the layer
//! in front of it: it reads the operator's policy from the environment, tries
//! the platform hardware codec (Media Foundation on Windows, via
//! [`crate::codec_mf`]) when the policy allows it, and keeps OpenH264 as the
//! fallback — at construction time, and once at run time if a hardware
//! encoder/decoder starts returning errors mid-stream (a driver reset is not
//! a dead call). The swap is one-way and warned about exactly once.
//!
//! # Policy (`OPENROOM_HW_VIDEO`)
//!
//! - unset / anything unrecognised — **Auto**: try hardware, fall back to
//!   OpenH264 on any failure. This is the product default.
//! - `0`, `off`, `false`, `sw`, `software` — **SoftwareOnly**: never try
//!   hardware.
//! - `hw`, `force` — **HardwareOnly**: hardware or an error; no fallback at
//!   construction or at run time, for encoder and decoder alike. On a
//!   build/platform without the hardware module compiled in this is an
//!   [`EncodeError::Unavailable`], never a silent software encode.
//!
//! Matching is trimmed and case-insensitive. A typo therefore lands on Auto,
//! not on a forced mode the operator did not mean.
//!
//! # Decode (`OPENROOM_HW_DECODE`)
//!
//! Hardware decode is **opt-in** (`1`/`true`/`on`/`yes`); unset/`auto` keeps
//! OpenH264, and an explicit falsy value (`0`/`off`/`false`/`sw`/`software`/
//! `no`) also selects OpenH264. Measured reason (Sprint 1B, Windows RTX 4050 +
//! Intel UHD host): the only H.264 decoder MFT returned by the hardware
//! enumeration is Microsoft's inbox H.264 decoder, which decodes the CPU-buffer
//! samples this path feeds it in software — 1920x1080 decode 6.1-6.9 ms/frame
//! and ~57% active-share CPU versus OpenH264's 4.7-5.6 ms/frame and ~47% on the
//! same run. Until the D3D11-surface hardware decode path exists, MF decode is
//! selected only when explicitly asked (`OPENROOM_HW_DECODE=1`); `auto` keeps
//! the faster default. `OPENROOM_HW_VIDEO=0`/`sw` still overrides everything:
//! software-only never probes Media Foundation for decode either (see
//! [`decode_mf_allowed`]).
//!
//! A Media Foundation decoder swaps its slot to OpenH264 after three
//! consecutive failed decodes (a produced picture resets the count), warning
//! once and dropping the failed unit — except under HardwareOnly, where the
//! failure propagates (see above).
//!
//! # Linux / VA-API honesty
//!
//! [`crate::codec_vaapi`] is a **probe only** in this turn: it reports whether
//! libva exposes H.264 encode/decode entrypoints, but no encode path is
//! selected or verified through it yet, so on Linux the backend stays
//! `openh264` (see [`vaapi_probe_result`]). [`CodecBackend::Vaapi`] exists as
//! the name a future verified VA-API encode path will report; nothing returns
//! it today.
//!
//! # Logging
//!
//! Selection and one-shot fallback events are `tracing` events (the desktop
//! shell installs the subscriber; see `openroom-desktop/src/logging.rs`). The
//! final backend choice and any runtime fallback are `info!`; the per-candidate
//! rejections inside [`crate::codec_mf`] are `debug!`. Nothing prints to stderr
//! directly, so a normal run is quiet while `RUST_LOG=debug` still shows why a
//! candidate was rejected. Each line fires once per encoder/decoder instance,
//! never per frame.

use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use crate::decode::{DecodeError, OpenH264 as OpenH264Decoder, VideoDecoder};
use crate::encode::{Content, EncodeError, EncodedFrame, OpenH264Encoder, VideoEncoder};
use crate::frame::YuvFrame;

/// Whether the Media Foundation codec module ([`crate::codec_mf`]) is compiled
/// into this build. Mirrors the `cfg` on its `mod` declaration in `lib.rs`:
/// the default no-feature build has no `windows` dependency and must compile
/// (and select OpenH264) without it.
fn mf_compiled_in() -> bool {
    cfg!(all(
        target_os = "windows",
        any(
            feature = "camera-mf",
            feature = "screen-wgc",
            feature = "audio-device"
        )
    ))
}

/// Which codec backend a stream resolved to. The names are the strings
/// [`VideoEncoder::backend`] reports and receipts print.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecBackend {
    /// Windows Media Foundation hardware codec (`codec_mf`).
    MfHardware,
    /// Linux VA-API. Probe-only today; see the module note. No code path
    /// selects this backend in this turn.
    Vaapi,
    /// Cisco OpenH264 in software. The default everywhere.
    OpenH264,
}

impl CodecBackend {
    /// The name this backend reports (`"mf-hw"` / `"vaapi"` / `"openh264"`).
    pub fn name(self) -> &'static str {
        match self {
            Self::MfHardware => "mf-hw",
            Self::Vaapi => "vaapi",
            Self::OpenH264 => "openh264",
        }
    }
}

/// The operator's hardware-video policy, from `OPENROOM_HW_VIDEO`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwPolicy {
    /// Try hardware, fall back to software on any failure (the default).
    Auto,
    /// Software only: never try the hardware path.
    SoftwareOnly,
    /// Hardware or an error: never silently fall back to software.
    HardwareOnly,
}

/// Parse a `OPENROOM_HW_VIDEO` value. `None` (unset) is [`HwPolicy::Auto`]; the
/// software spellings (`0`/`off`/`false`/`sw`/`software`) and the hardware
/// spellings (`hw`/`force`) are matched trimmed and case-insensitively;
/// anything else — including `1`/`true`/`on` and typos — is Auto.
pub fn parse_hw_policy(value: Option<&str>) -> HwPolicy {
    let Some(value) = value else {
        return HwPolicy::Auto;
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "sw" | "software" => HwPolicy::SoftwareOnly,
        "hw" | "force" => HwPolicy::HardwareOnly,
        _ => HwPolicy::Auto,
    }
}

/// The [`HwPolicy`] named by `OPENROOM_HW_VIDEO` in this process's environment.
pub fn hw_policy_from_env() -> HwPolicy {
    let value = std::env::var("OPENROOM_HW_VIDEO").ok();
    parse_hw_policy(value.as_deref())
}

/// Resolve a `OPENROOM_HW_DECODE` value against the platform default.
///
/// Explicit truthy spellings (`1`/`true`/`on`/`yes`) request hardware decode;
/// explicit falsy spellings (`0`/`off`/`false`/`sw`/`software`/`no`) refuse
/// it; unset, `auto`, and anything unrecognised take `default_on`. Trimmed and
/// case-insensitive. Pure, so the whole matrix is a unit test on every OS.
pub fn resolve_hw_decode(value: Option<&str>, default_on: bool) -> bool {
    let Some(value) = value else {
        return default_on;
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => true,
        "0" | "off" | "false" | "sw" | "software" | "no" => false,
        _ => default_on,
    }
}

/// Parse a `OPENROOM_HW_DECODE` value with the historical opt-in default:
/// truthy only for `1`/`true`/`on`/`yes` (trimmed, case-insensitive),
/// everything else — including unset — is off. Equivalent to
/// `resolve_hw_decode(value, false)`; kept so callers/tests that pin the
/// explicit-opt-in parse stay unchanged.
pub fn parse_hw_decode(value: Option<&str>) -> bool {
    resolve_hw_decode(value, false)
}

/// Whether Media Foundation decode is enabled in this process
/// (`OPENROOM_HW_DECODE`). Explicit truthy values opt in; unset, `auto`,
/// unknown spellings and explicit falsy values all stay on OpenH264. The
/// measured reason for keeping the default off (rather than auto-on) is in the
/// module docs: the MF decoder available on the reference host is Microsoft's
/// inbox software decoder and is slower than OpenH264 with the CPU-buffer
/// samples this path feeds it. `resolve_hw_decode` keeps the parameterised
/// matrix so a platform default can be switched when a real hardware path
/// lands.
pub fn hw_decode_enabled_env() -> bool {
    let value = std::env::var("OPENROOM_HW_DECODE").ok();
    resolve_hw_decode(value.as_deref(), false)
}

/// Whether the decoder may attempt Media Foundation hardware decode, given the
/// resolved `OPENROOM_HW_DECODE` bit and the `OPENROOM_HW_VIDEO` policy.
///
/// `OPENROOM_HW_VIDEO=0` ([`HwPolicy::SoftwareOnly`]) is the stronger switch: it
/// beats an explicit hardware-decode opt-in, so no
/// Media Foundation **codec** probe happens on either side (no `MFStartup`, no
/// MFT enumeration, no COM activation for the codec); the camera layer's own,
/// unrelated MF session (`camera_mf`) still runs for device enumeration and
/// opening. `Auto`/`HardwareOnly` keep the resolved decode bit.
pub fn decode_mf_allowed(hw_decode: bool, policy: HwPolicy) -> bool {
    hw_decode && policy != HwPolicy::SoftwareOnly
}

/// The backend [`HwPolicy`] selects when a hardware encoder is (or is not)
/// available.
///
/// This is a pure function of the policy and one availability bit so the whole
/// matrix is a unit test anywhere. It is deliberately platform-independent:
/// Auto with hardware available selects [`CodecBackend::MfHardware`] as the
/// *intent*, and the factories gate whether Media Foundation can actually be
/// attempted by `cfg` (the module is compiled in only on Windows with a
/// backend feature). On Linux the availability bit the factories pass is
/// false for encode — the VA-API probe does not select an encode backend in
/// this turn — so Linux resolves to OpenH264 here honestly rather than by a
/// platform branch hidden in the selection.
///
/// [`CodecBackend::Vaapi`] is never returned: the VA-API side is probe-only
/// until an encode path through it is verified on a real device.
pub fn select_backend(policy: HwPolicy, hw_available: bool) -> Result<CodecBackend, EncodeError> {
    match policy {
        HwPolicy::SoftwareOnly => Ok(CodecBackend::OpenH264),
        HwPolicy::Auto => Ok(if hw_available {
            CodecBackend::MfHardware
        } else {
            CodecBackend::OpenH264
        }),
        HwPolicy::HardwareOnly => {
            if hw_available {
                Ok(CodecBackend::MfHardware)
            } else {
                Err(EncodeError::Unavailable(
                    "hardware H.264 encode was forced (OPENROOM_HW_VIDEO=hw) but no hardware \
                     encoder is available in this build"
                        .to_string(),
                ))
            }
        }
    }
}

/// The VA-API probe result on Linux, for tests and receipts; `None` on every
/// other platform. Calling this runs the probe (dlopen + DRM open +
/// query-only VA-API calls); encoder factories deliberately do **not** call
/// it — on Linux the encode backend stays OpenH264 in this turn regardless of
/// what the probe finds, so a factory-time probe could only ever produce a
/// log line pretending to matter.
#[cfg(target_os = "linux")]
pub fn vaapi_probe_result() -> Option<crate::codec_vaapi::VaapiProbe> {
    Some(crate::codec_vaapi::probe())
}

/// Off Linux there is no VA-API probe to run; see the Linux variant.
#[cfg(not(target_os = "linux"))]
pub fn vaapi_probe_result() -> Option<()> {
    None
}

/// Repack an I420 picture into a row-tight NV12 buffer: the luma plane, then
/// the two chroma planes interleaved sample-by-sample (`U, V, U, V, ...`).
///
/// This is the input shape Media Foundation encoders take
/// (`codec_mf`), and the mirror image of `camera::nv12_to_i420` on the
/// decode side. Refuses — with [`EncodeError::Shape`], never a panic — an
/// odd or empty size, a plane whose length does not match the geometry, or a
/// destination that is not exactly `width * height * 3 / 2` bytes.
pub fn i420_to_nv12_into(src: &YuvFrame, dst: &mut [u8]) -> Result<(), EncodeError> {
    let (width, height) = (src.width, src.height);
    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(EncodeError::Shape(format!(
            "{width}x{height} is not an even, non-empty picture"
        )));
    }
    let luma = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| EncodeError::Shape(format!("{width}x{height} overflows a buffer")))?;
    let chroma = luma / 4;
    if src.y.len() != luma || src.u.len() != chroma || src.v.len() != chroma {
        return Err(EncodeError::Shape(format!(
            "planes are {}+{}+{} bytes for {width}x{height} (want {luma}+{chroma}+{chroma})",
            src.y.len(),
            src.u.len(),
            src.v.len()
        )));
    }
    let expected = luma + luma / 2;
    if dst.len() != expected {
        return Err(EncodeError::Shape(format!(
            "NV12 destination is {} bytes for {width}x{height} (want {expected})",
            dst.len()
        )));
    }
    dst[..luma].copy_from_slice(&src.y);
    for i in 0..chroma {
        dst[luma + 2 * i] = src.u[i];
        dst[luma + 2 * i + 1] = src.v[i];
    }
    Ok(())
}

/// Annex-B SPS/PPS normalisation for hardware-encoder output.
///
/// OpenH264 emits SPS/PPS inside every IDR access unit, which is what the
/// receive path relies on today; a Media Foundation H.264 encoder is under no
/// such obligation — the parameter sets may appear only on the first AU, or
/// not ride along with an IDR at all. A receiver (or a mid-stream joiner)
/// that is handed an IDR without its parameter sets cannot decode it. This
/// joiner caches the most recent SPS/PPS (start code included, exactly as
/// they arrived) and guarantees every IDR it returns begins with them:
///
/// - the cache is refreshed from any SPS/PPS NALs present in the AU;
/// - on an IDR, the returned AU is `[cached SPS][cached PPS][AU without its
///   leading SPS/PPS run]` — so an IDR that already carried its parameter
///   sets comes back byte-identical, and one that did not gets them
///   prepended in SPS-then-PPS order;
/// - on a non-IDR, the AU passes through trimmed to its first start code.
///
/// Malformed input (no start codes, a start code with no NAL header byte)
/// returns `None`; this type never panics on untrusted bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnnexBJoin {
    /// The most recent SPS NAL seen, start code included. Empty until one
    /// arrives.
    pub sps: Vec<u8>,
    /// The most recent PPS NAL seen, start code included. Empty until one
    /// arrives.
    pub pps: Vec<u8>,
}

impl AnnexBJoin {
    /// An empty joiner: no parameter sets cached yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Normalise one access unit. Returns the (possibly prepended) AU bytes
    /// and whether it is a keyframe (any NAL of type 5), or `None` if the
    /// input carries no recognisable NAL unit.
    pub fn process(&mut self, au: &[u8]) -> Option<(Vec<u8>, bool)> {
        let starts = find_start_codes(au);
        if starts.is_empty() {
            return None;
        }
        // (start, end, nal_type) per NAL; `end` is the next start code or EOF.
        let mut nals: Vec<(usize, usize, u8)> = Vec::with_capacity(starts.len());
        for (index, &(pos, code_len)) in starts.iter().enumerate() {
            let header = pos + code_len;
            if header >= au.len() {
                continue; // a trailing start code with no header byte
            }
            let end = starts.get(index + 1).map_or(au.len(), |&(next, _)| next);
            if end <= header {
                continue; // an empty NAL between two start codes
            }
            nals.push((pos, end, au[header] & 0x1f));
        }
        if nals.is_empty() {
            return None;
        }

        // Refresh the cache from whatever parameter sets this AU carries, so
        // the prepend below uses this AU's own sets when it has them.
        for &(start, end, nal_type) in &nals {
            match nal_type {
                7 => self.sps = au[start..end].to_vec(),
                8 => self.pps = au[start..end].to_vec(),
                _ => {}
            }
        }

        let keyframe = nals.iter().any(|&(_, _, nal_type)| nal_type == 5);
        let first_start = starts[0].0;
        if !keyframe {
            return Some((au[first_start..].to_vec(), false));
        }

        // Strip the AU's leading SPS/PPS run: those bytes are re-emitted from
        // the cache (identical when the AU carried them itself, so the
        // already-complete IDR is unchanged) in canonical SPS-then-PPS
        // order, followed by the rest of the AU from its first non-parameter
        // NAL.
        let mut rest = first_start;
        for &(_, end, nal_type) in &nals {
            if nal_type == 7 || nal_type == 8 {
                rest = end;
            } else {
                break;
            }
        }
        let mut out = Vec::with_capacity(self.sps.len() + self.pps.len() + (au.len() - rest));
        out.extend_from_slice(&self.sps);
        out.extend_from_slice(&self.pps);
        out.extend_from_slice(&au[rest..]);
        Some((out, true))
    }
}

/// Every Annex-B start code in `au`, as `(offset, code_length)` — 3 bytes for
/// `00 00 01`, 4 for `00 00 00 01`. Overlapping zero runs are consumed by the
/// longer code: after a start code the scan resumes past it.
fn find_start_codes(au: &[u8]) -> Vec<(usize, usize)> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 2 < au.len() {
        if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
            starts.push((i, 3));
            i += 3;
        } else if i + 3 < au.len()
            && au[i] == 0
            && au[i + 1] == 0
            && au[i + 2] == 0
            && au[i + 3] == 1
        {
            starts.push((i, 4));
            i += 4;
        } else {
            i += 1;
        }
    }
    starts
}

/// What one Annex-B access unit carries, from a single non-copying scan.
///
/// `sps`/`pps` are the most recent parameter-set NALs found in the unit, start
/// code included (the form a decoder expects prepended to an IDR that lacks
/// its own). Every other NAL — a P-frame's slices above all — is only
/// inspected for its type, never copied.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AnnexBScan {
    pub has_idr: bool,
    pub has_sps: bool,
    pub has_pps: bool,
    pub sps: Option<Vec<u8>>,
    pub pps: Option<Vec<u8>>,
}

/// Scan one Annex-B access unit for an IDR slice (NAL type 5) and SPS/PPS
/// parameter sets (types 7 and 8), handling both 3- and 4-byte start codes,
/// ignoring trailing zero bytes and every other NAL type (AUD, SEI, slices).
/// Pure, and allocation-free for a unit with no parameter sets.
pub(crate) fn scan_annexb(au: &[u8]) -> AnnexBScan {
    let mut out = AnnexBScan::default();
    // (offset of the start code, its length, NAL type) of the NAL in progress.
    let mut current: Option<(usize, usize, u8)> = None;
    let mut i = 0usize;
    while i + 2 < au.len() {
        let code_len = if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
            3
        } else if i + 3 < au.len()
            && au[i] == 0
            && au[i + 1] == 0
            && au[i + 2] == 0
            && au[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };
        if let Some((start, clen, nal_type)) = current {
            record_nal(&mut out, au, start, i, clen, nal_type);
        }
        let header = i + code_len;
        current = if header < au.len() {
            Some((i, code_len, au[header] & 0x1f))
        } else {
            None
        };
        i += code_len;
    }
    if let Some((start, clen, nal_type)) = current {
        record_nal(&mut out, au, start, au.len(), clen, nal_type);
    }
    out
}

/// Record one scanned NAL: set the presence flags, and clone only SPS/PPS
/// bytes (start code included) after trimming Annex-B trailing zero bytes.
fn record_nal(
    out: &mut AnnexBScan,
    au: &[u8],
    start: usize,
    end: usize,
    code_len: usize,
    nal_type: u8,
) {
    let mut end = end.min(au.len());
    while end > start + code_len && au[end - 1] == 0 {
        end -= 1;
    }
    if end <= start + code_len {
        return; // a start code with no NAL payload
    }
    match nal_type {
        5 => out.has_idr = true,
        7 => {
            out.has_sps = true;
            out.sps = Some(au[start..end].to_vec());
        }
        8 => {
            out.has_pps = true;
            out.pps = Some(au[start..end].to_vec());
        }
        _ => {}
    }
}

/// The OpenH264 encoder for one content profile, boxed behind the trait.
fn make_openh264(
    content: Content,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
) -> Result<Box<dyn VideoEncoder>, EncodeError> {
    let inner = match content {
        Content::Camera => OpenH264Encoder::new(width, height, fps, bitrate_bps)?,
        Content::Screen => OpenH264Encoder::screen_encoder(width, height, fps, bitrate_bps)?,
    };
    Ok(Box::new(inner))
}

/// Try to build the Media Foundation encoder for this geometry.
///
/// `MfH264Encoder::new` is a geometry-only constructor (the Track A2
/// contract): camera and screen share it, so the content profile does not
/// change the call — any usage differences live inside `codec_mf`. Where the
/// module is not compiled in, this is an `Unavailable` error, which is what
/// makes SoftwareOnly/Auto selection honest on the default build and on
/// Linux: the factory falls back (Auto) or errors (HardwareOnly) on it.
#[cfg(all(
    target_os = "windows",
    any(
        feature = "camera-mf",
        feature = "screen-wgc",
        feature = "audio-device"
    )
))]
fn try_mf_encoder(
    _content: Content,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
) -> Result<(Box<dyn VideoEncoder>, Option<String>), EncodeError> {
    let encoder = crate::codec_mf::MfH264Encoder::new(width, height, fps, bitrate_bps)?;
    let mft_name = encoder.selected_mft_name().map(str::to_string);
    Ok((Box::new(encoder), mft_name))
}

/// See the Windows variant: without `codec_mf` compiled in there is no
/// hardware encoder to try.
#[cfg(not(all(
    target_os = "windows",
    any(
        feature = "camera-mf",
        feature = "screen-wgc",
        feature = "audio-device"
    )
)))]
fn try_mf_encoder(
    _content: Content,
    _width: u32,
    _height: u32,
    _fps: u32,
    _bitrate_bps: u32,
) -> Result<(Box<dyn VideoEncoder>, Option<String>), EncodeError> {
    Err(EncodeError::Unavailable(
        "the Media Foundation encoder is not compiled into this build".to_string(),
    ))
}

/// An [`AutoH264Encoder`] is the encoder a layer actually holds: a hardware
/// encoder when policy and platform allow one, OpenH264 otherwise, with a
/// one-way runtime fallback if the hardware encoder starts failing.
///
/// The fallback exists because the failure that matters is not at
/// construction — it is a driver reset or a device loss three minutes into a
/// share. When a hardware-backed `encode` returns an error, the wrapper
/// warns once, swaps the inner encoder to a fresh OpenH264 of the same
/// geometry and content, and re-encodes that picture as a keyframe (the
/// receiver's chain belongs to the old encoder; a forced IDR is the only
/// honest resumption). From then on the stream is software for its lifetime.
pub struct AutoH264Encoder {
    inner: Box<dyn VideoEncoder>,
    backend: CodecBackend,
    policy: HwPolicy,
    content: Content,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    warned: bool,
    join: AnnexBJoin,
    mft_name: Option<String>,
}

impl AutoH264Encoder {
    /// Build a **camera** encoder, selecting the backend by `OPENROOM_HW_VIDEO`
    /// (see the module note). Mirrors [`OpenH264Encoder::new`]'s signature so
    /// call sites swap by name only.
    pub fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self, EncodeError> {
        Self::build_with_policy(
            hw_policy_from_env(),
            Content::Camera,
            width,
            height,
            fps,
            bitrate_bps,
        )
    }

    /// Build a **camera** encoder under an explicit [`HwPolicy`], bypassing
    /// `OPENROOM_HW_VIDEO`. The env-reading [`Self::new`] above is this with the
    /// env policy, unchanged.
    pub fn new_with_policy(
        policy: HwPolicy,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, EncodeError> {
        Self::build_with_policy(policy, Content::Camera, width, height, fps, bitrate_bps)
    }

    /// Build a **screen-share** encoder. Mirrors
    /// [`OpenH264Encoder::screen_encoder`]'s signature.
    pub fn screen_encoder(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, EncodeError> {
        Self::build_with_policy(
            hw_policy_from_env(),
            Content::Screen,
            width,
            height,
            fps,
            bitrate_bps,
        )
    }

    /// Build a **screen-share** encoder under an explicit [`HwPolicy`],
    /// bypassing `OPENROOM_HW_VIDEO`. The env-reading [`Self::screen_encoder`]
    /// above is this with the env policy, unchanged.
    pub fn screen_encoder_with_policy(
        policy: HwPolicy,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, EncodeError> {
        Self::build_with_policy(policy, Content::Screen, width, height, fps, bitrate_bps)
    }

    fn build_with_policy(
        policy: HwPolicy,
        content: Content,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, EncodeError> {
        // The availability bit is "the MF module is compiled in", not "an MF
        // encoder will build": construction can still fail (no hardware
        // device), and Auto absorbs that below while HardwareOnly surfaces
        // it. On Linux this is false, so Auto resolves to OpenH264 and the
        // VA-API probe (query-only) never pretends to select an encode path.
        let selected = select_backend(policy, mf_compiled_in())?;
        match selected {
            CodecBackend::MfHardware => {
                match try_mf_encoder(content, width, height, fps, bitrate_bps) {
                    Ok((inner, mft_name)) => {
                        let mut encoder = Self::from_box(
                            inner,
                            CodecBackend::MfHardware,
                            policy,
                            width,
                            height,
                            fps,
                            bitrate_bps,
                            content,
                        );
                        encoder.mft_name = mft_name;
                        Ok(encoder)
                    }
                    Err(e) if policy == HwPolicy::Auto => {
                        tracing::info!(
                            "hw_codec: hardware encoder unavailable ({e}); using OpenH264"
                        );
                        Self::openh264(policy, content, width, height, fps, bitrate_bps)
                    }
                    Err(e) => Err(e),
                }
            }
            // Vaapi is never selected (probe-only), but the match stays
            // exhaustive so a future verified VA-API path has one obvious
            // place to land.
            CodecBackend::Vaapi | CodecBackend::OpenH264 => {
                // FnF-7 telemetry: the operator asked for software-only, so
                // name that reason explicitly rather than letting the quiet
                // OpenH264 selection look like an unremarked fallback.
                if policy == HwPolicy::SoftwareOnly {
                    tracing::info!(
                        reason = "env_disabled",
                        "hw_codec: video encode on OpenH264 (OPENROOM_HW_VIDEO=0 disabled hardware)"
                    );
                }
                Self::openh264(policy, content, width, height, fps, bitrate_bps)
            }
        }
    }

    fn openh264(
        policy: HwPolicy,
        content: Content,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, EncodeError> {
        let inner = make_openh264(content, width, height, fps, bitrate_bps)?;
        Ok(Self::from_box(
            inner,
            CodecBackend::OpenH264,
            policy,
            width,
            height,
            fps,
            bitrate_bps,
            content,
        ))
    }

    /// Assemble from an already-built inner encoder. The factories use it,
    /// and the fallback test uses it to inject an encoder that fails on its
    /// first picture.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_box(
        inner: Box<dyn VideoEncoder>,
        backend: CodecBackend,
        policy: HwPolicy,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        content: Content,
    ) -> Self {
        Self {
            inner,
            backend,
            policy,
            content,
            width,
            height,
            fps,
            bitrate_bps,
            warned: false,
            join: AnnexBJoin::new(),
            mft_name: None,
        }
    }

    /// The backend this stream resolved to (and still is, unless a runtime
    /// fallback already swapped it to OpenH264).
    pub fn resolved_backend(&self) -> CodecBackend {
        self.backend
    }

    /// The friendly name of the Media Foundation encoder MFT behind this
    /// encoder, when the MF backend is in force and the winning candidate
    /// carried a name. `None` for OpenH264 (and after a runtime fallback
    /// swapped the inner encoder to software).
    pub fn selected_mft_name(&self) -> Option<&str> {
        if self.backend == CodecBackend::MfHardware {
            self.mft_name.as_deref()
        } else {
            None
        }
    }
}

impl VideoEncoder for AutoH264Encoder {
    fn encode(
        &mut self,
        frame: &YuvFrame,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>, EncodeError> {
        let hardware = self.backend == CodecBackend::MfHardware;
        match self.inner.encode(frame, force_keyframe) {
            Ok(out) => {
                let mut out = out;
                if hardware && let Some(encoded) = out.as_mut() {
                    // Normalise hardware output: an MF IDR is not obliged to
                    // carry its SPS/PPS, and a receiver needs them (see
                    // AnnexBJoin). Unrecognisable output passes through
                    // untouched rather than being dropped here.
                    let processed = self.join.process(&encoded.bytes);
                    if let Some((bytes, keyframe)) = processed {
                        encoded.bytes = bytes;
                        encoded.keyframe = keyframe;
                    }
                }
                Ok(out)
            }
            Err(e)
                if self.backend != CodecBackend::OpenH264
                    && self.policy != HwPolicy::HardwareOnly =>
            {
                if !self.warned {
                    tracing::info!(
                        "hw_codec: {} encoder failed ({e}); falling back to OpenH264",
                        self.backend.name()
                    );
                    self.warned = true;
                }
                match make_openh264(
                    self.content,
                    self.width,
                    self.height,
                    self.fps,
                    self.bitrate_bps,
                ) {
                    Ok(inner) => {
                        self.inner = inner;
                        self.mft_name = None;
                        self.backend = CodecBackend::OpenH264;
                        // The old encoder's reference chain is gone with it:
                        // this picture must be an IDR the receiver can start
                        // from, whatever the caller asked for.
                        self.inner.encode(frame, true)
                    }
                    Err(_) => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    }

    fn dimensions(&self) -> (u32, u32) {
        self.inner.dimensions()
    }

    fn backend(&self) -> &'static str {
        self.backend.name()
    }
}

/// The Media Foundation decoder behind the decode worker: MF hands back NV12,
/// the pipeline's contract is I420, so each decoded picture is repacked
/// straight into a pooled I420 `YuvFrame` by `MfH264Decoder::decode_i420`
/// (aperture/stride aware, no intermediate joined buffer) and the repack time
/// travels back to the pipeline with the picture.
#[cfg(all(
    target_os = "windows",
    any(
        feature = "camera-mf",
        feature = "screen-wgc",
        feature = "audio-device"
    )
))]
struct MfDecoderShim {
    inner: crate::codec_mf::MfH264Decoder,
}

/// One decode worker reply: the decoded picture (if any) and the CPU
/// NV12→I420 repack time of that picture in microseconds.
type MfDecodeReply = Result<Option<(YuvFrame, u32)>, DecodeError>;

/// What the MF decode worker calls: decode one access unit into a picture and
/// the CPU conversion time in microseconds (0 when the backend has no CPU
/// conversion). Separate from [`VideoDecoder`] so the reply can carry the
/// repack timing without changing that trait.
#[cfg(any(
    all(
        target_os = "windows",
        any(
            feature = "camera-mf",
            feature = "screen-wgc",
            feature = "audio-device"
        )
    ),
    test
))]
trait MfWorkerDecoder {
    fn decode_for_worker(&mut self, access_unit: &[u8]) -> MfDecodeReply;
}

#[cfg(all(
    target_os = "windows",
    any(
        feature = "camera-mf",
        feature = "screen-wgc",
        feature = "audio-device"
    )
))]
impl VideoDecoder for MfDecoderShim {
    fn path(&self) -> crate::decode::DecodePath {
        crate::decode::DecodePath::Hardware
    }

    fn decode(&mut self, access_unit: &[u8]) -> Result<Option<YuvFrame>, DecodeError> {
        Ok(self
            .inner
            .decode_i420(access_unit)?
            .map(|(frame, _convert_us)| frame))
    }
}

#[cfg(all(
    target_os = "windows",
    any(
        feature = "camera-mf",
        feature = "screen-wgc",
        feature = "audio-device"
    )
))]
impl MfWorkerDecoder for MfDecoderShim {
    fn decode_for_worker(&mut self, access_unit: &[u8]) -> MfDecodeReply {
        self.inner.decode_i420(access_unit)
    }
}

/// How long the caller waits for the MF decode worker before treating it
/// as wedged. A healthy hardware decode of one access unit is well inside
/// this; a blocking MFT must never hold the pipeline thread indefinitely.
const MF_DECODE_TIMEOUT: Duration = Duration::from_millis(250);

/// One decode request to the MF worker thread. The decoder itself is built
/// and owned inside that thread (COM handles never cross threads); the
/// caller only ever holds this channel end. The fields are read only
/// inside the worker, which is compiled out of non-MF/non-test builds
/// (where the channel is always empty), hence the allow there.
#[cfg_attr(
    not(all(any(
        all(
            target_os = "windows",
            any(
                feature = "camera-mf",
                feature = "screen-wgc",
                feature = "audio-device"
            )
        ),
        test
    ))),
    allow(dead_code)
)]
struct MfDecodeRequest {
    au: Vec<u8>,
    reply: Sender<MfDecodeReply>,
}

/// Spawn the MF decode worker, constructing the decoder inside the worker
/// thread via `make` and handing the construction result back through a
/// handshake channel. The caller keeps the request sender; dropping it (or
/// abandoning the slot after a timeout) lets the worker exit once any
/// in-flight decode returns.
#[cfg(any(
    all(
        target_os = "windows",
        any(
            feature = "camera-mf",
            feature = "screen-wgc",
            feature = "audio-device"
        )
    ),
    test
))]
fn spawn_mf_decode_worker_with<D>(
    make: impl FnOnce() -> Result<(D, Option<String>), DecodeError> + Send + 'static,
) -> Result<(Sender<MfDecodeRequest>, Option<String>), DecodeError>
where
    D: MfWorkerDecoder + 'static,
{
    let (request_tx, request_rx) = mpsc::channel::<MfDecodeRequest>();
    let (init_tx, init_rx) = mpsc::channel::<Result<Option<String>, DecodeError>>();
    std::thread::Builder::new()
        .name("hw-mf-decode".to_string())
        .spawn(move || {
            let (mut decoder, mft_name) = match make() {
                Ok(pair) => pair,
                Err(e) => {
                    let _ = init_tx.send(Err(e));
                    return;
                }
            };
            if init_tx.send(Ok(mft_name)).is_err() {
                return;
            }
            while let Ok(request) = request_rx.recv() {
                let result = decoder.decode_for_worker(&request.au);
                let _ = request.reply.send(result);
            }
        })
        .map_err(|e| DecodeError::Unavailable(format!("mf-hw decode worker spawn failed: {e}")))?;
    match init_rx.recv() {
        Ok(result) => result.map(|mft_name| (request_tx, mft_name)),
        Err(_) => Err(DecodeError::Unavailable(
            "mf-hw decode worker exited during construction".to_string(),
        )),
    }
}

/// Spawn the Media Foundation decode worker. `Unavailable` where the module
/// is not compiled in; the caller falls back to OpenH264.
#[cfg(all(
    target_os = "windows",
    any(
        feature = "camera-mf",
        feature = "screen-wgc",
        feature = "audio-device"
    )
))]
fn spawn_mf_decode_worker() -> Result<(Sender<MfDecodeRequest>, Option<String>), DecodeError> {
    spawn_mf_decode_worker_with(|| {
        let decoder = crate::codec_mf::MfH264Decoder::new()?;
        let mft_name = decoder.selected_mft_name().map(str::to_string);
        Ok::<(MfDecoderShim, Option<String>), DecodeError>((
            MfDecoderShim { inner: decoder },
            mft_name,
        ))
    })
}

/// See the Windows variant: without `codec_mf` compiled in there is no
/// hardware decoder to try.
#[cfg(not(all(
    target_os = "windows",
    any(
        feature = "camera-mf",
        feature = "screen-wgc",
        feature = "audio-device"
    )
)))]
fn spawn_mf_decode_worker() -> Result<(Sender<MfDecodeRequest>, Option<String>), DecodeError> {
    Err(DecodeError::Unavailable(
        "the Media Foundation decoder is not compiled into this build".to_string(),
    ))
}

/// How many consecutive hardware decode failures (error or timeout, with no
/// picture in between) swap a slot to OpenH264. One bad access unit is not a
/// dead decoder; three in a row is.
pub const HW_FALLBACK_STRIKES: u32 = 3;

/// Next consecutive-failure strike count after one hardware decode attempt: a
/// produced picture (`failed = false`) resets to 0; a failed attempt increments,
/// saturating at [`HW_FALLBACK_STRIKES`]. Pure, so the fallback threshold is a
/// unit test with no hardware.
pub fn next_hw_failure_strikes(strikes: u32, failed: bool) -> u32 {
    if failed {
        strikes.saturating_add(1).min(HW_FALLBACK_STRIKES)
    } else {
        0
    }
}

/// The decoder a pipeline slot actually holds: OpenH264 by default, Media
/// Foundation when `OPENROOM_HW_DECODE` explicitly opts in (`1`/truthy; unset
/// and `auto` keep OpenH264 — see the module docs for the measured reason),
/// with a one-way runtime fallback to OpenH264 after [`HW_FALLBACK_STRIKES`]
/// consecutive hardware failures (each failed unit is dropped and reported as
/// `Ok(None)`; the caller's keyframe-request machinery and pre-IDR gate repair
/// the chain).
pub struct AutoH264Decoder {
    inner: Box<dyn VideoDecoder>,
    backend: CodecBackend,
    policy: HwPolicy,
    warned: bool,
    mf_tx: Option<Sender<MfDecodeRequest>>,
    mf_dead: bool,
    mft_name: Option<String>,
    /// Consecutive failed hardware decodes since the last produced picture.
    hw_strikes: u32,
    /// The CPU repack time reported by the last hardware picture, microseconds;
    /// taken by the pipeline to accumulate `convert_ms_avg`.
    last_convert_us: Option<u32>,
}

impl AutoH264Decoder {
    /// Build a decoder slot by the `OPENROOM_HW_DECODE` policy: Media Foundation
    /// only when explicitly opted in (`1`/`true`/`on`/`yes`), OpenH264 otherwise
    /// (unset, `auto`, and falsy values) — and `OPENROOM_HW_VIDEO=off`/`sw` still
    /// forces OpenH264 over an explicit opt-in.
    /// Only a broken OpenH264 install makes this fail, and that failure is
    /// reported rather than hidden.
    pub fn new() -> Result<Self, DecodeError> {
        Self::new_with_policy(hw_decode_enabled_env())
    }

    /// Build a decoder slot with an explicit hardware-decode decision,
    /// bypassing `OPENROOM_HW_DECODE`. The `OPENROOM_HW_VIDEO` policy is still read from
    /// the environment: `HardwareOnly` propagates hardware failures instead of
    /// swapping to OpenH264, and `SoftwareOnly` overrides the decision so the
    /// slot is OpenH264 with no Media Foundation probe (see
    /// [`decode_mf_allowed`]). `hw_decode = false` is exactly the OpenH264
    /// path.
    pub fn new_with_policy(hw_decode: bool) -> Result<Self, DecodeError> {
        Self::new_with_hw_policy(hw_decode, hw_policy_from_env())
    }

    /// [`Self::new_with_policy`] with the policy passed in rather than read
    /// from the environment, so the software-only override is unit-testable
    /// without touching process-global environment state.
    fn new_with_hw_policy(hw_decode: bool, policy: HwPolicy) -> Result<Self, DecodeError> {
        // FnF-7: `OPENROOM_HW_VIDEO=0` overrides `OPENROOM_HW_DECODE=1` — software-only
        // must never probe Media Foundation, for decode any more than for
        // encode (see `decode_mf_allowed`).
        let allowed = decode_mf_allowed(hw_decode, policy);
        if hw_decode && !allowed {
            tracing::info!(
                reason = "env_disabled",
                "hw_codec: hardware decode disabled by OPENROOM_HW_VIDEO=0; using OpenH264"
            );
        }
        if allowed {
            match spawn_mf_decode_worker() {
                Ok((mf_tx, mft_name)) => {
                    // The MF decoder lives in its worker thread; `inner` is
                    // the prebuilt OpenH264 fallback the slot swaps to if the
                    // worker errors, times out, or disconnects.
                    let inner = OpenH264Decoder::new()?;
                    tracing::info!(
                        "hw_codec: mf-hw decoder selected (OPENROOM_HW_DECODE opt-in) mft={}",
                        mft_name.as_deref().unwrap_or("-")
                    );
                    return Ok(Self {
                        inner: Box::new(inner),
                        backend: CodecBackend::MfHardware,
                        policy,
                        warned: false,
                        mf_tx: Some(mf_tx),
                        mf_dead: false,
                        mft_name,
                        hw_strikes: 0,
                        last_convert_us: None,
                    });
                }
                Err(e) => {
                    if policy == HwPolicy::HardwareOnly {
                        return Err(e);
                    }
                    tracing::info!("hw_codec: hardware decoder unavailable ({e}); using OpenH264");
                }
            }
        }
        let inner = OpenH264Decoder::new()?;
        Ok(Self::from_box(
            Box::new(inner),
            CodecBackend::OpenH264,
            policy,
        ))
    }

    /// Assemble from an already-built inner decoder (factories and tests).
    pub(crate) fn from_box(
        inner: Box<dyn VideoDecoder>,
        backend: CodecBackend,
        policy: HwPolicy,
    ) -> Self {
        Self {
            inner,
            backend,
            policy,
            warned: false,
            mf_tx: None,
            mf_dead: false,
            mft_name: None,
            hw_strikes: 0,
            last_convert_us: None,
        }
    }

    /// The backend this slot resolved to (and still is, unless a runtime
    /// fallback already swapped it to OpenH264).
    pub fn resolved_backend(&self) -> CodecBackend {
        self.backend
    }

    /// The CPU conversion time (microseconds) reported by the last hardware
    /// decode call that produced a picture, if any. `None` for OpenH264 and
    /// for calls that produced no picture; taking it clears it so one call's
    /// repack is counted once.
    pub fn take_convert_us(&mut self) -> Option<u32> {
        self.last_convert_us.take()
    }

    /// Record one failed hardware attempt on the MF worker path. Below the
    /// strike limit the slot keeps trying and the unit is dropped (`Ok(None)`);
    /// on the third consecutive failure it swaps to the prebuilt OpenH264
    /// inner decoder with one `warn!` line and drops the worker sender (the
    /// worker exits and drops the MFT on its own thread).
    fn note_worker_failure(&mut self, timed_out: bool) {
        self.hw_strikes = next_hw_failure_strikes(self.hw_strikes, true);
        if self.hw_strikes < HW_FALLBACK_STRIKES {
            return;
        }
        if !self.warned {
            tracing::warn!("mf_hw decode failed 3 consecutive times; falling back to openh264");
            self.warned = true;
        }
        self.mf_tx = None;
        if timed_out {
            self.mf_dead = true;
        }
        self.mft_name = None;
        self.backend = CodecBackend::OpenH264;
        self.hw_strikes = 0;
    }

    /// Record one failed hardware attempt on the inner-decoder path (the
    /// from-box shape and any non-worker hardware backend). Below the strike
    /// limit it just counts; on the third consecutive failure it builds a
    /// fresh OpenH264 decoder and swaps to it.
    fn note_inner_failure(&mut self) -> Result<(), DecodeError> {
        self.hw_strikes = next_hw_failure_strikes(self.hw_strikes, true);
        if self.hw_strikes < HW_FALLBACK_STRIKES {
            return Ok(());
        }
        if !self.warned {
            tracing::warn!("mf_hw decode failed 3 consecutive times; falling back to openh264");
            self.warned = true;
        }
        let decoder = OpenH264Decoder::new()?;
        self.inner = Box::new(decoder);
        self.mft_name = None;
        self.backend = CodecBackend::OpenH264;
        self.hw_strikes = 0;
        Ok(())
    }

    /// The friendly name of the Media Foundation decoder MFT behind this
    /// slot, when the MF backend is in force and the winning candidate
    /// carried a name. `None` for OpenH264 (and after a runtime fallback
    /// or timeout swapped the slot to software).
    pub fn selected_mft_name(&self) -> Option<&str> {
        if self.backend == CodecBackend::MfHardware {
            self.mft_name.as_deref()
        } else {
            None
        }
    }
}

impl VideoDecoder for AutoH264Decoder {
    fn path(&self) -> crate::decode::DecodePath {
        if self.mf_tx.is_some() {
            crate::decode::DecodePath::Hardware
        } else {
            self.inner.path()
        }
    }

    fn decode(&mut self, access_unit: &[u8]) -> Result<Option<YuvFrame>, DecodeError> {
        self.last_convert_us = None;
        if self.mf_dead
            && self.backend == CodecBackend::MfHardware
            && self.policy == HwPolicy::HardwareOnly
        {
            return Err(DecodeError::Unavailable(
                "mf-hw decoder timed out; hardware decode is forced".to_string(),
            ));
        }
        if let Some(mf_tx) = self.mf_tx.clone() {
            let (reply_tx, reply_rx) = mpsc::channel();
            let reply = match mf_tx.send(MfDecodeRequest {
                au: access_unit.to_vec(),
                reply: reply_tx,
            }) {
                Ok(()) => reply_rx.recv_timeout(MF_DECODE_TIMEOUT).ok(),
                Err(_) => None,
            };
            match reply {
                Some(Ok(Some((frame, convert_us)))) => {
                    self.last_convert_us = Some(convert_us);
                    self.hw_strikes = next_hw_failure_strikes(self.hw_strikes, false);
                    return Ok(Some(frame));
                }
                // The MFT produced no picture this call: normal reorder or
                // warm-up latency, neither a success nor a strike.
                Some(Ok(None)) => return Ok(None),
                Some(Err(e)) => {
                    if self.policy == HwPolicy::HardwareOnly {
                        return Err(e);
                    }
                    // Strikes 1-2 drop the unit (Ok(None)) so the pipeline
                    // asks for a keyframe; strike 3 swaps to OpenH264.
                    self.note_worker_failure(false);
                    return Ok(None);
                }
                None => {
                    // Timed out (or the worker is gone).
                    if self.policy == HwPolicy::HardwareOnly {
                        if !self.warned {
                            tracing::info!(
                                "hw_codec: mf-hw decoder timed out; no fallback (hardware forced)"
                            );
                            self.warned = true;
                        }
                        self.mf_tx = None;
                        self.mf_dead = true;
                        self.mft_name = None;
                        return Err(DecodeError::Unavailable(
                            "mf-hw decoder timed out".to_string(),
                        ));
                    }
                    self.note_worker_failure(true);
                    return Ok(None);
                }
            }
        }
        match self.inner.decode(access_unit) {
            Ok(Some(frame)) => {
                self.hw_strikes = next_hw_failure_strikes(self.hw_strikes, false);
                Ok(Some(frame))
            }
            Ok(None) => Ok(None),
            Err(e)
                if self.backend == CodecBackend::MfHardware
                    && self.policy != HwPolicy::HardwareOnly =>
            {
                // Strikes 1-2 drop the unit without an error so the pipeline
                // asks for a keyframe; strike 3 swaps to OpenH264 and drops
                // the unit that failed on the dead decoder.
                match self.note_inner_failure() {
                    Ok(()) => Ok(None),
                    Err(_) => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Condvar, Mutex};

    use super::*;
    use crate::decode::DecodePath;

    /// A picture with a luma gradient, so a flat-black shortcut or a sheared
    /// plane cannot pass the encode/decode checks below.
    fn picture(width: u32, height: u32) -> YuvFrame {
        let mut frame = YuvFrame::black(width, height);
        for (i, byte) in frame.y.iter_mut().enumerate() {
            *byte = 16 + ((i as u32) % 200) as u8;
        }
        frame
    }

    #[test]
    fn hw_policy_parsing_is_trimmed_case_insensitive_and_defaults_to_auto() {
        assert_eq!(parse_hw_policy(None), HwPolicy::Auto);
        for value in [
            "0", "off", "false", "sw", "software", " SW ", "Off", "FALSE",
        ] {
            assert_eq!(
                parse_hw_policy(Some(value)),
                HwPolicy::SoftwareOnly,
                "{value:?}"
            );
        }
        for value in ["hw", "force", " HW ", "Force"] {
            assert_eq!(
                parse_hw_policy(Some(value)),
                HwPolicy::HardwareOnly,
                "{value:?}"
            );
        }
        // Truthy-looking values are not hardware spellings: they stay Auto.
        for value in ["", "1", "true", "on", "yes", "banana"] {
            assert_eq!(parse_hw_policy(Some(value)), HwPolicy::Auto, "{value:?}");
        }
    }

    #[test]
    fn hw_decode_parsing_is_opt_in_only() {
        for value in ["1", "true", "on", "yes", " TRUE ", "On"] {
            assert!(parse_hw_decode(Some(value)), "{value:?}");
        }
        for value in ["0", "off", "false", "", "2", "hw"] {
            assert!(!parse_hw_decode(Some(value)), "{value:?}");
        }
        assert!(!parse_hw_decode(None));
    }

    #[test]
    fn resolve_hw_decode_default_on_selects_auto_but_explicit_off_wins() {
        // Unset / auto / unknown take the platform default.
        assert!(resolve_hw_decode(None, true));
        assert!(!resolve_hw_decode(None, false));
        for value in ["auto", " AUTO ", "", "banana", "2", "hw"] {
            assert!(resolve_hw_decode(Some(value), true), "{value:?} default on");
            assert!(
                !resolve_hw_decode(Some(value), false),
                "{value:?} default off"
            );
        }
        // Explicit truthy always enables, whatever the default.
        for value in ["1", "true", "on", "yes", " TRUE ", "On"] {
            assert!(resolve_hw_decode(Some(value), false), "{value:?}");
            assert!(resolve_hw_decode(Some(value), true), "{value:?}");
        }
        // Explicit falsy always disables, even when the default is on.
        for value in ["0", "off", "false", "sw", "software", "no", " OFF ", "Sw"] {
            assert!(!resolve_hw_decode(Some(value), true), "{value:?}");
            assert!(!resolve_hw_decode(Some(value), false), "{value:?}");
        }
        // OPENROOM_HW_VIDEO=off still beats an auto-on decode default.
        assert!(!decode_mf_allowed(
            resolve_hw_decode(None, true),
            HwPolicy::SoftwareOnly
        ));
    }

    #[test]
    fn scan_annexb_finds_idr_and_parameter_sets_without_copying_slices() {
        let complete = join(&[&sps(), &pps(), &idr()]);
        let scan = scan_annexb(&complete);
        assert!(scan.has_idr && scan.has_sps && scan.has_pps);
        assert_eq!(scan.sps.as_deref(), Some(&sps()[..]));
        assert_eq!(scan.pps.as_deref(), Some(&pps()[..]));

        // A P-frame AU carries no IDR and no parameter sets; the scan does not
        // clone anything for it.
        let scan = scan_annexb(&p_frame());
        assert!(!scan.has_idr && !scan.has_sps && !scan.has_pps);
        assert!(scan.sps.is_none() && scan.pps.is_none());

        // 3- and 4-byte start codes, AUD/SEI ignored, trailing zero bytes
        // trimmed from the extracted parameter sets.
        let mut mixed = Vec::new();
        mixed.extend_from_slice(&[0, 0, 0, 1, 0x09, 0xf0]); // AUD
        mixed.extend_from_slice(&[0, 0, 0, 1, 0x06, 0x05, 0x01]); // SEI
        mixed.extend_from_slice(&sps());
        mixed.push(0);
        mixed.extend_from_slice(&pps());
        mixed.extend_from_slice(&idr());
        mixed.extend_from_slice(&[0, 0, 0]); // trailing zero bytes
        let scan = scan_annexb(&mixed);
        assert!(scan.has_idr && scan.has_sps && scan.has_pps);
        assert_eq!(scan.sps.as_deref(), Some(&sps()[..]));
        assert_eq!(scan.pps.as_deref(), Some(&pps()[..]));

        // Garbage and truncations never panic and never invent a NAL.
        assert_eq!(scan_annexb(&[]), AnnexBScan::default());
        assert_eq!(
            scan_annexb(&[0xde, 0xad, 0xbe, 0xef]),
            AnnexBScan::default()
        );
        for len in 0..=complete.len() {
            let _ = scan_annexb(&complete[..len]);
        }
    }

    #[test]
    fn backend_selection_matrix_is_pure_and_platform_independent() {
        // Auto: hardware when available, software otherwise.
        assert_eq!(
            select_backend(HwPolicy::Auto, true).expect("auto+hw"),
            CodecBackend::MfHardware
        );
        assert_eq!(
            select_backend(HwPolicy::Auto, false).expect("auto, no hw"),
            CodecBackend::OpenH264
        );
        // SoftwareOnly never selects hardware, available or not.
        for available in [true, false] {
            assert_eq!(
                select_backend(HwPolicy::SoftwareOnly, available).expect("sw"),
                CodecBackend::OpenH264
            );
        }
        // HardwareOnly: hardware, or a named Unavailable — never a silent
        // downgrade to software.
        assert_eq!(
            select_backend(HwPolicy::HardwareOnly, true).expect("hw"),
            CodecBackend::MfHardware
        );
        let err = select_backend(HwPolicy::HardwareOnly, false)
            .expect_err("forced hardware with none available must fail");
        assert!(matches!(err, EncodeError::Unavailable(_)), "{err}");
        // The names receipts print.
        assert_eq!(CodecBackend::MfHardware.name(), "mf-hw");
        assert_eq!(CodecBackend::Vaapi.name(), "vaapi");
        assert_eq!(CodecBackend::OpenH264.name(), "openh264");
    }

    fn sps() -> Vec<u8> {
        vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f, 0xac]
    }

    fn sps_v2() -> Vec<u8> {
        vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x20, 0xad]
    }

    fn pps() -> Vec<u8> {
        vec![0, 0, 0, 1, 0x68, 0xeb, 0xef, 0x2c]
    }

    fn idr() -> Vec<u8> {
        // A 3-byte start code on purpose: both code lengths must parse.
        vec![0, 0, 1, 0x65, 0x88, 0x84, 0x00, 0x33]
    }

    fn p_frame() -> Vec<u8> {
        vec![0, 0, 0, 1, 0x41, 0x9a, 0x22, 0x11]
    }

    fn join(parts: &[&[u8]]) -> Vec<u8> {
        parts.iter().flat_map(|part| part.iter().copied()).collect()
    }

    #[test]
    fn an_idr_without_parameter_sets_gets_the_cached_ones_prepended() {
        let mut joiner = AnnexBJoin::new();
        let complete = join(&[&sps(), &pps(), &idr()]);
        let (out, keyframe) = joiner.process(&complete).expect("a valid AU");
        assert!(keyframe);
        // Already carrying SPS/PPS: byte-identical.
        assert_eq!(out, complete);

        // The same IDR alone now gets both parameter sets prepended, from
        // the cache the complete AU populated.
        let (out, keyframe) = joiner.process(&idr()).expect("an IDR AU");
        assert!(keyframe);
        assert_eq!(out, complete);
    }

    #[test]
    fn a_non_keyframe_passes_through_and_refreshes_the_cache() {
        let mut joiner = AnnexBJoin::new();
        let delta = join(&[&sps(), &pps(), &p_frame()]);
        let (out, keyframe) = joiner.process(&delta).expect("a valid AU");
        assert!(!keyframe);
        assert_eq!(out, delta);

        // New parameter sets arriving on a delta replace the cache, and the
        // next bare IDR carries the new ones.
        let delta2 = join(&[&sps_v2(), &pps(), &p_frame()]);
        let (out, _) = joiner.process(&delta2).expect("a valid AU");
        assert_eq!(out, delta2);
        let (out, keyframe) = joiner.process(&idr()).expect("an IDR AU");
        assert!(keyframe);
        assert_eq!(out, join(&[&sps_v2(), &pps(), &idr()]));
    }

    #[test]
    fn garbage_and_every_truncation_are_rejected_or_tolerated_without_panic() {
        let mut joiner = AnnexBJoin::new();
        assert!(joiner.process(&[]).is_none());
        assert!(joiner.process(&[0xde, 0xad, 0xbe, 0xef]).is_none());
        assert!(joiner.process(&[0, 0, 0]).is_none());
        assert!(joiner.process(&[0, 0, 1]).is_none());

        // Garbage before the first start code is trimmed to it.
        let complete = join(&[&sps(), &pps(), &idr()]);
        let mut prefixed = vec![0xaa, 0xbb];
        prefixed.extend_from_slice(&complete);
        let (out, keyframe) = AnnexBJoin::new()
            .process(&prefixed)
            .expect("leading garbage trims");
        assert!(keyframe);
        assert_eq!(out, complete);

        // Every prefix of a valid AU: the call must return (Some or None),
        // never panic, whatever length the wire truncated at.
        for len in 0..=complete.len() {
            let mut fresh = AnnexBJoin::new();
            let _ = fresh.process(&complete[..len]);
        }
    }

    #[test]
    fn i420_to_nv12_interleaves_chroma_exactly() {
        let frame = YuvFrame::from_planes(
            4,
            2,
            vec![0, 1, 2, 3, 4, 5, 6, 7],
            vec![10, 11],
            vec![20, 21],
        );
        let mut dst = vec![0xeeu8; 12];
        i420_to_nv12_into(&frame, &mut dst).expect("a 4x2 repack");
        assert_eq!(dst, vec![0, 1, 2, 3, 4, 5, 6, 7, 10, 20, 11, 21]);
    }

    #[test]
    fn i420_to_nv12_refuses_odd_geometry_short_planes_and_wrong_destination() {
        // Odd dimensions have no NV12 chroma grid.
        let odd = YuvFrame::from_planes(3, 2, vec![0; 6], vec![0; 2], vec![0; 2]);
        let mut dst = vec![0u8; 9];
        let err = i420_to_nv12_into(&odd, &mut dst).expect_err("odd width");
        assert!(matches!(err, EncodeError::Shape(_)), "{err}");

        // Planes that do not match the declared geometry.
        let short = YuvFrame::from_planes(4, 2, vec![0; 8], vec![0; 1], vec![0; 2]);
        let mut dst = vec![0u8; 12];
        let err = i420_to_nv12_into(&short, &mut dst).expect_err("short U plane");
        assert!(matches!(err, EncodeError::Shape(_)), "{err}");

        // A destination of any size but exactly w*h*3/2.
        let frame = picture(4, 2);
        let mut dst = vec![0u8; 11];
        let err = i420_to_nv12_into(&frame, &mut dst).expect_err("short destination");
        assert!(matches!(err, EncodeError::Shape(_)), "{err}");
    }

    /// An encoder that fails its first picture the way a dying hardware
    /// encoder does, to prove the runtime swap.
    struct FakeFailEncoder;

    impl VideoEncoder for FakeFailEncoder {
        fn encode(
            &mut self,
            _frame: &YuvFrame,
            _force_keyframe: bool,
        ) -> Result<Option<EncodedFrame>, EncodeError> {
            Err(EncodeError::Unavailable(
                "fake hardware failure".to_string(),
            ))
        }

        fn dimensions(&self) -> (u32, u32) {
            (64, 48)
        }
    }

    #[test]
    fn a_failing_hardware_encoder_falls_back_to_openh264_once() {
        let mut encoder = AutoH264Encoder::from_box(
            Box::new(FakeFailEncoder),
            CodecBackend::MfHardware,
            HwPolicy::Auto,
            64,
            48,
            30,
            200_000,
            Content::Camera,
        );
        assert_eq!(encoder.backend(), "mf-hw");
        assert_eq!(encoder.dimensions(), (64, 48));

        // The failing picture is re-encoded by the software fallback as a
        // keyframe, so the caller still gets a picture this frame.
        let out = encoder
            .encode(&picture(64, 48), false)
            .expect("fallback encode")
            .expect("the fallback produced a picture");
        assert!(!out.bytes.is_empty());
        assert_eq!(encoder.backend(), "openh264");
        assert_eq!(encoder.resolved_backend(), CodecBackend::OpenH264);
    }

    /// A decoder that fails the way a dying hardware decoder does.
    struct FakeFailDecoder;

    impl VideoDecoder for FakeFailDecoder {
        fn path(&self) -> DecodePath {
            DecodePath::Hardware
        }

        fn decode(&mut self, _access_unit: &[u8]) -> Result<Option<YuvFrame>, DecodeError> {
            Err(DecodeError::Bitstream("fake hardware failure".to_string()))
        }
    }

    #[test]
    fn a_failing_hardware_decoder_swaps_to_openh264_and_drops_one_unit() {
        let mut decoder = AutoH264Decoder::from_box(
            Box::new(FakeFailDecoder),
            CodecBackend::MfHardware,
            HwPolicy::Auto,
        );
        assert_eq!(decoder.path(), DecodePath::Hardware);

        // Strikes 1 and 2: the failed AU reports "no picture" (the caller's
        // PLI machinery asks for a keyframe) and the slot stays on hardware.
        for strike in 1..HW_FALLBACK_STRIKES {
            let out = decoder
                .decode(&[0, 0, 0, 1, 0x65])
                .expect("strike drops the unit, not an error");
            assert!(out.is_none());
            assert_eq!(
                decoder.resolved_backend(),
                CodecBackend::MfHardware,
                "strike {strike} swapped too early"
            );
        }
        // Strike 3: the slot swaps to OpenH264 and drops the failing unit.
        let out = decoder
            .decode(&[0, 0, 0, 1, 0x65])
            .expect("swap, not error");
        assert!(out.is_none());
        assert_eq!(decoder.path(), DecodePath::Software);
        assert_eq!(decoder.resolved_backend(), CodecBackend::OpenH264);
    }

    #[test]
    fn hw_fallback_needs_three_consecutive_failures_and_a_picture_resets_the_count() {
        assert_eq!(HW_FALLBACK_STRIKES, 3);
        let mut strikes = 0;
        strikes = next_hw_failure_strikes(strikes, true);
        assert_eq!(strikes, 1);
        strikes = next_hw_failure_strikes(strikes, true);
        assert_eq!(strikes, 2);
        assert!(
            strikes < HW_FALLBACK_STRIKES,
            "two failures must not swap yet"
        );
        // A produced picture resets the consecutive count to zero (the
        // variable must be assigned, or the next loop starts from 2).
        strikes = next_hw_failure_strikes(strikes, false);
        assert_eq!(strikes, 0);
        // Three consecutive failures reach the threshold and saturate there.
        for expected in 1..=HW_FALLBACK_STRIKES {
            strikes = next_hw_failure_strikes(strikes, true);
            assert_eq!(strikes, expected);
        }
        assert_eq!(next_hw_failure_strikes(strikes, true), HW_FALLBACK_STRIKES);
        assert_eq!(next_hw_failure_strikes(strikes, false), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn vaapi_probe_never_panics() {
        // Any availability answer is acceptable on the test host (WSL2 has
        // no libva at all); the contract is "returns a probe, never panics".
        let probe = vaapi_probe_result().expect("a probe result on Linux");
        let _ = (
            probe.available,
            probe.enc_slice,
            probe.vld,
            probe.profiles.len(),
        );
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn hardware_only_encoder_never_falls_back_at_runtime() {
        // The runtime gate twin of the Auto fallback test: under
        // HardwareOnly the MF failure propagates and the backend stays mf-hw.
        let mut encoder = AutoH264Encoder::from_box(
            Box::new(FakeFailEncoder),
            CodecBackend::MfHardware,
            HwPolicy::HardwareOnly,
            64,
            48,
            30,
            200_000,
            Content::Camera,
        );
        let err = encoder
            .encode(&picture(64, 48), false)
            .expect_err("hardware-only must propagate the failure");
        assert!(matches!(err, EncodeError::Unavailable(_)), "{err}");
        assert_eq!(encoder.backend(), "mf-hw");
    }

    #[test]
    fn hardware_only_decoder_never_falls_back_at_runtime() {
        let mut decoder = AutoH264Decoder::from_box(
            Box::new(FakeFailDecoder),
            CodecBackend::MfHardware,
            HwPolicy::HardwareOnly,
        );
        let err = decoder
            .decode(&[0, 0, 0, 1, 0x67])
            .expect_err("hardware-only must propagate the failure");
        assert!(matches!(err, DecodeError::Bitstream(_)), "{err}");
        assert_eq!(decoder.resolved_backend(), CodecBackend::MfHardware);
    }

    /// A hardware decoder that blocks until the test releases its gate, the
    /// way a wedged MF transform blocks inside `ProcessOutput`.
    struct BlockingDecoder {
        gate: Arc<(Mutex<bool>, Condvar)>,
    }

    impl VideoDecoder for BlockingDecoder {
        fn path(&self) -> DecodePath {
            DecodePath::Hardware
        }

        fn decode(&mut self, _access_unit: &[u8]) -> Result<Option<YuvFrame>, DecodeError> {
            let (lock, released) = &*self.gate;
            let mut open = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !*open {
                open = released.wait(open).unwrap_or_else(|e| e.into_inner());
            }
            Ok(None)
        }
    }

    impl MfWorkerDecoder for BlockingDecoder {
        fn decode_for_worker(&mut self, access_unit: &[u8]) -> MfDecodeReply {
            Ok(self.decode(access_unit)?.map(|frame| (frame, 0)))
        }
    }

    #[test]
    fn a_blocking_mf_decode_worker_times_out_and_falls_back_to_openh264() {
        let mut encoder = OpenH264Encoder::new(64, 36, 30, 200_000).expect("encoder");
        let au = encoder
            .encode(&picture(64, 36), true)
            .expect("encode")
            .expect("a picture")
            .bytes;
        let au2 = encoder
            .encode(&picture(64, 36), true)
            .expect("encode")
            .expect("a picture")
            .bytes;

        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_gate = Arc::clone(&gate);
        let (mf_tx, mf_name) = spawn_mf_decode_worker_with(move || {
            Ok::<(BlockingDecoder, Option<String>), DecodeError>((
                BlockingDecoder { gate: worker_gate },
                None,
            ))
        })
        .expect("decode worker");
        assert_eq!(mf_name, None);
        let mut decoder = AutoH264Decoder {
            inner: Box::new(OpenH264Decoder::new().expect("openh264 fallback")),
            backend: CodecBackend::MfHardware,
            policy: HwPolicy::Auto,
            warned: false,
            mf_tx: Some(mf_tx),
            mf_dead: false,
            mft_name: None,
            hw_strikes: 0,
            last_convert_us: None,
        };
        assert_eq!(decoder.path(), DecodePath::Hardware);

        // Each timed-out call drops its unit and takes one strike; the slot
        // stays on hardware for the first two and swaps to OpenH264 on the
        // third consecutive timeout.
        for strike in 1..HW_FALLBACK_STRIKES {
            let started = std::time::Instant::now();
            let out = decoder
                .decode(&au)
                .expect("timeout drops the unit, not an error");
            let elapsed = started.elapsed();
            assert!(out.is_none(), "the timed-out AU reports no picture");
            assert!(
                elapsed < Duration::from_secs(1),
                "decode blocked for {elapsed:?}"
            );
            assert_eq!(
                decoder.resolved_backend(),
                CodecBackend::MfHardware,
                "strike {strike} swapped too early"
            );
        }
        let started = std::time::Instant::now();
        let out = decoder
            .decode(&au)
            .expect("third timeout swaps to OpenH264, not an error");
        let elapsed = started.elapsed();
        assert!(out.is_none(), "the timed-out AU reports no picture");
        assert!(
            elapsed < Duration::from_secs(1),
            "decode blocked for {elapsed:?}"
        );
        assert_eq!(decoder.resolved_backend(), CodecBackend::OpenH264);
        assert_eq!(decoder.path(), DecodePath::Software);

        let frame = decoder
            .decode(&au2)
            .expect("openh264 decode")
            .expect("a picture via OpenH264");
        assert_eq!((frame.width, frame.height), (64, 36));

        // Release the gate, then drop the slot so the worker's request
        // channel closes and the thread can exit.
        {
            let (lock, released) = &*gate;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            released.notify_all();
        }
        drop(decoder);
    }

    #[test]
    fn hw_decode_off_selects_openh264_regardless_of_video_policy() {
        // FnF-6 policy gap: with OPENROOM_HW_DECODE off, the decoder slot is
        // OpenH264 even under a hardware-forced OPENROOM_HW_VIDEO policy (the
        // video policy governs fallback behaviour, never decode opt-in).
        let decoder = AutoH264Decoder::new_with_policy(false).expect("openh264 decoder slot");
        assert_eq!(decoder.resolved_backend(), CodecBackend::OpenH264);
        assert_eq!(decoder.selected_mft_name(), None);
        assert_eq!(decoder.path(), DecodePath::Software);
    }

    #[test]
    fn selected_mft_name_is_none_for_non_mf_inners() {
        // A fake MF-backend encoder and a real OpenH264 decoder carry no MF
        // friendly name to report.
        let encoder = AutoH264Encoder::from_box(
            Box::new(FakeFailEncoder),
            CodecBackend::MfHardware,
            HwPolicy::Auto,
            64,
            48,
            30,
            200_000,
            Content::Camera,
        );
        assert_eq!(encoder.selected_mft_name(), None);
        let decoder = AutoH264Decoder::new_with_policy(false).expect("openh264 decoder slot");
        assert_eq!(decoder.selected_mft_name(), None);
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn vaapi_probe_result_is_none_off_linux() {
        assert!(vaapi_probe_result().is_none());
    }

    #[test]
    fn decode_mf_is_gated_by_both_the_optin_and_the_video_policy() {
        // FnF-7: OPENROOM_HW_VIDEO=0 (SoftwareOnly) beats OPENROOM_HW_DECODE=1.
        assert!(!decode_mf_allowed(true, HwPolicy::SoftwareOnly));
        assert!(!decode_mf_allowed(false, HwPolicy::SoftwareOnly));
        // Under Auto/HardwareOnly decode stays the opt-in it always was.
        assert!(decode_mf_allowed(true, HwPolicy::Auto));
        assert!(!decode_mf_allowed(false, HwPolicy::Auto));
        assert!(decode_mf_allowed(true, HwPolicy::HardwareOnly));
        assert!(!decode_mf_allowed(false, HwPolicy::HardwareOnly));
    }

    #[test]
    fn software_only_overrides_the_decode_optin_without_probing_mf() {
        // The decode opt-in is set, but the video policy is software-only: the
        // slot resolves to OpenH264 and the MF worker is never spawned (the
        // `if allowed` gate in `new_with_hw_policy` is false). Deterministic on
        // both OSes, because nothing platform-specific is ever reached.
        let decoder = AutoH264Decoder::new_with_hw_policy(true, HwPolicy::SoftwareOnly)
            .expect("openh264 decoder slot");
        assert_eq!(decoder.resolved_backend(), CodecBackend::OpenH264);
        assert_eq!(decoder.selected_mft_name(), None);
        assert_eq!(decoder.path(), DecodePath::Software);
    }

    #[test]
    fn software_only_screen_encoder_resolves_to_openh264() {
        // The encoder side already short-circuits on SoftwareOnly in
        // `select_backend`; this pins the observable backend so the whole
        // OPENROOM_HW_VIDEO=0 matrix (encode + decode) is covered.
        let encoder = AutoH264Encoder::screen_encoder_with_policy(
            HwPolicy::SoftwareOnly,
            320,
            180,
            30,
            200_000,
        )
        .expect("openh264 screen encoder");
        assert_eq!(encoder.resolved_backend(), CodecBackend::OpenH264);
        assert_eq!(encoder.selected_mft_name(), None);
    }
}
