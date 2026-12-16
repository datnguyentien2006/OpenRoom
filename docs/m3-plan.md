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
  (`OPENROOM_AUDIO_LEAD_MS`), so the send path can query it rather than assume it. The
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
`IMFSourceReader` asking for `YUY2` then `NV12`. The reader is **asynchronous**
(`MF_SOURCE_READER_ASYNC_CALLBACK`), so a pull never blocks on a stalled device.
The `windows` 0.62 crate is a projection of the SDK headers, not a binding
generator: no `bindgen`, no `libclang`, and MF is part of Windows. On 2026-11-26
it **met MSVC** — compiled against the real SDK headers and, through
`examples/camera_probe.rs`, opened **this host's camera**: `YUY2` negotiated at
every size, samples delivered and converted. The device is slow and its picture
near-flat, so a moving scene and the **NV12** path are still unproven; the
receipt is
[`perf/raw/windows-native-2026-11-26.txt`](perf/raw/windows-native-2026-11-26.txt).
`windows.yml` remains dispatch-only and has never run; how to read it is in
`docs/desktop-manual-checklist.md` §4.

**Both are `cfg`-gated and default-off** (`camera-v4l`, `camera-mf`), so the
default build's dependency graph is unchanged and neither appears in `ldd`. The
YUV conversions live once in `camera.rs` (`planar_yuv420_to_i420`,
`packed_yuyv_to_i420`, `nv12_to_i420`) and are tested with no device and no
feature, which is the only part of a camera backend this machine can execute.

