//! The SPA audio pods the Linux system-audio backend negotiates with, and the
//! decode path from captured PCM to the mono 48 kHz the mixer wants.
//!
//! PipeWire moves a stream's format through SPA "pods": length-typed binary
//! blobs defined in `spa/pod/pod.h`. A capture asks for raw audio with a
//! `SPA_PARAM_EnumFormat` object and reads the server's answer out of a
//! `SPA_PARAM_Format` object — the audio twin of the video handshake in
//! `camera_pipewire.rs`.
//!
//! Everything here is **pure**: it builds and parses pods as bytes and decodes
//! PCM with plain arithmetic. There is no OS call and no `#[cfg]`, so it is
//! compiled and tested on every host, including one with no PipeWire at all; the
//! pod round trips and the decoder's bounds are what catch a layout mistake
//! without a daemon to talk to.
//!
//! The constant values are the ones PipeWire 0.3.85 publishes
//! (`spa/include/spa/{utils/type.h,pod/pod.h,param/format.h,param/audio/raw.h}`)
//! and keep their C spelling so each line can be diffed against its header.

use std::collections::VecDeque;

use crate::loopback::{SampleKind, downmix_to_mono, pcm16_to_f32};
use crate::resample::Resampler;

// -- SPA constants (spa/utils/type.h, spa/pod/pod.h, spa/param/format.h,
//    spa/param/audio/raw.h) ---------------------------------------------------
//
// The constants keep their published C spelling, mixed case and all, so each
// line can be diffed against its header; the allow is scoped to this block.
#[allow(non_upper_case_globals)]
mod abi {
    pub const SPA_TYPE_Id: u32 = 3;
    pub const SPA_TYPE_Int: u32 = 4;
    pub const SPA_TYPE_Object: u32 = 15;
    pub const SPA_TYPE_Choice: u32 = 19;

    pub const SPA_TYPE_OBJECT_Format: u32 = 0x0004_0003;

    pub const SPA_PARAM_EnumFormat: u32 = 3;

    pub const SPA_FORMAT_mediaType: u32 = 1;
    pub const SPA_FORMAT_mediaSubtype: u32 = 2;
    // The audio format keys are the 0x0001_00xx block; the video keys the
    // camera backend uses (0x0002_00xx) are a different block entirely.
    pub const SPA_FORMAT_AUDIO_format: u32 = 0x0001_0001;
    pub const SPA_FORMAT_AUDIO_rate: u32 = 0x0001_0003;
    pub const SPA_FORMAT_AUDIO_channels: u32 = 0x0001_0004;

    pub const SPA_MEDIA_TYPE_audio: u32 = 1;
    pub const SPA_MEDIA_SUBTYPE_raw: u32 = 1;

    // spa/param/audio/raw.h: the interleaved formats start at 0x100.
    pub const SPA_AUDIO_FORMAT_S16_LE: u32 = 0x0000_0103;
    pub const SPA_AUDIO_FORMAT_F32_LE: u32 = 0x0000_011b;

    pub const SPA_CHOICE_Enum: u32 = 3;

    /// The video media type, used only by the tests that prove a video object
    /// is refused; it is not part of the audio path.
    #[cfg(test)]
    pub const SPA_MEDIA_TYPE_video: u32 = 2;
}
use abi::*;

/// `SPA_PARAM_Format` (`spa/param/param.h`): the parameter id a negotiated
/// format arrives under. It is public so the Linux backend — which compares the
/// stream callback's id against it — can name it, while the pod builders above
/// stay private.
#[allow(non_upper_case_globals)]
pub const SPA_PARAM_Format: u32 = 4;

/// The audio format the server fixed on: the sample shape the capture ring can
/// be fed, at a rate and channel count [`AudioDecoder`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFormat {
    pub kind: SampleKind,
    pub rate: u32,
    pub channels: u32,
}

// -- building and reading pods ------------------------------------------------
//
// A `SPA_PARAM_EnumFormat`/`SPA_PARAM_Format` parameter is a `spa_pod_object`:
// a two-word header, the object's type and id, then a series of properties. Each
// property is a key, some flags, and a `spa_pod` value whose own body follows
// its header. The builders emit those bytes directly; the layout is pinned by
// the tests at the bottom of the file.

