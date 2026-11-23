# M3 plan - the send path (the operator's directive, verbatim)

This file is the operator's Part B directive, copied **word for word** from the
message that closed M2 (`docs/system-changes.md` has the M2 half). It is kept
here, unedited, so a restarted session resumes from the file rather than from a
summary: the M2 session was told to stop after Part A and wait for an explicit
"go" before M4, and this is the text that "go" will refer to.

Do not treat this file as a plan *I* wrote. It is the operator's, including its
ordering and its gates. Numbers, licences and UNVERIFIED markings go into the
repo documents named below as each step lands.

---

PART B: M3 SEND PATH (then STOP and wait for my "go" before M4)
 - ADR-0030 codecs, with licences and patent notes (no GPL/x264, no bundled ffmpeg): H.264 encode through
   openh264 (Cisco: the patent grant applies to Cisco's binaries, not to a build from source; state what we
   ship) or another option; Opus through libopus; echo cancellation: choose by MEASUREMENT on a synthetic
   echo path (delay 50 to 200 ms, gain, noise): ERLE of at least 20 dB with no audible near-end damage, or
   adopt a headset-only mode with a visible warning. List every non-Rust dependency in
   docs/desktop-rust-inventory.md.
 - Capture traits with a synthetic source first (animated video, tone); the v4l2 adapter and the Windows
   Media Foundation adapter behind cfg, compile-checked only: WSL2 has no webcam and Windows execution has
   no venue, so mark them UNVERIFIED and extend docs/desktop-manual-checklist.md for me.
 - Simulcast encode q (180p) and h (360p) as the server policy expects; keyframe on PLI (rate-limited);
   bitrate limits from config; mic mute/camera off; host-mute compliance (follow the server's mute mode);
   leave/rejoin.
 - Gate: a real Chrome receives the native client's video and audio through the SFU (getStats: frames
   decoded, expected resolution, totalAudioEnergy growing from the synthetic tone), both rids, and a rid
   switch after a PLI. Measure the encode cost: CPU-ms per frame per layer and the total send-path CPU on
   top of the 20-participant receive cost, on lavapipe and on the hardware renderer.
 - The governor includes the encode cost in its budget; no budget relaxed silently.

Rules unchanged: small commits, no history rewrite, sensitive-pattern scan before pushing, no E2EE/P2P
claims, do not touch SAC, the trust store or .wslconfig without my explicit approval, no sudo outside the
allowed commands, do not touch the web client or its gates beyond what is logged.

OVERRIDE: do PART A ONLY, then STOP after the M2 closure report and wait for my "go". Do NOT start Part B,
even if items 1 to 3 pass. Before you stop, copy the text of Part B (the M3 send path, as given in my
message) verbatim into docs/m3-plan.md and commit it, so a restarted session can resume from the files.

---

## Note from the M2 audio round (2026-11-22) — evidence for the AEC step above

Not part of the directive; measurements the M3 echo-canceller design has to account
for. The directive says to choose AEC "by MEASUREMENT on a synthetic echo path
(delay 50 to 200 ms, gain, noise)". Two facts from the receive-path work bound
that measurement:

- **AEC needs an accurate play-to-capture delay.** The canceller's filter is only
  valid over the delay it has identified; a canceller given a nominal delay is
  told a number the hardware is not keeping. The receive path already reports
  `mouth_to_ear_ms` per minute from the jitter target, the mixer and the device
  period, and the device-side lead is a configured value
  (`ZR_AUDIO_LEAD_MS`), so the send path can query it rather than assume it. The
  50–200 ms sweep above must be run on the *measured* loop delay, and the
  canceller must re-identify it when the jitter target moves, which it does as
  arrival jitter changes.
- **WSLg's long output buffering is not representative.** The Windows leg under
  WSLg adds output buffering that the ear measures in the 0.6–1.9 s range for the
  default Pulse request, and it is outside the process: no canceller in this
  codebase can see or cancel it. An AEC measured through WSLg would be measuring
  the RDP leg's buffer, not the product's device path. Measure on a native Linux
  device (or the smallest `PULSE_LATENCY_MSEC` the sink accepts, and state which)
  and record the leg separately, as `docs/audio-listening-checklist.md` already
  does for the ear.

---

## Step 1 status (2026-11-23) — not part of the directive