*(W2-L7, 2026-12-08: a third adapter and an orchestrator join these two — the
`dlopen`-bound PipeWire client (`crates/openroom-client-media/src/camera_pipewire.rs`,
feature `camera-pipewire`, x86_64 Linux only and off by default) and
`camera_backend.rs`, which prefers PipeWire and falls back to V4L2. Both are off
by default, so the default build's graph is unchanged and neither appears in
`ldd`. This machine still has no camera and no PipeWire daemon, so neither has
opened a device; the PipeWire client's pure pod-builder/parser parts do execute
here under unit test, so "the only part of a camera backend this machine can
execute" above is now the YUV conversions **and** that pod code.)*

*(W2-L8, 2026-12-08: the Linux **screen** share joins them in the same shape - a
`dlopen`-bound PipeWire client (`crates/openroom-client-media/src/screen_pipewire.rs`)
behind a default-off `screen-portal` feature, reached from the XDG Desktop Portal's
`ScreenCast` session (`screen_portal.rs`) over a hand-rolled D-Bus client
(`screen_dbus.rs`), with a pure chooser (`screen_backend.rs`). No crate, no
dev package: the same no-sudo constraint drives the hand-written D-Bus and the
`dlopen`. It is compile-checked and its pure halves are unit-tested here; this
venue has no portal, no compositor and no PipeWire daemon, so the live handshake
and a real share are UNVERIFIED and belong to
`docs/desktop-manual-checklist.md` §5.)*

**Compile-checked by a gate step, not by hope.** A feature-gated adapter that no
gate enables is dead code with a long half-life, so `scripts/gate.sh camera`
(and the matching `gate.ps1` step, in `gate-all`'s `all`) clippy-checks both —
Media Foundation only when the mingw target and its `dlltool` are installed, and
it says so in the receipt when either is not.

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
pure-Rust canceller clears the bar on the synthetic path and is an *experimental
library candidate* (at the time the shipped client wired `NoCanceller` and had no
switch); the headset-only canceller was the default and the explicit "off" value,
shown in the meeting dock with a visible "echo cancellation off — use headphones"
warning. Superseded by the Track 1B acceptance: AEC3 is the default since
2026-11-27.**

- **The candidate** is `crate::aec::Nlms` (`crates/openroom-client-media/src/aec.rs`) —
  an NLMS filter with a **fast-attack double-talk detector** over the residual
  floor, plus a 100 ms hangover, so the near end is never learned into the filter.
  It builds with no system package, which is the directive's "without sudo" half.
- **The measurement** is `crates/openroom-client-media/examples/aec_measure.rs`. Across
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
  nothing selects it in the shipped client: nothing claims echo *is* cancelled for
  it. Device behaviour stays
  UNVERIFIED at `docs/desktop-manual-checklist.md` §3 (rows 9–11). The canceller is
  aligned to the **play-to-capture delay measured in the device layer**, not to
  `mouth_to_ear_ms` (that is other people's-speech network latency); the send path
  estimates it by cross-correlation (`crate::aec::DelayEstimator`) — the wiring is
  part of the send path below.

---

## Step 3 send-path status (2026-11-23) — the audio send path, and what it can prove

The directive's send path is *"capture → AEC (default `NoCanceller` at the time;
AEC3 is the default since the Track 1B acceptance, 2026-11-27) → Opus encode
(config: bitrate, DTX off by default, FEC on, 20 ms frames) → RTP → the existing
publisher path"*, plus mute/DTX, host-mute compliance in both modes, a visible UI
state, a real-Chrome smoke gate, device robustness and the unsafe inventory. All
land (`5741360` + this pass).

- **The chain.** `crates/openroom-client-media/src/send.rs` (`SendPath`: capture ring →
  echo canceller → `opus-pure` encode → RTP samples) drives `publish.rs`'s `Sender`
  (called `AudioSender` in the desktop crate, where the name distinguishes it from
  the video subscriber) over `str0m`, the same SFU the web client and the receive
  path use. Capture reuses the M2 traits (`AudioCapture`) and the same WSLg input
  device the drill uses; `OPENROOM_PUBLISH=mic` opens it (`device::CpalCapture`), `tone`
  and `speech` are the synthetic sources.
- **Codec, stated.** `opus-pure` 0.2.3 (BSD-3, **empty `[dependencies]`**, no C, no
  FFI), its **encoder**; conformance is independent of our code — the RFC 8251
  vectors decode 12/12 against the official reference (`scripts/opus-conformance.sh`)
  and a *real Chrome (libopus)* decodes what this encoder produced (the smoke gate
  below). Config: **48 kHz, 20 ms, FEC on, DTX off, 32 kbit/s from config**
  (`EncodeConfig`); facts and the maturity caveat are in
  [ADR-0030](adr/0030-m3-codecs-and-send-path-budget.md) §"Decision — audio encode".
- **Mute and the silence/DTX policy.** Mute is decided **before** the canceller and
  the encoder: a muted frame is never encoded or sent (`SendStats::muted`), and the
  media clock still advances so an unmute resumes at the right instant
  (`send.rs` tests). DTX is **off**, so silence is still sent as full-rate frames —
  the receiver never sees a gap it would conceal — which is the policy the directive
  fixes and `audio.rs` documents.
- **Host-mute compliance, both modes.** The room socket's reader parses `ServerMsg`
  in `seat.rs` (`MicSignals`: the room's `mute_mode` and this client's `host_muted`)
  and the media loop folds only a **change** into the publisher's `MicPolicy`, so
  **strict** holds a host mute until the **host releases it** and **allow** lets a
  self-unmute spend it (`mic.rs`; the loop that folds the change is
  `crates/openroom-desktop/src/media.rs`). The strict release is a real route
  (`POST /api/rooms/{room_id}/release`, the mirror of `/mute`: same permission
  matrix), and it clears only the host flag: the mic stays down and the
  participant unmutes themselves, because the SFU gate follows `mic_muted` and
  a host must not open someone's microphone (ADR-0018's consent rule). The web
  roster renders it as the row's control, labelled `Allow {name} to speak` — a
  strict mute is not a dead end. The route is `dcee6de` ("the way out of a
  strict mute"); the consent semantics are `a92bd69`. Compliance is
  **reported**, not just
  applied: `Seat::outbox().set_mic_muted` sends `ClientMsg::MediaState` on a toggle
  (a channel the reader drains, so the media thread never blocks on the socket),
  because under allow mode the server releases its SFU audio gate for a host-muted
  publisher only on that message — without it the capture resumed while the SFU kept
  dropping every packet. The UI reads the send path's own `MicReply`: *Mute* while
  sending, *Unmute* while down, *Muted by host* (disabled, and drawn disabled) under
  a strict host mute; a subscribe-only meeting, and a meeting whose media thread has
  stopped, show no control.
- **The visible warning the directive asks for.** AEC3 is the default since the
  Track 1B acceptance (2026-11-27); under the explicit `OPENROOM_AEC=off`/`headset-only`
  opt-out (`NoCanceller`) the dock carries a red *"echo cancellation off — use
  headphones"* line whenever a microphone is live (`screens/meeting.rs`,
  `i18n.rs` `room.echoOff`). It is the directive's *"or adopt a headset-only mode
  with a visible warning"* arm, made visible rather than assumed. The participant
  can acknowledge it (`room.headphonesAck`, *"I'm on headphones"*), which hides the
  line for the rest of that meeting: the warning is a statement about the audio
  path, not a script aimed at someone who already listened. The acknowledgement is
  in memory only and is cleared on leave, so the next meeting warns again.
- **The smoke gate (a real Chrome).** `web/e2e/native-publish.spec.ts`, opt-in as
  `.\scripts\e2e.ps1 -Native` (`OPENROOM_NATIVE_PUBLISH=1`), starts `openroomd`, a real Chrome
  and the native client publishing the tone (and, with `OPENROOM_SPEECH_WAV`, a local
  speech WAV). It asserts, **from Chrome's `getStats`**, that inbound audio from the
  native client has `totalSamplesReceived` and `totalAudioEnergy` growing, no
  concealment storm, and that `packetsReceived` grew across the same window (the
  stream is still arriving, not stalled — `getStats` cannot speak to RTP order, so
  the spec does not) — and, independently, reads the received PCM back through **Web Audio** to confirm
  the tone's **440 Hz** pitch and level with no long silent gap. That second decode
  is a *conditional* assertion: a headless venue that hands the analyser silence
  (no audio device) makes the spec log the probe's reason and pass on the `getStats`
  evidence, so a green run on such a host is not a claim about the tone's sound. The
  harness touch (the `-Native` flag) is logged in `scripts/e2e.ps1`. The same file
  also drives the **consent round-trip** (ADR-0018) against the client's own socket:
  a host mute silences the far end, an allow room brings the native guest's voice
  back only on his own unmute, and a strict room keeps it down through the host's
  release until he unmutes. Those cases read the gate from `getStats` **packet
  arrival**, not the PCM probe (a headless venue's analyser is silent; see
  [`status-ledger.md`](status-ledger.md) §"The native consent round-trip"). The
  headless guest presses its own control through the
  measurement-only `OPENROOM_MIC_CONTROL` file driver (`crates/openroom-desktop/src/media.rs`),
  which sends the same `ClientMsg::MediaState` the dock's control does.
- **Device robustness.** `camera_supervisor.rs` runs capture on its own thread with
  a watchdog (`shutdown_timeout`), releases the device on camera-off (the capture is
  dropped, the handle closed, reopened on camera-on) and walks
  `Running → Lost → Retrying → Running` (or `→ Paused` after `max_attempts`)
  with a bounded backoff, fault-injected in
  its tests for *error once*, *error forever* and *flapping*.
- **Unsafe inventory.** `docs/rust-inventory.md` §4 holds every `unsafe` block by
  file with its invariant (58 occurrences across seven files: `camera_mf` 30,
  `record` 11, `camera_v4l` 9, `device` 4, `record_sigint` 2, plus one prose use
  each in `openroom-desktop/camera.rs` and `camera_supervisor.rs`); the v4l2 module
  `compile_error!`s off the one architecture whose ABI was measured.
- **UNVERIFIED, stated.** The AEC is UNVERIFIED on real acoustics and unused by the
  shipped client; the v4l2 adapter has never opened a device, and `camera_mf` has
  met MSVC and opened this host's slow camera but not proven a moving scene or
  the NV12 path; the
  send path has run end-to-end only on this host's loopback/mirrored venue, so the
  operator's **ear round** (`docs/audio-listening-checklist.md` §3f) is the
  acceptance for "it sounds right", not the tests. The host-mute rules were, until
  this pass, covered
  on both sides but not **together**: the client's message is unit-tested
  (`seat.rs`), the server's allow-mode self-unmute and the host's strict release by
  real ones
  (`openroom-http/tests/smoke.rs::an_allow_mode_room_lets_the_guest_take_their_mic_back`,
  `openroom-http/tests/smoke.rs::a_strict_room_and_the_host_release_route_let_the_guest_speak_again`),
  and the web path by `web/e2e/moderation.spec.ts` (mute, self-unmute, and the host
  release). They are now driven **together**: `web/e2e/native-publish.spec.ts` (the
  `-Native` gate) holds a host mute against the **client's own socket** to a real
  `openroomd` — the native guest is silenced by the host, an allow room restores his
  voice only on his own unmute, and a strict room keeps it down through the host's
  release until he unmutes himself. The headless guest presses that control through
  the measurement-only `OPENROOM_MIC_CONTROL` driver
  (`crates/openroom-desktop/src/media.rs`), which emits the same `ClientMsg::MediaState`
  the dock sends. The ear round's manual step therefore stands for "it *sounds*
  right" on real acoustics (join, have the host mute you, unmute yourself (allow) or
  be released (strict), and be heard again), not for the consent rule itself. The ear
  round's own file output
  lands outside the repo (`OPENROOM_RECORD_DIR=/tmp/openroom-ear-send`) and leaves nothing
  running.