/// A pod header (`size` is the body length, excluding this header) plus its body.
fn pod(type_: u32, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&type_.to_le_bytes());
    out.extend_from_slice(body);
    out
}

/// An `Id` value pod: `spa_pod { 4, SPA_TYPE_Id }` then a `u32`.
fn id_pod(value: u32) -> Vec<u8> {
    pod(SPA_TYPE_Id, &value.to_le_bytes())
}

/// An `Int` value pod: `spa_pod { 4, SPA_TYPE_Int }` then a `u32`.
fn int_pod(value: u32) -> Vec<u8> {
    pod(SPA_TYPE_Int, &value.to_le_bytes())
}

/// A `Choice` value pod.
///
/// The body is the choice type and flags, then a child pod header
/// (`child_size`, `child_type`), then the values: the first is the
/// current/default and the rest are the alternatives. `child_size` is the size
/// of one value's body. That is the field order of `struct spa_pod_choice_body`
/// in `spa/pod/pod.h` (`type`, `flags`, `child`) — a server reads the choice
/// type at body offset 0, not the child header.
fn choice_pod(choice_type: u32, value_type: u32, value_body: Vec<u8>, rest: &[Vec<u8>]) -> Vec<u8> {
    let value_size = value_body.len() as u32;
    let mut body = Vec::new();
    body.extend_from_slice(&choice_type.to_le_bytes());
    body.extend_from_slice(&0u32.to_le_bytes()); // choice flags
    // The child pod describes the value type and one value's body size.
    body.extend_from_slice(&value_size.to_le_bytes());
    body.extend_from_slice(&value_type.to_le_bytes());
    body.extend_from_slice(&value_body);
    for value in rest {
        body.extend_from_slice(value);
    }
    pod(SPA_TYPE_Choice, &body)
}

/// A property record: key, flags (always 0 here), then the value pod, padded to
/// the 8-byte boundary the SPA iterator steps by.
///
/// `spa_pod_prop_next` advances `SPA_ROUND_UP_N(SPA_POD_PROP_SIZE, 8)`
/// (`spa/pod/iter.h`), where `SPA_POD_PROP_SIZE` is this 8-byte key/flags prefix
/// plus the value pod's 8-byte header and its body - so a 4-byte `Id` value makes
/// the record 20 bytes and it must be padded to 24, or the next property starts
/// unaligned and every key after the first is read from the wrong offset.
fn prop(key: u32, value: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + value.len());
    out.extend_from_slice(&key.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&value);
    while !out.len().is_multiple_of(8) {
        out.push(0);
    }
    out
}

/// The `SPA_PARAM_EnumFormat` object pod asking for raw audio:
/// `mediaType=audio`, `mediaSubtype=raw`,
/// `AUDIO_format=Choice(Enum,[F32_LE,S16_LE])`, `AUDIO_rate=48000`,
/// `AUDIO_channels=Choice(Enum,[2,1])`.
///
/// `F32_LE` is requested first (no integer conversion) and `S16_LE` second (the
/// value `pcm16_to_f32` scales); stereo is requested first and mono second, the
/// two channel counts [`downmix_to_mono`] and the ring understand. The caller
/// keeps the returned bytes alive while the stream is connected.
pub fn enum_format_pod() -> Vec<u8> {
    let format = choice_pod(
        SPA_CHOICE_Enum,
        SPA_TYPE_Id,
        SPA_AUDIO_FORMAT_F32_LE.to_le_bytes().to_vec(),
        &[SPA_AUDIO_FORMAT_S16_LE.to_le_bytes().to_vec()],
    );
    let channels = choice_pod(
        SPA_CHOICE_Enum,
        SPA_TYPE_Int,
        2u32.to_le_bytes().to_vec(),
        &[1u32.to_le_bytes().to_vec()],
    );

    let mut body = Vec::new();
    body.extend_from_slice(&SPA_TYPE_OBJECT_Format.to_le_bytes());
    body.extend_from_slice(&SPA_PARAM_EnumFormat.to_le_bytes());
    body.extend_from_slice(&prop(SPA_FORMAT_mediaType, id_pod(SPA_MEDIA_TYPE_audio)));
    body.extend_from_slice(&prop(
        SPA_FORMAT_mediaSubtype,
        id_pod(SPA_MEDIA_SUBTYPE_raw),
    ));
    body.extend_from_slice(&prop(SPA_FORMAT_AUDIO_format, format));
    body.extend_from_slice(&prop(SPA_FORMAT_AUDIO_rate, int_pod(48_000)));
    body.extend_from_slice(&prop(SPA_FORMAT_AUDIO_channels, channels));
    pod(SPA_TYPE_Object, &body)
}