The directive's Step 1 (codecs, licences, dependencies, budget) is resolved and
recorded in [ADR-0030](adr/0030-m3-codecs-and-send-path-budget.md). The parts the
directive fixed as decisions here:

- **Video encode** is OpenH264 2.6.0 **built from source** (the same crate as M2
  decode). Build cost: **nothing to install**. Patent note: Cisco's grant covers
  *Cisco's prebuilt binary*, **not** a source build, so a distributed client built
  this way carries no Cisco cover (recorded, not resolved — as ADR-0009 left it).
- **Audio encode** is `opus-pure`'s encoder (ADR-0025), not libopus; the directive's
  "Opus through libopus" is superseded by that decision, and no `-dev` is added.
  Config: 48 kHz, 20 ms frames, FEC on, DTX off.
- **The stop rule does not fire.** Two-layer encode at 30 fps measured **0.020
  core** (camera-like) and **0.034 core** (worst case, full-frame noise) — far
  under the 0.5-core stop line. Receipt:
  [`perf/raw/m3-encode-cost-2026-11-23.txt`](perf/raw/m3-encode-cost-2026-11-23.txt).
- **The apt stop-rule output (only if the AEC measurement picks AEC3).** Two
  candidates in Step 1 needed a package and were not installed; both are the ones
  the directive already flags:
  - AEC `webrtc-audio-processing` (AEC3): `libwebrtc-audio-processing-dev` (for
    the `pkg-config` path), **or** the autotools chain (`autoconf`, `automake`,
    `libtool`, `m4`) plus `libclang-dev` for the `bundled` path. Chosen only by the
    Step 3 measurement; not decided here.
  - Camera `v4l`/`nokhwa`: `libclang-dev` (its `v4l2-sys-mit` runs `bindgen`
    unconditionally). **Not taken** — Step 2 replaced both crates with a
    hand-written UAPI binding that needs nothing installed; see the Step 2
    status below.
  The single sudoers line for the AEC package, if taken, is printed in the round
  report — nothing here installs it.
- **Echo cancellation** stays "decided by measurement" (Step 3): synthetic echo
  path, ERLE ≥ 20 dB, else headset-only with a warning; ADR-0030 gets an amendment
  with the result.

---

## Step 2 status (2026-11-23) — synthetic sources, the two adapters, and what is UNVERIFIED

The directive's Step 2: *"Capture traits with a synthetic source first (animated
video, tone); the v4l2 adapter and the Windows Media Foundation adapter behind
cfg, compile-checked only: WSL2 has no webcam and Windows execution has no venue,
so mark them UNVERIFIED and extend `docs/desktop-manual-checklist.md` for me."*
All four parts landed.

**Synthetic sources first, and the traits did not move.** `synthetic_send.rs` adds
`CounterSource`, `ToneCapture` and `WavReplay` behind the M2 seams
(`capture::Capture`, `playback::AudioCapture`) — no new trait, no M2 signature
changed. `CounterSource` draws the frame index into the luma plane deliberately:
a per-frame-identical source cannot prove frame *order* through the SFU, and the
gate's "which frame is on screen" claim needs to be checkable by a receiver.
`WavReplay` exists so the gate can push real speech into the encoder without a
microphone.

**Linux: V4L2 through the kernel UAPI, no crate and no package.**
`camera_v4l.rs` opens a device, negotiates `V4L2_PIX_FMT_YUV420` (native) or
`YUYV` (packed, converted here), maps four `MMAP` buffers, and dequeues one frame
per pull with `O_NONBLOCK`, so "no frame yet" is `None` — what `Capture` asks
for. It is the pre-flight's second branch: `nokhwa`/`v4l` reach `v4l2-sys-mit`,
whose `build.rs` runs `bindgen` and needs `libclang-dev`, and this host has no
sudo to install it. The cost of hand-written FFI is a layout that disagrees with
the kernel silently, so the layouts are **measured** against the machine's own
`<linux/videodev2.h>` and asserted at compile time — sizes, the offsets read, and
every ioctl request number *recomputed* from those sizes. Receipt:
[`perf/raw/m3-v4l2-abi-2026-11-23.txt`](perf/raw/m3-v4l2-abi-2026-11-23.txt).

