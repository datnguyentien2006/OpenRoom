# ADR-0030 — M3 codecs, licences, and the send-path budget

**Status:** accepted (2026-11-23) for the codecs, the dependencies and the budget;
the echo-canceller half was *decided by measurement* and then updated by the
**Track 1B acceptance (2026-11-27)**: the pure-Rust **AEC3** (`sonora` 0.3.0) is
now the **shipped default** (`OPENROOM_AEC` unset), with `OPENROOM_AEC=off`/`headset-only`
opting back to `NoCanceller` and its visible warning (§"Decision — echo
cancellation", and the acceptance update at the end of that section). The **send
path is implemented** (`5741360` + the pass recorded in
[`../m3-plan.md`](../m3-plan.md) §"Step 3 send-path status"), so the whole chain —
capture, mute/host-mute, the echo-canceller stage (**default AEC3**), Opus, RTP,
publisher, and the real-Chrome smoke gate — is live. The send path therefore asks
the operator for **no** system package.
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
- **The Windows build** compiles the same OpenH264 source with MSVC through the
  same crate (or, in a later round, use Media Foundation's hardware encoder). No
  `cfg(windows)` binary had ever *executed* here when this was written
  ([ADR-0023](0023-native-desktop-client.md)); the 2026-11-26 native bring-up gave
  the MSVC toolchain a venue and `openroom-desktop` — which links OpenH264 — built and
  ran ([receipt](../perf/raw/windows-native-2026-11-26.txt)). The MSVC *compile* is
  therefore verified; an actual encode in a meeting is not, and Media Foundation's
  hardware encoder is not built. Both carry a row in
  [`../desktop-manual-checklist.md`](../desktop-manual-checklist.md).
- **Alternative considered: platform hardware encoders** (VA-API on Linux, Media
  Foundation on Windows). They are the cheap path on the devices that have them,
  but this host has neither (no `/dev/dri` render node; the Windows path builds
  software OpenH264 and no MF hardware encoder is wired), so the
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
- **Conformance is checked independently of our code.** The RFC 8251 vectors decode
  12/12 against the official reference decodes
  ([`perf/raw/opus-conformance-2026-11-23.txt`](../perf/raw/opus-conformance-2026-11-23.txt)),
  and the **`-Native` smoke gate** has a *real Chrome* (libopus) decode the native
  client's own encoder output, with `getStats` showing decoded samples and energy
  growing. Chrome's PCM is read back through Web Audio too (440 Hz, at level, no
  glitch), but that probe is conditional — a headless venue with no audio device
  hands the analyser silence, and the spec then logs it and passes on `getStats`.
  So the encoder is shown to produce a stream libopus *decodes*, and, on a venue with
  a working audio path, one whose content is the tone again; not merely a stream our
  own decoder accepts.

## Decision — microphone control: the server's mute mode is the rule

The directive requires **host-mute compliance in both mute modes** and that
**mute stops sending**. Both are the server's policy, followed locally:

- The room socket's reader (`crate::seat::MicSignals`) parses `ServerMsg` and holds
  the room's `mute_mode` and this client's `host_muted`; the media loop folds a
  **change** into the publisher's `MicPolicy`.
- **Strict** — a host mute forces the capture down and holds it until the host
  releases it; a self-unmute does not clear it, and the control is disabled.
- **Allow** — a host mute forces the capture down too, but a self-unmute **spends**
  it (the participant may talk again).
- **Mute is decided before the canceller and the encoder** (`send.rs`): a muted
  frame is never encoded or sent, and the media clock still advances so an unmute
  resumes at the right RTP instant. **DTX is off**, so an *unmuted* silence is still
  sent as full-rate frames; the SFU's own gate is the backstop for a host mute.
- The UI shows the send path's own `MicReply` (*Mute* / *Unmute* / *Muted by host*),
  so the label can never disagree with what the capture is doing.
- **The choice is reported to the room.** `Seat::outbox()` pushes
  `ClientMsg::MediaState { mic_muted, camera_off }` through a channel the socket's
  reader drains between reads, so the media thread never blocks on the socket. It is
  required, not cosmetic: under **allow** mode the server releases its SFU audio gate
  for a host-muted publisher only when the participant's own state arrives. A local
  unmute that was never reported left the far end hearing silence while the dock said
  the mic was up. `camera_off` echoes the room's last stated value, so a mic update
  cannot claim the camera changed.

## Dependencies

Every non-Rust piece is a row in the inventory; M3 adds no new *library*, only the
encode side of crates already there:

| Piece | Inventory row | M3 change |
|---|---|---|
| OpenH264 (encode) | linked since M2 | the same crate, now on the encode path too (four static archives, already listed) |
| `opus-pure` (encode) | listed | none — its encoder is used |
| `webrtc-audio-processing` (AEC3) | planned | **not taken** — the measurement chose the pure-Rust `Nlms` canceller (experimental, library-side; §"Decision — echo cancellation"), which needs no package |
| `v4l`/`nokhwa` (camera) | planned | compile-checked only; needs `libclang-dev` |

**No new library, and no new package.** M3 adds the encode side of crates already
linked, and the echo canceller is our own Rust. The two "planned" rows above are
both closed as *not taken*: the camera adapter is hand-written over the kernel UAPI
(Step 2), and the canceller is the pure-Rust candidate below.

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

## Decision — echo cancellation: pure-Rust NLMS, decided by measurement

**The measured candidate is a pure-Rust NLMS filter with a fast-attack double-talk
detector (`crates/openroom-client-media/src/aec.rs`). It is an *experimental* canceller
available in the library — [`SendPath`] takes any canceller — but **the shipped
client wires `NoCanceller` and exposes no switch**, so "opt-in" describes the API,
not something a participant can select: the default stays headset-only (as of
2026-11-23; superseded by the acceptance update below) and the
meeting dock carries a visible "echo cancellation off — use headphones" warning.
That warning is dismissible for the meeting (an *I'm on headphones* acknowledgement
beside it), so it does not nag a participant who has already complied — the
acknowledgement is per-meeting and stored nowhere.**
No system package is added — the directive's *"builds without sudo"* is met by
construction — so **`webrtc-audio-processing` (AEC3) is not taken.**

The directive's test: on a synthetic echo path (delay 50–200 ms, gain, noise, a
double-talk segment) reach **ERLE ≥ 20 dB** with no damage to near-end speech, *or*
adopt headset-only with a visible warning. The measurement
(`cargo run -p openroom-client-media --example aec_measure`; receipt
[`perf/raw/m3-aec-2026-11-23.txt`](../perf/raw/m3-aec-2026-11-23.txt)) clears it:

| background noise | delay sweep | ERLE | near-end preservation |
|---|---:|---:|---:|
| sd 0.002 (quiet room) | 50–200 ms | **29–33 dB** | **27–31 dB** |
| sd 0.005 (noisier) | 50–200 ms | **21–24 dB** | **21–24 dB** |

The path is a pure delay plus a six-tap room tail `[1, .5, .25, .12, .06, .03]`,
gain 0.50, additive uniform noise at the given sd; the near end speaks over the
last third (double-talk). ERLE is scored from 0.5 s over the echo-only part and
preservation over the double-talk part; both metrics are defined in `crate::aec`'s
module docs. The headset-only control reads **0.0 dB** on every row, as it must.

**The held-out robustness set says where that stops.** A separate run the canceller
was *not* tuned on — a ±50 ms delay jump, ±100 ppm clock drift, 128/200 ms tails, a
soft-clip nonlinearity, a +6 dB gain change, and double-talk at −6/−12 dB — has the
frozen `Nlms` clear the bar only on the control, near-end-only and the 0 dB
double-talk, and **fail every perturbation** (receipt:
[`perf/raw/m3-aec-heldout-2026-11-23.txt`](../perf/raw/m3-aec-heldout-2026-11-23.txt);
`--example aec_heldout`). That is the concrete reason the canceller shipped
*opt-in, experimental* rather than as the default (as of 2026-11-23; the acceptance
update below promoted AEC3 to the default).

**Why this one, and not the alternatives.** The candidates and their build cost on
this host:

- **`webrtc-audio-processing` (AEC3), BSD-3** — the strongest on a real loop, but a
  system package **either way**: without `bundled`, `pkg-config` +
  `libwebrtc-audio-processing-dev`; with `bundled`, the autotools chain plus
  `libclang`. Both failed here and this host has no `sudo` to install them
  (measured; inventory §"M3 pre-flight"). It might clear the bar but cannot build.
- **SpeexDSP, BSD-3** — weaker, and still a C build with the same obstacle.
- **A pure-Rust canceller** — this NLMS. It builds with no package and, on the
  synthetic path the directive specifies, clears the bar across the whole sweep.
- **Headset only** — the directive's fallback; at the 2026-11-23 decision point it
  was kept as the shipped *default* canceller and the explicit "off" value, because
  the measured candidate was cleared only on a synthetic path, so the shipped
  client did not select it (no switch existed then; the canceller seam would take
  it). Superseded by the Track 1B acceptance below.

