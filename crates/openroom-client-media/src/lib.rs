//! openroom-client-media: the desktop client's media half.
//!
//! Layer position: `openroom-client-core <- openroom-client-media <- openroom-desktop`
//! (ADR-0023). This crate is where the platform stops being invisible: a
//! camera, a speaker, a decoder. None of that exists on every machine, and none
//! of it is testable in CI, so the rule is that the *shapes* live here and the
//! *devices* live behind them:
//!
//! - [`frame::YuvFrame`] — the format a decoder actually produces (I420, 4:2:0),
//!   not the format a renderer would like. Converting is a decision, and a
//!   decision that costs CPU has to be visible at the call site.
//! - [`synthetic::SyntheticSource`] — a [`capture::Capture`] that needs no
//!   device: animated frames at a requested size and rate, deterministic given
//!   a time. It is what the 25-tile grid is fed in M1, so the renderer's budget
//!   is measured before a codec exists to confuse it.
//! - [`capture`], [`playback`] — the traits a per-OS adapter implements. They
//!   are small on purpose; an adapter that needs more is telling us the
//!   abstraction is wrong.
//! - [`session`] — the receive path (M2): this client as a str0m subscriber
//!   against the SFU. Real ICE/DTLS/SRTP over a real socket; encoded access
//!   units out, one per [`session::Media`].
//! - [`decode`] — H.264 access unit to [`frame::YuvFrame`], behind a
//!   [`decode::VideoDecoder`] trait that reports whether the work was software
//!   or hardware. One decoder per stream, because H.264 state is per stream.
//! - [`audio`] — Opus packet to [`audio::Pcm`], behind an [`audio::AudioDecoder`]
//!   that reports the same software/hardware split. Pure Rust ([`opus_pure`]),
//!   with no system library to find.
//! - [`mixer`] — many decoded streams to the one buffer a speaker can play.
//!   This is the product's audio policy: sum rather than choose, silence rather
//!   than stall, bounded latency, and a rail counted rather than exceeded. It
//!   needs no device, which is why it is the half of "audio out" that is tested
//!   here ([`playback::NullDevice`] is the other half's placeholder).
//! - [`jitter`] — the network between "a packet arrived" and "the speaker heard
//!   it": an adaptive jitter buffer, clock-drift compensation on the same
//!   phase-carrying resampler the mixer uses, and the RTCP lip-sync skew. Value
//!   in, value out, so a three-hour run is exercised on a virtual clock.
//! - [`loopback`] — "share system audio": the OS speaker output summed back
//!   into the mic frame so a share carries a video's sound. The ring, the mixer
//!   and the downmix are pure and tested anywhere; the device (WASAPI process
//!   loopback) is `loopback_win`, behind `audio-device` on Windows.
//! - [`report`] — what was decoded, split by the path the work took. M2's gate
//!   is exactly this split, so the counters are a value that a snapshot can
//!   carry rather than a side effect of the media thread.
//! - [`policy`] — the decode-budget governor: which tiles to decode in full, at
//!   half rate, or not at all when the CPU runs out. Pure logic with hysteresis,
//!   testable at any load.
//! - [`pipeline`] — `session → decoders → mixer` held together, so the meeting
//!   screen drives one thing and reads one thing.
//! - [`record`] — "record everything": a per-stage PCM tap plus the received
//!   RTP payloads, written off the media thread through lock-free rings, so a
//!   crackle can be attributed to the stage that introduced it. Off by default.
//! - [`ear`] — the hardware-free half of a speakerphone ear check: the 16-bit
//!   PCM WAV a check produces, its round timeline and the level of each window.
//!   The device half is `examples/aec_ear_check.rs`.
//!
//! - [`synthetic_send`] — the send path's sources with no device: a picture with
//!   its frame index drawn into the luma plane (so a receiver can say *which*
//!   frame it shows), a tone, and a WAV replayed at the rate the capture side
//!   asks for. A gate cannot own a camera or a microphone, and a source that
//!   replayed the encoder's own output would make the encoder's test circular.
//! - [`camera`] — the YUV conversions both camera adapters share (planar,
//!   packed and semi-planar to I420), pure and tested with no device.
//! - `camera_v4l` / `camera_mf` — the camera adapters, `cfg`-gated and off by
//!   default (`camera-v4l` on **x86_64** Linux — the only architecture whose
//!   layouts are measured, `camera-mf` on Windows). Both were written
//!   **UNVERIFIED**: this venue has no camera, so they are compile-checked and
//!   the device run is `docs/desktop-manual-checklist.md` §1.
//! - [`screen`] — the screen path's BGRA-to-I420 conversion, pure and tested
//!   without a display; a display backend converts through it.
//! - `screen_wgc` — the Windows display backend, cfg-gated and off by default
//!   (`screen-wgc`): Windows Graphics Capture delivers a Direct3D 11 texture and
//!   the adapter copies it to a CPU-readable staging texture and converts it.
//!   It opened this host's primary display on 2026-12-02 and produced real
//!   frames (receipt: `docs/perf/raw/screen-wgc-2026-12-02.txt`). It is wired
//!   to the send path (SH13): the desktop starts a share, and the dock's picker
//!   chooses which monitor it opens. WGC capture through the wire has still not
//!   been run.
//! - `screen_portal` / `screen_pipewire` / `screen_dbus` / `screen_backend` —
//!   the Linux display backend, cfg-gated and off by default (`screen-portal` on
//!   x86_64 Linux): the XDG Desktop Portal `ScreenCast` interface over a
//!   hand-rolled D-Bus client (`screen_dbus`), a PipeWire screen leaf reached
//!   through `dlopen` (`screen_pipewire`), the session state machine
//!   (`screen_portal`) and the chooser (`screen_backend`). All of it is
//!   **UNVERIFIED against a live portal**: this venue has no portal service, no
//!   PipeWire daemon and no compositor, so it is compile-checked and exercised
//!   through its pure halves (the D-Bus codec's round-trips, the portal's
//!   parsers). The device run is `docs/desktop-manual-checklist.md`.
//! - [`camera_supervisor`] — the camera on its own thread. Camera-off *releases*
//!   the device (honouring the hardware light), a hung pull cannot freeze the UI,
//!   the encoder or shutdown, and a lost device is retried on a bounded backoff
//!   while the UI shows the state. The adapters stay thin; this holds the policy.
//! - [`encode`] — a YUV picture to one H.264 access unit, behind a
//!   [`encode::VideoEncoder`] trait. The send-path twin of [`decode`]; the same
//!   OpenH264 the decoder uses, so a loopback encodes and decodes with one
//!   implementation. One encoder per stream, because H.264 state is per stream.
//! - [`scale`] — one I420 picture to another size, nearest-neighbour and
//!   deterministic. The camera's one size meets the two fixed simulcast sizes
//!   here, and the encoder never sees a filter decision it did not make.
//! - [`simulcast`] — the video send *policy*: one camera frame, two H.264 layers
//!   (`q` 180p, `h` 360p, ADR-0009), each its own encoder, scaled and encoded
//!   under [`governor`]. The `q` layer is the one that must stay alive.
//! - [`governor`] — the encode-cost governor: measured encode time against the
//!   frame budget, stepping the send down (shed `h`, then halve the rate) and
//!   back up with asymmetric hysteresis. Pure and clock-driven by the caller, so
//!   "overload → step down → recover, no oscillation" is a unit test.
//! - [`aec`] — echo cancellation behind a trait: the `NoCanceller` control (the
//!   explicit `OPENROOM_AEC=off`/`headset-only` opt-out) and the pure-Rust NLMS
//!   candidate, offered **opt-in and experimental**. The candidate clears the
//!   directive's bar on the *synthetic* echo path (ERLE ≥ 20 dB with no near-end
//!   damage) across 50–200 ms but is **UNVERIFIED on real acoustics**; ADR-0030
//!   records the numbers and the decision.
//! - [`aec3`] — the AEC3 canceller: the pure-Rust `sonora` 0.3.0 WebRTC audio
//!   processing module (AEC3 only, BSD-3-Clause, no C, no `build.rs`). It is the
//!   **shipped default** since the Track 1B acceptance (2026-11-27): `OPENROOM_AEC`
//!   unset selects it, and `OPENROOM_AEC=off`/`headset-only` opts back to
//!   [`aec::NoCanceller`].
//!
//! The remaining codec backends and the VA-API adapter arrive behind these
//! traits, each one listed in `docs/desktop-rust-inventory.md` with its licence
//! before it is linked.