## Step 4 status (2026-11-25) — video simulcast, keyframe on PLI, the encode-cost governor

Step 4 of the directive above ("Simulcast encode q (180p) and h (360p) … keyframe
on PLI (rate-limited); … Measure the encode cost") is **done in the tree**; the
operator's manual check is the acceptance on top. The full row-by-row evidence is
in [`status-ledger.md`](status-ledger.md) §"Step 4 — video simulcast…".

- **Codec.** The same **OpenH264** the decoder uses (`openh264` 0.9, OpenH264
  2.6.0 source, **BSD-2-Clause**, `openh264-sys2`/`cc`); **no new crate, no new
  `unsafe`** (`docs/desktop-rust-inventory.md` L53/L108). The patent note in
  ADR-0030 stands: Cisco's grant applies to Cisco's binaries, not a source build.
- **Layers and budget.** `q` 320x180 and `h` 640x360, one encoder each, scaled
  nearest-neighbour; `encode.rs`/`scale.rs`/`simulcast.rs`. Measured on this host
  with a synthetic camera: `q` **1.82 ms**, `h` **4.13 ms** against a 33.33 ms
  budget, governor `full`; client **2.455 cores / 224.9 MiB** (`docs/perf/raw/
  send-latency-under-video-2026-11-25T04-37-04-837Z.txt`). That is the *software*
  encode; the directive's "on lavapipe and on the hardware renderer" CPU rows are
  the receive side and were measured in the M2 round — this receipt adds the send
  cost on top.
- **The governor** is the shared budget the directive asks for: it sheds `h`,
  then halves the rate, keeping `q` and audio, and recovers with a longer
  hysteresis (`governor.rs`). `OPENROOM_VIDEO_GOVERNOR=off` runs the send ungoverned
  (both layers every frame), which a measurement run uses to read the full encode
  cost; the water marks are fractions of the frame budget measured on the
  *current* shape, so on a host where `q`-alone costs between the two marks the
  shed `h` does not come back — recorded as a known limit in
  [`status-ledger.md`](status-ledger.md) §"Stated plainly".
- **Keyframes.** The IDR cadence is the contract the SFU's layer switch and the
  PLI accounting read: the stream start, every two seconds, and a PLI. OpenH264's
  scene-cut detector is **off** (`encode.rs`) because its unsolicited IDRs were
  counted as PLI answers and fabricated the PLI→keyframe latency; the counter now
  records only a keyframe the request itself forced.
- **Proved end to end** in real Chrome (`-Native`): frames decoded at the real
  geometry and not black; the `q`<->`h` switch on a keyframe the publisher
  produced after the SFU's PLI; camera off stops video while audio stays live
  (`capture_overrun`/`rtp_dropped` 0) and on resumes. Negative controls
  `OPENROOM_VIDEO=off` and `OPENROOM_PLI=off` fail the right assertion. The media-level twin
  (no browser) is `crates/openroom-client-media/tests/send_video.rs`.
- **Not done here:** the hardware-encoder path — the 2.455 cores is the software
  encoder's cost on this host. (The Windows native port, noted as not done when
  this was written, was carried out on 2026-11-26: the desktop binary and the
  media probes built and ran under MSVC —
  [`perf/raw/windows-native-2026-11-26.txt`](perf/raw/windows-native-2026-11-26.txt).)