**Correction (Track 1, 2026-11-27): that comparison was scoped to the C++ crate.**
The paragraph above weighs only `webrtc-audio-processing`, and the inventory entry
behind it says "a system package **either way**". Both statements are true of that
crate and false of AEC3 as an algorithm: pure-Rust ports exist and build with no
package, no `build.rs` and no `sudo` — `aec3` 0.4.0 (MIT OR BSD-3-Clause,
`github.com/RubyBit/aec3-rs`) and `sonora-aec3` 0.3.0 (BSD-3-Clause,
`github.com/dignifiedquire/sonora`), both present on crates.io at the versions
named here (checked 2026-11-27; neither is in this tree's lock today). So the
sentence **"AEC3 cannot build here"** is the one that does not hold: what the
measurement rejected was the *C++ binding*, not the algorithm. Nothing is adopted
by this correction — the shipped default at that point was still `NoCanceller`
(superseded by the acceptance update below) — and the open question it left was
measurement, not build cost: whether either port clears the held-out set (13/16
failures at the time) and a real Windows loop, which stays **UNVERIFIED** until
run.

**Measurement (Track 1B, 2026-11-27).** The first measurement is in
[`../perf/raw/track1b-aec-candidates-2026-11-27.txt`](../perf/raw/track1b-aec-candidates-2026-11-27.txt)
(harness `docs/perf/raw/track1b-harness/`, a detached research crate):
the held-out set ported to `sonora` 0.3.0 (APM: high-pass + AEC3) and `aec3`
0.4.0 (linear pipeline: high-pass + AEC3), 14 rows
each. Both **cancel echo**: sonora clears the ERLE half on 11 of the 13 rows that
carry an echo, aec3 on 6 (and several of its misses are 19.2–19.5 dB), where the
frozen `Nlms` fails every perturbation — and both **fail
preservation on every row** (sonora −1.3 to −0.0 dB; aec3 down to −22.2 dB). The spot
probes show that this is the input, not the canceller: with the near end fixed and
the far end toggled, the near end is attenuated only 0.7/0.3 dB when the far end is
silent and 17.8/17.9 dB when it is present, i.e. the AEC3 residual-echo
suppressor treats the set's synthetic near end as residual echo, while `Nlms` —
which has no suppressor — preserves the same near end (22.2 dB on the control).
**So the held-out set alone cannot gate an AEC3-class candidate**: its pass/fail is
a property of the synthetic near end. Nothing is adopted at this point;
`NoCanceller` stayed the default until the acceptance update below. See trigger 5.

**The apt stop-rule output is empty.** The directive's package question ("only if
the AEC measurement picks AEC3") resolves to *no package*: the pure-Rust candidate
won, so nothing here installs `libwebrtc-audio-processing-dev` (or the autotools
chain + `libclang-dev`), and the Step 1 status' conditional note is closed as not
taken.

**What is UNVERIFIED, stated (2026-11-23).** The bar was cleared on a **synthetic**
path — an exactly-known delay and a short tail — not a real acoustic loop, and this
host's only audio venue (WSLg, ~1 s output buffering) cannot represent one (the note
in [`../m3-plan.md`](../m3-plan.md) says why). **`Nlms` is therefore UNVERIFIED on
real acoustics** and is not the shipped *default*: under the `OPENROOM_AEC=off`/
`headset-only` opt-out no UI text, README or document claims echo *is* cancelled for
it — the dock says the opposite, that echo cancellation is **off**. (The wiring
below changes only the path a selected canceller takes.) The send path now reads the **device-layer** delay at open — the
capture callback's `InputCallbackInfo` gap plus the output stream's
`OutputCallbackInfo` buffer delay — feeds the playback mix back as the far-end
reference, and tracks the play-to-capture delay live by cross-correlating that
reference against the capture (`crate::aec::DelayEstimator`), logging
`aec_dev_delay_ms`/`aec_est_delay_ms` and handing a settled estimate to a
canceller (`OPENROOM_AEC=nlms` at this point; AEC3 became the default at the acceptance
update below). The acoustic-path component and any
real-room behaviour are **not** measured here; the number is **not**
`mouth_to_ear_ms`, which is the network/jitter/device latency of *other people's*
speech and a different quantity. **Device behaviour stays UNVERIFIED** and carries
the [`../desktop-manual-checklist.md`](../desktop-manual-checklist.md) §3 rows
(9–11).