pub mod aec;
pub mod aec3;
pub mod audio;
// The Linux audio-device filter (mic/speaker). Pure and ungated: it enumerates
// nothing and opens nothing, so the gate (Linux) and the product (Windows) test
// the same rules; `device.rs` applies it under `cfg(target_os = "linux")`.
pub mod audio_linux;
pub mod callback;
pub mod camera;
#[cfg(all(target_os = "windows", feature = "camera-mf"))]
pub mod camera_mf;
// The v4l2 binding is measured against x86_64-linux's `<linux/videodev2.h>`
// only: its struct sizes, the offsets it reads, and the ioctl request numbers
// recomputed from those sizes are all asserted at compile time in
// `camera_v4l.rs`. On another architecture those assertions are unmeasured, and
// a silently wrong layout would become a wrong ioctl size rather than a build
// error — so the feature is refused by name everywhere else instead of
// compiling a binding nobody has checked.
#[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "camera-v4l"))]
pub mod camera_v4l;
#[cfg(all(
    target_os = "linux",
    not(target_arch = "x86_64"),
    feature = "camera-v4l"
))]
compile_error!(
    "the `camera-v4l` feature is measured only on x86_64-linux: its V4L2 struct \
     layouts and the ioctl request numbers derived from them are compile-time \
     asserted against that target's <linux/videodev2.h>. Measure them against \
     this target's header and widen the cfg in src/lib.rs before enabling it here."
);
#[cfg(all(not(target_os = "linux"), feature = "camera-v4l"))]
compile_error!("the `camera-v4l` feature is Linux-only; enable it only on a Linux target.");
// The Linux camera orchestrator: PipeWire preferred, V4L2 fallback. It rides the
// same x86_64-linux gate as the V4L2 adapter it falls back to; its PipeWire half
// additionally needs the `camera-pipewire` feature.
#[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "camera-v4l"))]
pub mod camera_backend;
// The PipeWire client (`camera_pipewire.rs`), reached through `dlopen` so no
// `libpipewire-0.3-dev` package is needed at compile time. It is measured only on
// x86_64-linux, the same target as the V4L2 binding, and is refused by name
// everywhere else rather than compiled against an unmeasured layout.
#[cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    feature = "camera-pipewire"
))]
pub mod camera_pipewire;
#[cfg(all(
    target_os = "linux",
    not(target_arch = "x86_64"),
    feature = "camera-pipewire"
))]
compile_error!(
    "the `camera-pipewire` feature is available only on x86_64-linux, the target \
     whose camera backends this tree measures; widen the cfg in src/lib.rs once \
     another target is measured."
);
#[cfg(all(not(target_os = "linux"), feature = "camera-pipewire"))]
compile_error!("the `camera-pipewire` feature is Linux-only; enable it only on a Linux target.");
pub mod camera_supervisor;
pub mod capture;
pub mod conceal;
pub mod decode;
#[cfg(feature = "audio-device")]
pub mod device;
// The selection model is pure and ungated: it enumerates nothing and opens
// nothing, so the gate (Linux) and the product (Windows) test the same rules.
pub mod device_select;
pub mod ear;
pub mod encode;
pub mod fade;
pub mod frame;
pub mod governor;
// The hardware-codec orchestrator (`hw_codec`): the `OPENROOM_HW_VIDEO` /
// `OPENROOM_HW_DECODE` policy in front of the encoders/decoders above, the Annex-B
// SPS/PPS normalization MF output needs, and the I420->NV12 repack MF input
// needs. Pure logic plus cfg-gated calls into `codec_mf`; the VA-API side
// (`codec_vaapi`) is a probe only in this turn and selects no encode backend.
#[cfg(all(
    target_os = "windows",
    any(
        feature = "camera-mf",
        feature = "screen-wgc",
        feature = "audio-device"
    )
))]
pub mod codec_mf;
#[cfg(target_os = "linux")]
pub mod codec_vaapi;
pub mod hw_codec;
pub mod jitter;
// Sharing system audio: the cross-platform half (a bounded SPSC ring, a
// post-mic mixer, a soft limiter and a downmix) is ungated and tested anywhere.
// The device end is per-OS: the Windows WASAPI process-loopback backend behind
// `audio-device`, and the Linux PipeWire capture backend behind
// `audio-pipewire` (below). Both hand the same mono 48 kHz ring to the mixer.
pub mod loopback;
#[cfg(all(target_os = "windows", feature = "audio-device"))]
pub(crate) mod loopback_win;
// The SPA audio pod builder/parser and PCM decoder the Linux system-audio
// backend drives. Pure and ungated, so its round-trips and bounds checks are
// tested on any host.
pub mod spa_audio;
// The Linux system-audio loopback (`loopback_pipewire.rs`), reached through
// `dlopen` like the camera so no `libpipewire-0.3-dev` package is needed at
// compile time. Measured only on x86_64-linux, the target the other Linux
// backends are measured on, and refused by name everywhere else rather than
// compiled against an unmeasured ABI.
#[cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    feature = "audio-pipewire"
))]
pub mod loopback_pipewire;
#[cfg(all(
    target_os = "linux",
    not(target_arch = "x86_64"),
    feature = "audio-pipewire"
))]
compile_error!(
    "the `audio-pipewire` feature is measured only on x86_64-linux: its SPA \
     audio ABI layouts and the pod shapes derived from them are pinned against \
     that target's published layout. Measure them against this target and widen \
     the cfg in src/lib.rs before enabling it here."
);
#[cfg(all(not(target_os = "linux"), feature = "audio-pipewire"))]
compile_error!("the `audio-pipewire` feature is Linux-only; enable it only on a Linux target.");
pub mod mic;
pub mod mixer;
pub mod ns;
pub mod pacing;
pub mod pipeline;
pub mod playback;
pub mod policy;
pub mod pool;
pub mod publish;
pub mod record;
pub mod report;
mod resample;
pub mod scale;
pub mod screen;
pub mod screen_source;
#[cfg(all(target_os = "windows", feature = "screen-wgc"))]
pub mod screen_wgc;
#[cfg(all(not(target_os = "windows"), feature = "screen-wgc"))]
compile_error!(
    "the `screen-wgc` feature is Windows-only: it binds Windows Graphics Capture and \
     D3D11. Enable it only on a Windows target."
);
// The Linux screen backend: the XDG Desktop Portal `ScreenCast` client
// (`screen_dbus`, `screen_portal`), the PipeWire screen leaf (`screen_pipewire`,
// reached through `dlopen` like the camera) and the chooser that ties them
// together (`screen_backend`). Measured only on x86_64-linux, the same target as
// the camera backends, and refused by name everywhere else rather than compiled
// against an unmeasured layout.
#[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal"))]
pub mod screen_backend;
#[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal"))]
pub mod screen_dbus;
#[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal"))]
pub mod screen_pipewire;
#[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal"))]
pub mod screen_portal;
#[cfg(all(
    target_os = "linux",
    not(target_arch = "x86_64"),
    feature = "screen-portal"
))]
compile_error!(
    "the `screen-portal` feature is measured only on x86_64-linux: its D-Bus wire \
     shapes and the PipeWire/SPA ABI constants it reads are pinned against that \
     target's published layouts. Measure them against this target and widen the \
     cfg in src/lib.rs before enabling it here."
);
#[cfg(all(not(target_os = "linux"), feature = "screen-portal"))]
compile_error!("the `screen-portal` feature is Linux-only; enable it only on a Linux target.");
pub mod seat;
pub mod send;
pub mod session;
pub mod simulcast;
pub mod synthetic;
pub mod synthetic_send;
pub mod tab_lock;
mod trace;
pub mod wgc_reattach;
pub mod window_list;
pub mod window_tabs;

