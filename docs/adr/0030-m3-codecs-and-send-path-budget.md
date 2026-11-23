# ADR-0030 — M3 codecs, licences, and the send-path budget

**Status:** accepted (2026-11-23) for the codecs, the dependencies and the budget;
the echo-canceller half is *decided by measurement* and lands as an amendment when
Step 3 runs (see §"Echo cancellation").
**Decision owner:** the operator's M3 directive ([`../m3-plan.md`](../m3-plan.md),
Part B), executed by this milestone.
**Relates to:** [0009](0009-media-codec.md) chooses the room codec (H.264 + Opus)
and flags the encoder's licensing as unresolved; [0025](0025-opus-in-rust-not-libopus.md)
decides Opus is Rust (`opus-pure`), which supersedes the directive's "libopus";
[0027](0027-decode-budget-is-the-media-thread.md) makes the budget the media
thread's own CPU; [0023](0023-native-desktop-client.md) sets the "our code is
Rust" posture and the native-dependency inventory this ADR keeps honest.

## Context

ADR-0009 fixed the room on **H.264 + Opus** and left two things open: *which
implementation* encodes on an endpoint, and the **H.264 patent-pool obligation a
shipped encoder carries** — "flagged, not resolved", because forwarding payloads
and *encoding* them are different questions.