**Wiring (Track 1B, 2026-11-27) — the switch the sentence above said did not
exist.** The client exposes it: `OPENROOM_AEC=nlms` selects the experimental `Nlms`,
and `OPENROOM_AEC=aec3` selects the pure-Rust `sonora` 0.3.0 AEC3
(`crates/openroom-client-media/src/aec3.rs`, built behind the `EchoCanceller` seam and
chosen once in `crates/openroom-desktop/src/media.rs`). **This paragraph was written
while AEC3 was opt-in; it is the shipped default as of the acceptance update
below.** The dock's "echo cancellation off — use headphones" warning is hidden
while AEC3 or `nlms` is active, because the path is no longer the un-cancelled
`NoCanceller`; it shows only under the explicit `OPENROOM_AEC=off`/`headset-only`
opt-out. AEC3's gate-venue cost, dependency `unsafe` audit and send-path timing
are in
[`../perf/raw/track1b-sonora-audit-2026-11-27.txt`](../perf/raw/track1b-sonora-audit-2026-11-27.txt).

## Decision update — AEC3 promoted to the shipped default (Track 1B acceptance, 2026-11-27)

The promotion gate this ADR left open — a real-speech Windows speakerphone vs
headset ear check — was run on 2026-11-27 with the one-command
`examples/aec_ear_check.rs` harness (the product's own `SendPath` on the default
WASAPI speaker and microphone; MSVC release `aec_ear_check.exe` at `7dc7e7d`,
headphones unplugged, speakers 90–100 %, a x10.00 boosted speech clip so Round A
carried loud echo). Measured, 15 s rounds:

| Reading | Round A (`NoCanceller`) | Round B (`Aec3Canceller`) |
|---|---|---|
| Echo window 0–7 s RMS | `-27.2 dBFS` (audible) | `-48.4 dBFS` (barely audible) |
| Double-talk 7–15 s RMS | `-27.1 dBFS` | `-29.5 dBFS` (natural) |
| `aec_us_avg` (MSVC release) | `0.0 us` | `172.1 us` (~0.86 % of one core) |
| `ns_us_avg` | `115.3 us` | `117.5 us` |
| `capture_overrun` / `ring_dropped` | `0 / 0` | `0 / 0` |

**Measured echo reduction A − B = 21.3 dB** with the near end natural and no
clipping. Receipt:
[`../perf/raw/track1b-aec3-ear-check-2026-11-27.txt`](../perf/raw/track1b-aec3-ear-check-2026-11-27.txt).

**Decision:** `OPENROOM_AEC` unset now selects `Aec3Canceller` (`sonora` 0.3.0, AEC3
only; NS and AGC2 off). `OPENROOM_AEC=off` / `headset-only` selects the un-cancelled
`NoCanceller` and shows the dock warning; `OPENROOM_AEC=nlms` is unchanged.

**Honest scope:** the harness exercises the product's own WASAPI +
`Fade-in -> AEC3 -> RNNoise` send path on one machine. It is **not** a two-device
live WebRTC LAN speakerphone call; that remains an optional follow-up. This
acceptance closes revisit trigger 5's "real Windows loop with a real near-end
talker" for the *send path*, not the network leg.

## Revisit triggers

1. **Encode alone exceeds 0.5 core** on this machine (Step 4/5) → stop and report;
   do not relax the budget silently.
2. **A layer-policy change asks for on-demand layers** → protocol change →
   operator approval.
3. **H.264 licensing becomes incompatible with distribution** → ADR-0009's fallback
   ordering (VP8) applies, or the shipping decision links Cisco's covered binary.
4. **A hardware encoder becomes reachable** on a target (VA-API device, Media
   Foundation) → add `EncodePath::Hardware`, do not change this decision.
5. **An AEC3 implementation that builds here** measures materially better than
   `Nlms` on a real device → swap it in behind the `EchoCanceller` seam; the send
   path does not change. The pure-Rust `aec3` / `sonora-aec3` ports already satisfy
   "builds here" (see the correction above). The held-out set alone is **not** a
   sufficient gate: on it both ports fail the preservation half (sonora −1.3 to
   −0.0 dB, aec3 down to −22.2 dB, against a +20 dB bar) because the AEC3
   residual-echo suppressor removes the synthetic near end (receipt
   [`../perf/raw/track1b-aec-candidates-2026-11-27.txt`](../perf/raw/track1b-aec-candidates-2026-11-27.txt)),
   a signal the frozen `Nlms` preserves precisely because it has no suppressor. The
   trigger for these candidates is therefore a **real Windows loop with a real
   near-end talker** (the headset-only vs speakerphone ear check), and the held-out
   set stays a regression set for the linear canceller.