### Step 4 manual acceptance (2026-11-26) — Step 4 closed

The operator re-ran the manual check on the pushed `1a0cef8` and **accepted
Step 4**. The crackle under video is **gone at 0–80 % volume** (the defect-1 fix:
`capture_queue_ms_max=26` down from 66 ms, `frame_age_ms_max=28.8–36.5` down from
89.6 ms, `capture_overrun`/`rtp_dropped`/`encode_errors` all 0). The `q` <-> `h`
switch moved both ways with `HTTP 200 {"changed":1}`
(`640x360 -> 320x180 -> 640x360 -> 320x180`), `q_encode_ms_avg=0.72`, `h_encode_ms_avg=1.82`,
`pli_to_keyframe_ms_max=3.6 ms`, and the PLI invariant held across camera-off
(`pli_requests=5, pli_keyframes=4, pli_pending=1, pli_ignored=0`). Two
non-blocking observations are logged, not scoped into the Windows port: a
continuous low-level **hiss from the unprocessed microphone at 90–100 % volume**
(no NS/noise gate — the post-bring-up audio-polish backlog item in
[`status-ledger.md`](status-ledger.md)) and the WSLg felt delay
(`aec_dev_delay_ms=705–743`) that the native WASAPI port bypasses. Row-by-row:
[`status-ledger.md`](status-ledger.md) §"Step 4 manual re-test acceptance".