**Windows: Media Foundation, nothing shipped.** `camera_mf.rs` initializes a COM
apartment, enumerates capture devices, activates one, and drives an
`IMFSourceReader` asking for `YUY2` then `NV12`. The `windows` 0.62 crate is a
projection of the SDK headers, not a binding generator: no `bindgen`, no
`libclang`, and MF is part of Windows. It is checked on this host against
`x86_64-pc-windows-gnu`. A new `windows.yml` step enables `camera-mf` — which no
other step does — so a dispatch against a real MSVC toolchain and the real SDK
headers *can* meet this adapter; but that workflow is **dispatch-only and has
never run**, so **this adapter has not met MSVC**. How to read that run is in
`docs/desktop-manual-checklist.md` §4.

**Both are `cfg`-gated and default-off** (`camera-v4l`, `camera-mf`), so the
default build's dependency graph is unchanged and neither appears in `ldd`. The
YUV conversions live once in `camera.rs` (`planar_yuv420_to_i420`,
`packed_yuyv_to_i420`, `nv12_to_i420`) and are tested with no device and no
feature, which is the only part of a camera backend this machine can execute.

**Compile-checked by a gate step, not by hope.** A feature-gated adapter that no
gate enables is dead code with a long half-life, so `scripts/gate.sh camera`
(and the matching `gate.ps1` step, in `gate-all`'s `all`) clippy-checks both —
Media Foundation only when the mingw target is installed, and it says so in the
receipt when it is not.

**UNVERIFIED, and extended for the operator.** `docs/desktop-manual-checklist.md`
§1 now names the exact command per platform (`examples/camera_probe.rs`, which
prints the negotiated size, how many pulls returned a frame, and whether the
luma range moved) and states what the adapter cannot do yet (no device picker —
it takes a path or an index). Nothing in either adapter has opened a device.

---

## Step 3 status (2026-11-23) — the echo canceller, decided by measurement

The directive's echo-canceller half: *"choose by MEASUREMENT on a synthetic echo
path (delay 50 to 200 ms, gain, noise): ERLE of at least 20 dB with no audible
near-end damage, or adopt a headset-only mode with a visible warning."* **A
pure-Rust canceller clears the bar on the synthetic path and is offered as an
*opt-in, experimental* canceller; the headset-only canceller stays the default and the
explicit "off" value, shown in the UI with a visible "echo cancellation off"
warning.**

- **The candidate** is `crate::aec::Nlms` (`crates/zoom-client-media/src/aec.rs`) —
  an NLMS filter with a **fast-attack double-talk detector** over the residual
  floor, plus a 100 ms hangover, so the near end is never learned into the filter.
  It builds with no system package, which is the directive's "without sudo" half.
- **The measurement** is `crates/zoom-client-media/examples/aec_measure.rs`. Across
  the 50–200 ms sweep it reads **ERLE 29–33 dB / preservation 27–31 dB** at noise sd
  0.002, and **21–24 dB / 21–24 dB** at the noisier sd 0.005; the headset-only
  control reads 0.0 dB. Receipt:
  [`perf/raw/m3-aec-2026-11-23.txt`](perf/raw/m3-aec-2026-11-23.txt); the numbers and
  the path parameters are in [ADR-0030](adr/0030-m3-codecs-and-send-path-budget.md)
  §"Decision — echo cancellation".
- **The apt stop-rule output is empty.** The pure-Rust candidate won, so the Step 1
  status' conditional package (`libwebrtc-audio-processing-dev`, or the autotools
  chain + `libclang-dev`) is **not** requested; nothing asks the operator for sudo.
- **UNVERIFIED:** the bar is cleared on a *synthetic* path — an exactly-known delay
  and a short tail — not a real acoustic loop, and WSLg's ~1 s output buffer (the
  note above) cannot represent one. **`Nlms` is UNVERIFIED on real acoustics** and
  ships *opt-in*: nothing claims echo *is* cancelled for it. Device behaviour stays
  UNVERIFIED at `docs/desktop-manual-checklist.md` §3 (rows 9–11). The canceller is
  aligned to the **play-to-capture delay measured in the device layer**, not to
  `mouth_to_ear_ms` (that is other people's-speech network latency); the send path
  estimates it by cross-correlation (`crate::aec::DelayEstimator`) — the wiring is
  part of the send path below.