M3 is the send path, so both come due. The directive names `openh264` (with the
patent caveat: "the patent grant applies to Cisco's binaries, not to a build from
source; state what we ship") or another option; names Opus "through libopus"; and
requires every non-Rust dependency to be listed in
[`../desktop-rust-inventory.md`](../desktop-rust-inventory.md). It also sets a
**stop rule**: the encode must fit the governor's budget together with the receive
path, and if the encode *alone* exceeds **0.5 core** on this machine, stop and
report the numbers.

## Decision — video encode: openh264, built from source

**The client's software H.264 encoder is OpenH264 2.6.0, compiled from source by
`openh264-sys2` — the same crate already linked for M2 decode.** No GPL, no x264,
no bundled ffmpeg.

- **Build cost: nothing to install.** `openh264-sys2` compiles Cisco's C++ with
  `cc`, and its assembly step uses the vendored `nasm_rs`, not a system `nasm`. A
  throwaway crate with only this dependency, on a host with no `nasm`, no
  `clang`, no `autotools` and no `cmake`, built green and encoded both layers
  (receipt: crate A of the M3 pre-flight; the build-time table is in the
  [inventory §"M3 pre-flight"](../desktop-rust-inventory.md)).
- **Patent note — what we ship.** Cisco's royalty-free grant attaches to *Cisco's
  prebuilt OpenH264 binary module*, not to a build from the source it publishes.
  This tree builds from source (to avoid any system package and keep the binary
  self-contained), so a **distributed** client built this way carries **no** Cisco
  cover and falls back to ADR-0009's unresolved H.264-pool obligation. The private
  dev tree is not distributed, so **nothing ships today**; the shipping decision
  is either (a) link Cisco's prebuilt binary, which the grant does cover, or
  (b) take an H.264 licence. **Recorded, not resolved** — the same posture ADR-0009
  took, now with the exact reason.
- **The Windows build** would compile the same OpenH264 source with MSVC through
  the same crate (or, in a later round, use Media Foundation's hardware encoder).
  Neither has a venue on this host — no `cfg(windows)` binary has ever *executed*
  here ([ADR-0023](0023-native-desktop-client.md)) — so both are **UNVERIFIED** and
  carry a row in [`../desktop-manual-checklist.md`](../desktop-manual-checklist.md).
- **Alternative considered: platform hardware encoders** (VA-API on Linux, Media
  Foundation on Windows). They are the cheap path on the devices that have them,
  but this host has neither (no `/dev/dri` render node; no Windows venue), so the
  *advertised, gated* path is software OpenH264. A hardware encoder would be a new
  `EncodePath::Hardware` counter beside the software one — the shape M2 already
  uses for decode — not a change to this decision.

## Decision — audio encode: opus-pure

The directive says "Opus through libopus". **ADR-0025 already decided the
opposite**, and the re-check that closed it found a complete Opus **encoder**, not
just a decoder: `opus-pure` 0.2.3 implements SILK, CELT and hybrid at every rate
and frame size, mono and stereo, with an **empty** `[dependencies]` — no C, no
`build.rs`, no FFI. ADR-0025 is the decision; this ADR records only that M3 uses
its **encoder**, so `libopus`/`audiopus` stays *decided against* and the send path
adds no `-dev` package.

- **Config:** 48 kHz, **20 ms** frames, **in-band FEC on**, **DTX off by default**
  (comfort noise is a policy the operator can flip; it is not on now). The encode
  call is `opus_pure::OpusEncoder::encode(&[f32], frame_size, &mut out)`.

## Dependencies

Every non-Rust piece is a row in the inventory; M3 adds no new *library*, only the
encode side of crates already there:

| Piece | Inventory row | M3 change |
|---|---|---|
| OpenH264 (encode) | linked since M2 | the same crate, now on the encode path too (four static archives, already listed) |
| `opus-pure` (encode) | listed | none — its encoder is used |
| `webrtc-audio-processing` (AEC3) | planned | taken **only if** the Step 3 measurement selects it (needs apt — below) |
| `v4l`/`nokhwa` (camera) | planned | compile-checked only; needs `libclang-dev` |

## Send-path budget and stop rules

The governor's budget is the **media thread's own CPU, 1.0 core**
([ADR-0027](0027-decode-budget-is-the-media-thread.md)); the receive path already
spends **0.26–0.29 core** at 20 participants (M2.5). The send path's encode must
fit **inside that same 1.0-core budget with it**.

**The stop rule (the directive's, verbatim in effect):** if software H.264 encode
of **both** layers at 30 fps exceeds **0.5 core** on this machine, **STOP** and
report the numbers with options (lower fps, lower resolution, one layer, hardware
encode UNVERIFIED).

**Measured — and it does not fire.** A scratch crate (nothing installed) encoded
q (320×180) and h (640×360) at 30 fps from a moving camera-like source and from
independent full-frame noise — the roughest case an encoder can be handed — with
CPU time from `/proc/self/schedstat`. Receipt:
[`perf/raw/m3-encode-cost-2026-11-23.txt`](../perf/raw/m3-encode-cost-2026-11-23.txt).

| Source | q ms/frame | h ms/frame | **both layers, cores @ 30 fps** |
|---|---|---|---|
| camera-like (moving block) | 0.17 | 0.48 | **0.020** |
| full-frame noise (worst case) | 0.29 | 0.85 | **0.034** |

Two-layer encode is **~0.02–0.03 core** — about **1/15th** of the 0.5-core stop
line and **~3 %** of the 1.0-core budget the receive path shares. **The stop rule
does not fire, and no budget is relaxed.** (This is the encode *alone*; Step 5d
measures it inside the whole client — capture, encode, RTP — as "total send-path
CPU", next to the 20-participant receive cost.)

**Layer policy.** Both rids (`q`, `h`) are encoded and published exactly as the
server's policy expects — the same rid values, RTP extensions and SDP the web
client uses — so the SFU needs no special case. A future change that asks the SFU
for layers **on demand** is a protocol change and **needs the operator's
approval**; none is taken here.

## Echo cancellation (decided by measurement — amendment pending)

The directive: choose by **measurement** on a synthetic echo path (delay 50–200 ms,
gain, noise, a double-talk segment); a candidate must reach **ERLE ≥ 20 dB** with
no audible near-end damage, **or** adopt "headset only" with a visible warning.
Two facts from the M2 audio round bound that measurement and are carried into
[`../m3-plan.md`](../m3-plan.md): the canceller needs the *measured* play-to-capture
delay (the receive path reports `mouth_to_ear_ms`), and WSLg's ~1 s output buffer
makes this venue unrepresentative — **validation on a real device stays
UNVERIFIED**.

Candidates, and their build cost on this host:

- **`webrtc-audio-processing` (AEC3), BSD-3** — the strongest, but a system
  package **either way**: without `bundled`, `pkg-config` +
  `libwebrtc-audio-processing-dev`; with `bundled`, the autotools chain plus
  `libclang`. Both failed here (measured; inventory §"M3 pre-flight").
- **SpeexDSP, BSD-3** — weaker, and still a C build.
- **A pure-Rust canceller** — none identified that meets the ≥ 20 dB bar yet.
- **Headset only** — the directive's fallback, with a visible warning.

This ADR gets an **amendment** naming the chosen candidate, the synthetic-path
parameters, and the measured ERLE (or the headset-only decision) when Step 3 runs.
The one package the send path would then need, and the single sudoers line for it,
are printed as the round's stop-rule output; nothing here installs it.

## Revisit triggers

1. **Encode alone exceeds 0.5 core** on this machine (Step 4/5) → stop and report;
   do not relax the budget silently.
2. **A layer-policy change asks for on-demand layers** → protocol change →
   operator approval.
3. **H.264 licensing becomes incompatible with distribution** → ADR-0009's fallback
   ordering (VP8) applies, or the shipping decision links Cisco's covered binary.
4. **A hardware encoder becomes reachable** on a target (VA-API device, Media
   Foundation) → add `EncodePath::Hardware`, do not change this decision.