fn u32_at(bytes: &[u8], off: usize) -> Option<u32> {
    bytes
        .get(off..off + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Read an `Id` value, unwrapping a `Choice` of ids to its current value.
#[allow(non_upper_case_globals)] // the match arms are the C-spelled SPA_TYPE_* constants
fn value_id(bytes: &[u8]) -> Option<u32> {
    let type_ = u32_at(bytes, 4)?;
    let body = 8;
    match type_ {
        SPA_TYPE_Id => u32_at(bytes, body),
        SPA_TYPE_Choice => {
            // spa_pod_choice_body: type, flags, child.size, child.type, values.
            if u32_at(bytes, body + 12)? == SPA_TYPE_Id {
                u32_at(bytes, body + 16)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Read an `Int` value, unwrapping a `Choice` of ints to its current value.
#[allow(non_upper_case_globals)] // the match arms are the C-spelled SPA_TYPE_* constants
fn value_int(bytes: &[u8]) -> Option<u32> {
    let type_ = u32_at(bytes, 4)?;
    let body = 8;
    match type_ {
        SPA_TYPE_Int => u32_at(bytes, body),
        SPA_TYPE_Choice => {
            // spa_pod_choice_body: type, flags, child.size, child.type, values.
            if u32_at(bytes, body + 12)? == SPA_TYPE_Int {
                u32_at(bytes, body + 16)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Map a `spa_audio_format` id to the [`SampleKind`] the decode path reads.
#[allow(non_upper_case_globals)] // the match arms are the C-spelled SPA_AUDIO_FORMAT_* constants
fn audio_kind(format: u32) -> Option<SampleKind> {
    match format {
        SPA_AUDIO_FORMAT_F32_LE => Some(SampleKind::F32),
        SPA_AUDIO_FORMAT_S16_LE => Some(SampleKind::I16),
        _ => None,
    }
}

/// Parse an audio format object into its [`AudioFormat`], or `None` for a
/// non-audio object or a format / rate / channel count the decode path does not
/// read. Both the `SPA_PARAM_Format` the server answers with (id 4) and the
/// `SPA_PARAM_EnumFormat` request this module builds (id 3) are accepted, so the
/// builder's own output can be round-tripped through the parser.
///
/// Walks the property list by each property's own 8-byte-aligned size, so an unknown property
/// (`flags`, `position`, …) is skipped rather than misread. The two rates the
/// ring speaks (44100, 48000) and the two channel counts it downmixes (1, 2) are
/// the only ones accepted; anything else is `None`, not a guess. A `Choice`
/// value (the server may echo the request's enumeration) is read at its current
/// value, the first entry.
#[allow(non_upper_case_globals)] // the match arms are the C-spelled SPA_* constants
pub fn parse_format(bytes: &[u8]) -> Option<AudioFormat> {
    if u32_at(bytes, 4)? != SPA_TYPE_Object
        || u32_at(bytes, 8)? != SPA_TYPE_OBJECT_Format
        || !matches!(u32_at(bytes, 12)?, SPA_PARAM_EnumFormat | SPA_PARAM_Format)
    {
        return None;
    }
    let total = 8usize.checked_add(u32_at(bytes, 0)? as usize)?;
    if bytes.len() < total {
        return None;
    }
    let mut off = 16; // pod header + object type/id
    let (mut media, mut kind, mut rate, mut channels) = (None, None, None, None);
    while off + 16 <= total {
        let key = u32_at(bytes, off)?;
        let value = &bytes[off + 8..];
        let value_size = u32_at(bytes, off + 8)? as usize;
        match key {
            SPA_FORMAT_mediaType => media = value_id(value),
            SPA_FORMAT_AUDIO_format => kind = value_id(value).and_then(audio_kind),
            SPA_FORMAT_AUDIO_rate => rate = value_int(value),
            SPA_FORMAT_AUDIO_channels => channels = value_int(value),
            _ => {}
        }
        // `spa_pod_prop_next` steps `SPA_ROUND_UP_N(16 + value.size, 8)`
        // (spa/pod/iter.h): an unaligned `Id` value makes the record 20 bytes
        // and the next key would otherwise land mid-property.
        off = off
            .checked_add(16)?
            .checked_add(value_size)?
            .next_multiple_of(8);
    }
    if media? != SPA_MEDIA_TYPE_audio {
        return None;
    }
    let kind = kind?;
    let rate = rate?;
    let channels = channels?;
    if !matches!(rate, 44_100 | 48_000) || !matches!(channels, 1 | 2) {
        return None;
    }
    Some(AudioFormat {
        kind,
        rate,
        channels,
    })
}

// -- decoding captured PCM ----------------------------------------------------

/// Replace a non-finite sample with `0.0`, then clamp a finite one into
/// `[-1.0, 1.0]`. `clamp` propagates `NaN`, so the finite test comes first; the
/// result is always a value the mixer can add.
fn sanitize(x: f32) -> f32 {
    if x.is_finite() {
        x.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// Decode one interleaved little-endian PCM chunk, appending one `f32` per
/// complete sample to `out`.
///
/// `bytes` may be unaligned and its length may be a non-multiple of the sample
/// size: the samples are copied out with `from_le_bytes` and the trailing
/// partial sample is ignored, never read past. A non-finite `F32` sample becomes
/// `0.0`, and every sample is clamped to `[-1.0, 1.0]`, so nothing non-finite
/// and nothing out of range reaches the caller.
pub fn decode(kind: SampleKind, bytes: &[u8], out: &mut Vec<f32>) {
    match kind {
        SampleKind::F32 => {
            let (chunks, _tail) = bytes.as_chunks::<4>();
            for chunk in chunks {
                out.push(sanitize(f32::from_le_bytes(*chunk)));
            }
        }
        SampleKind::I16 => {
            let (chunks, _tail) = bytes.as_chunks::<2>();
            for chunk in chunks {
                out.push(sanitize(pcm16_to_f32(i16::from_le_bytes(*chunk))));
            }
        }
    }
}

/// A streaming decoder: a run of captured chunks at one [`AudioFormat`] becomes
/// 48 kHz mono `f32`, reusing its buffers so a real-time caller stops allocating
/// after the warm-up.
///
/// The capture ring speaks mono 48 kHz, so the pipeline is decode → downmix →
/// resample. The resampler carries its phase across chunks, so a stream at
/// 44.1 kHz stays a continuous signal rather than a series of clicks; at 48 kHz
/// the ratio is 1.0 and the stage is a passthrough.
pub struct AudioDecoder {
    format: Option<AudioFormat>,
    /// One chunk's interleaved samples, reused per [`AudioDecoder::pump`].
    interleaved: Vec<f32>,
    /// The chunk downmixed to mono, reused per pump.
    mono: Vec<f32>,
    /// The server's rate to 48 kHz, carrying phase across chunks.
    resampler: Resampler,
    /// The resampled output frames, drained into the caller's buffer.
    queue: VecDeque<f32>,
}

impl AudioDecoder {
    /// A decoder with no format yet: it produces nothing until
    /// [`AudioDecoder::set_format`] records the negotiated one.
    pub fn new() -> Self {
        Self {
            format: None,
            interleaved: Vec::new(),
            mono: Vec::new(),
            resampler: Resampler::new(1),
            queue: VecDeque::new(),
        }
    }

    /// Record the negotiated format and reset the resampler for its rate. Called
    /// when the server answers `SPA_PARAM_Format`.
    pub fn set_format(&mut self, format: AudioFormat) {
        self.format = Some(format);
        self.resampler = Resampler::new(1);
        self.queue.clear();
    }

    /// Decode one captured chunk and drain the resulting 48 kHz mono samples
    /// into `out`, which is cleared first.
    ///
    /// With no format recorded it clears `out` and produces nothing, so a
    /// `process` that runs before `param_changed` is silence rather than a
    /// panic.
    pub fn pump(&mut self, bytes: &[u8], out: &mut Vec<f32>) {
        out.clear();
        let Some(format) = self.format else {
            return;
        };
        self.interleaved.clear();
        self.mono.clear();
        decode(format.kind, bytes, &mut self.interleaved);
        downmix_to_mono(&self.interleaved, format.channels as usize, &mut self.mono);
        let ratio = format.rate as f64 / 48_000.0;
        self.resampler.push(&self.mono, ratio, 1, &mut self.queue);
        out.extend(self.queue.drain(..));
    }
}

impl Default for AudioDecoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A *configured* `SPA_PARAM_Format` audio pod (id `SPA_PARAM_Format`), the
    /// shape the server answers with, built by hand so the parser is tested
    /// against bytes the builder did not produce.
    fn format_pod(kind: u32, rate: u32, channels: u32) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&SPA_TYPE_OBJECT_Format.to_le_bytes());
        body.extend_from_slice(&SPA_PARAM_Format.to_le_bytes());
        body.extend_from_slice(&prop(SPA_FORMAT_mediaType, id_pod(SPA_MEDIA_TYPE_audio)));
        body.extend_from_slice(&prop(
            SPA_FORMAT_mediaSubtype,
            id_pod(SPA_MEDIA_SUBTYPE_raw),
        ));
        body.extend_from_slice(&prop(SPA_FORMAT_AUDIO_format, id_pod(kind)));
        body.extend_from_slice(&prop(SPA_FORMAT_AUDIO_rate, int_pod(rate)));
        body.extend_from_slice(&prop(SPA_FORMAT_AUDIO_channels, int_pod(channels)));
        pod(SPA_TYPE_Object, &body)
    }

    /// A `SPA_PARAM_Format` object that declares itself video: the parser must
    /// refuse it rather than read audio keys out of a picture's format.
    fn video_format_pod() -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&SPA_TYPE_OBJECT_Format.to_le_bytes());
        body.extend_from_slice(&SPA_PARAM_Format.to_le_bytes());
        body.extend_from_slice(&prop(SPA_FORMAT_mediaType, id_pod(SPA_MEDIA_TYPE_video)));
        body.extend_from_slice(&prop(
            SPA_FORMAT_mediaSubtype,
            id_pod(SPA_MEDIA_SUBTYPE_raw),
        ));
        body.extend_from_slice(&prop(
            SPA_FORMAT_AUDIO_format,
            id_pod(SPA_AUDIO_FORMAT_F32_LE),
        ));
        body.extend_from_slice(&prop(SPA_FORMAT_AUDIO_rate, int_pod(48_000)));
        body.extend_from_slice(&prop(SPA_FORMAT_AUDIO_channels, int_pod(2)));
        pod(SPA_TYPE_Object, &body)
    }

    /// The request pod declares audio raw first, then its format, rate and
    /// channel choices, so a server can read it without guessing.
    #[test]
    fn enum_format_pod_declares_audio_raw_first() {
        let pod = enum_format_pod();
        assert_eq!(u32_at(&pod, 4), Some(SPA_TYPE_Object));
        assert_eq!(u32_at(&pod, 8), Some(SPA_TYPE_OBJECT_Format));
        assert_eq!(u32_at(&pod, 12), Some(SPA_PARAM_EnumFormat));
        // First property: SPA_FORMAT_mediaType, flags 0, then an Id pod for audio.
        assert_eq!(u32_at(&pod, 16), Some(SPA_FORMAT_mediaType));
        assert_eq!(u32_at(&pod, 20), Some(0));
        assert_eq!(value_id(&pod[24..]), Some(SPA_MEDIA_TYPE_audio));
    }

    /// The request pod round-trips through the parser at its default choice:
    /// `F32_LE`, stereo, 48 kHz.
    #[test]
    fn enum_format_pod_round_trips_to_its_default_choice() {
        let pod = enum_format_pod();
        assert_eq!(
            parse_format(&pod),
            Some(AudioFormat {
                kind: SampleKind::F32,
                rate: 48_000,
                channels: 2,
            })
        );
    }

    /// A real server-answer `SPA_PARAM_Format` (object id 4) for raw `F32_LE`
    /// stereo at 48 kHz: the property layout a `spa_pod_builder` probe produced
    /// against the PipeWire 0.3.85 headers, under the id a server answers with.
    /// Its properties sit at byte offsets 16, 40, 64, 88 and 112 - each padded
    /// to an 8-byte boundary - so a walk that does not round a property up to 8
    /// reads the second key mid-record. Hard-coded rather than built by the
    /// file's own helpers, so a builder/parser pair that agrees only with itself
    /// cannot pass it.
    #[rustfmt::skip]
    const REAL_SERVER_FORMAT: [u8; 136] = [
        0x80, 0x00, 0x00, 0x00, 0x0f, 0x00, 0x00, 0x00,
        0x03, 0x00, 0x04, 0x00, 0x04, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x04, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x04, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x04, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
        0x1b, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x04, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
        0x80, 0xbb, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x04, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
        0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];

    #[test]
    fn parse_format_reads_a_real_server_pod() {
        assert_eq!(
            parse_format(&REAL_SERVER_FORMAT),
            Some(AudioFormat {
                kind: SampleKind::F32,
                rate: 48_000,
                channels: 2,
            })
        );
    }

    /// Empty, short and every truncated prefix of a valid pod are refused
    /// without a panic; only the whole pod parses.
    #[test]
    fn parse_format_rejects_short_and_truncated_input() {
        assert_eq!(parse_format(&[]), None);
        assert_eq!(parse_format(&[0, 1, 2]), None);
        let full = format_pod(SPA_AUDIO_FORMAT_F32_LE, 48_000, 2);
        for len in 0..full.len() {
            assert_eq!(parse_format(&full[..len]), None, "prefix length {len}");
        }
        assert!(parse_format(&full).is_some(), "the whole pod parses");
    }

    /// A format object that says it is video is refused.
    #[test]
    fn parse_format_rejects_a_non_audio_object() {
        assert_eq!(parse_format(&video_format_pod()), None);
    }

    /// Hand-built configured pods read back as the formats they declare.
    #[test]
    fn parse_format_reads_the_configured_formats() {
        assert_eq!(
            parse_format(&format_pod(SPA_AUDIO_FORMAT_F32_LE, 48_000, 2)),
            Some(AudioFormat {
                kind: SampleKind::F32,
                rate: 48_000,
                channels: 2,
            })
        );
        assert_eq!(
            parse_format(&format_pod(SPA_AUDIO_FORMAT_S16_LE, 44_100, 1)),
            Some(AudioFormat {
                kind: SampleKind::I16,
                rate: 44_100,
                channels: 1,
            })
        );
        assert_eq!(
            parse_format(&format_pod(SPA_AUDIO_FORMAT_S16_LE, 48_000, 2)),
            Some(AudioFormat {
                kind: SampleKind::I16,
                rate: 48_000,
                channels: 2,
            })
        );
    }

    /// A rate, channel count or sample format the decode path does not read is
    /// refused, not approximated.
    #[test]
    fn parse_format_rejects_unsupported_formats() {
        assert_eq!(
            parse_format(&format_pod(SPA_AUDIO_FORMAT_S16_LE, 96_000, 2)),
            None
        );
        assert_eq!(
            parse_format(&format_pod(SPA_AUDIO_FORMAT_S16_LE, 48_000, 3)),
            None
        );
        assert_eq!(parse_format(&format_pod(0xdead, 48_000, 2)), None);
    }

    /// A non-finite `F32` sample becomes `0.0`, a too-large one is clamped, and a
    /// trailing partial sample is ignored.
    #[test]
    fn decode_f32_sanitizes_and_ignores_the_tail() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&f32::NAN.to_le_bytes());
        bytes.extend_from_slice(&f32::INFINITY.to_le_bytes());
        bytes.extend_from_slice(&2.0f32.to_le_bytes());
        let mut out = Vec::new();
        decode(SampleKind::F32, &bytes, &mut out);
        assert_eq!(out, vec![0.0, 0.0, 1.0]);

        // Six bytes is one whole f32 sample plus a two-byte tail: one sample out.
        let mut tail = Vec::new();
        decode(SampleKind::F32, &bytes[..6], &mut tail);
        assert_eq!(tail, vec![0.0]);

        // A negative overflow clamps to the other rail.
        let mut negative = Vec::new();
        decode(SampleKind::F32, &(-3.0f32).to_le_bytes(), &mut negative);
        assert_eq!(negative, vec![-1.0]);
    }

    /// `i16` samples scale to `value/32768`; an odd byte length leaves a
    /// one-byte tail that is ignored.
    #[test]
    fn decode_i16_scales_and_ignores_odd_lengths() {
        let mut bytes = Vec::new();
        for sample in [0i16, 16_384, i16::MIN] {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let mut out = Vec::new();
        decode(SampleKind::I16, &bytes, &mut out);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0], 0.0);
        assert!((out[1] - 0.5).abs() < 1e-6, "{}", out[1]);
        assert_eq!(out[2], -1.0);

        let mut odd = Vec::new();
        decode(SampleKind::I16, &[1, 2, 3], &mut odd);
        assert_eq!(odd.len(), 1);
    }

    /// A stereo `i16` chunk at 48 kHz becomes mono 48 kHz output in `[-1, 1]`.
    #[test]
    fn decoder_downmixes_stereo_into_range() {
        let mut decoder = AudioDecoder::new();
        decoder.set_format(AudioFormat {
            kind: SampleKind::I16,
            rate: 48_000,
            channels: 2,
        });
        let mut bytes = Vec::new();
        for _ in 0..64 {
            bytes.extend_from_slice(&2_000i16.to_le_bytes());
            bytes.extend_from_slice(&(-1_000i16).to_le_bytes());
        }
        let mut out = Vec::new();
        decoder.pump(&bytes, &mut out);
        assert!(!out.is_empty());
        for &sample in &out {
            assert!(
                sample.is_finite() && (-1.0..=1.0).contains(&sample),
                "{sample}"
            );
        }
    }

    /// A run of 44.1 kHz mono chunks comes out finite and about `1.088x` longer,
    /// with no panic.
    #[test]
    fn decoder_resamples_44k_to_48k_finite() {
        let mut decoder = AudioDecoder::new();
        decoder.set_format(AudioFormat {
            kind: SampleKind::F32,
            rate: 44_100,
            channels: 1,
        });
        let (mut input_total, mut output_total) = (0usize, 0usize);
        let mut out = Vec::new();
        for i in 0..200usize {
            let value = (i as f32 * 0.05).sin() * 0.5;
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&value.to_le_bytes());
            bytes.extend_from_slice(&value.to_le_bytes());
            input_total += 2;
            decoder.pump(&bytes, &mut out);
            assert!(out.iter().all(|sample| sample.is_finite()));
            output_total += out.len();
        }
        let ratio = output_total as f64 / input_total as f64;
        assert!((ratio - 1.0884).abs() < 0.05, "ratio {ratio}");
    }

    /// Before a format is recorded the decoder clears its output and produces
    /// nothing, rather than a panic or stale audio.
    #[test]
    fn decoder_without_a_format_produces_nothing() {
        let mut decoder = AudioDecoder::new();
        let mut out = vec![1.0f32, 2.0];
        decoder.pump(&[0u8; 8], &mut out);
        assert!(out.is_empty());
    }
}