/// Frames per second, as a whole number. The product's targets are 15 and 30;
/// nothing here needs a rational rate, and an integer keeps the frame clock
/// exactly representable.
pub type Fps = u32;

/// The interval between frames at `fps`.
pub fn frame_interval(fps: Fps) -> std::time::Duration {
    debug_assert!(fps > 0, "a frame rate of zero is not a rate");
    std::time::Duration::from_nanos(1_000_000_000 / u64::from(fps.max(1)))
}

/// Whether a `str0m` error raised while feeding one received datagram describes
/// that datagram alone rather than a dead session.
///
/// `Dtls` is a record it cannot decrypt and `Packet` a payload it cannot
/// depacketize; both are properties of the single datagram. `Net` is absent on
/// purpose: an unparseable datagram never reaches `handle_input` here - the
/// `buf[..n].try_into()` conversion drops it first. Tolerating these bounds a
/// peer that keeps sending junk, but it does not revive a wedged DTLS handshake:
/// under `wincrypto` a `Failed` handshake stays failed
/// (`docs/perf/raw/windows-loopback-dtls-2026-11-26.txt`), so the session still
/// lingers to its own ICE grace or timeout. Unlike the SFU (`openroom_media::sfu`),
/// the client applies no per-peer budget to these. Anything else a session can
/// raise, and the errors from an `Input::Timeout` or from `poll_output`, are
/// genuine session failures.
pub(crate) fn is_per_packet_error(e: &str0m::error::RtcError) -> bool {
    use str0m::error::RtcError;
    matches!(e, RtcError::Packet(..) | RtcError::Dtls(..))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `is_per_packet_error` accepts the two datagram-scoped variants and rejects
    /// session-level errors. `Net` is excluded because the `try_into` conversion
    /// drops an unparseable datagram before `handle_input` ever sees it.
    #[test]
    fn a_per_packet_error_is_scoped_to_the_datagram() {
        use str0m::error::{DtlsError, IceError, NetError, PacketError, RtcError, SctpError};

        assert!(is_per_packet_error(&RtcError::Dtls(DtlsError::Io(
            std::io::Error::new(std::io::ErrorKind::InvalidData, "corrupt record")
        ))));
        assert!(is_per_packet_error(&RtcError::Packet(
            str0m::media::Mid::from("v"),
            str0m::media::Pt::from(96u8),
            PacketError::ErrShortPacket,
        )));

        assert!(!is_per_packet_error(&RtcError::RemoteSdp("x".into())));
        assert!(!is_per_packet_error(&RtcError::Ice(
            IceError::BadCandidate("x".into())
        )));
        assert!(!is_per_packet_error(&RtcError::Sctp(
            SctpError::WriteBeforeEstablished
        )));
        assert!(!is_per_packet_error(&RtcError::Net(NetError::Io(
            std::io::Error::new(std::io::ErrorKind::InvalidData, "unparseable")
        ))));
    }
}
