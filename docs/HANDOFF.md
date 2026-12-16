# Handoff — resume here after a restart

**Date:** 2026-11-23. **Tree:** `main`, everything in this handoff is committed
and pushed unless a line says otherwise. **M3 is GO (operator, 2026-11-23); do
not start M4.**

## Where the project is

Phase 1 is closed and M3 (the send path) has the operator's go. The LAN/phone
work was applied on this machine, its automated mirrored/LAN/TLS gates are
**accepted at `0589362`**, and the operator then **reverted** the LAN setup
(`lan-revert.ps1` + `wsl --shutdown`) — so the machine is back on NAT and the
**manual phone test was not run on hardware**. Items in flight, in this order:

1. **LAN preparation (done in the repo; applied on this machine 2026-11-23).**
   Option A of [`network/second-device.md`](network/second-device.md): WSL
   mirrored networking so a phone on the LAN can reach `openroomd`.
   - `scripts/lan-setup.ps1` — elevated, idempotent, `-WhatIf`. Backs up
     `.wslconfig`, adds `networkingMode=mirrored`, creates two narrow inbound
     rules (TCP 8443, UDP 7000) on **both** the Windows and Hyper-V firewalls
     (Private profile, LocalSubnet; `-AllowPlainHttp` adds TCP 8080), writes a
     git-ignored `openroomd.local.toml`.
   - `scripts/dev-cert.ps1` — re-issues the mkcert dev leaf with the LAN address
     in its SAN. No `-install`, no trust store.
   - `scripts/lan-verify.ps1` — non-elevated: `GET /api/mode` over HTTPS on the
     LAN address, checks the media port is bound, prints the advertised
     candidates.
   - `scripts/lan-revert.ps1` — elevated: removes exactly those rules and
     restores the `.wslconfig` backup.
   - `docs/network/lan-setup-howto.md` — the operator-facing runbook (read this
     first), including the phone side (Android Chrome flag, iOS `rootCA.pem`).
   - **Applied on this machine 2026-11-23 (Wi-Fi on Private at `172.20.10.3/28`),
     then REVERTED.** `lan-setup.ps1` (with `hostAddressLoopback`) and
     `dev-cert.ps1` were run; the operator then ran `lan-revert.ps1` +
     `wsl --shutdown`, so `.wslconfig` is back to `[wsl2] memory=10GB` +
     `[experimental] autoMemoryReclaim=gradual` (no `networkingMode`) and WSL is
     on **NAT** (`eth0` `172.19.217.76/20`). Two things the revert **left**, both
     the operator's to close: the standard firewall store still holds
     `OpenRoom LAN TCP 8443` and `OpenRoom LAN UDP 7000` (removal needs an elevated
     shell; the Hyper-V store is clear), and the dev leaf
     `%LOCALAPPDATA%\mkcert\openroom\dev.pem` still carries `172.20.10.3` in its SAN
     (a pre-LAN backup exists). `openroomd.local.toml` (git-ignored) still advertises
     `172.20.10.3:7000`.
   - **Gap 1, fixed — `hostAddressLoopback` (2026-11-23).** Mirrored mode alone is
     not enough for a browser **on this machine**. Without `hostAddressLoopback=true`
     (under `[experimental]`) WSL treats the host's own LAN address as local
     (`ip route get <lan>` -> `local ... dev lo`), so the SFU's media replies
     never leave WSL: `datagrams_in` stays 0, ICE stalls in `checking`, and every
     media spec times out a minute later pointing at the wrong layer.
     `lan-setup.ps1` now writes the key and `e2e.ps1` fails fast naming it
     (`ddc195a`, `1441550`).
   - **Gap 2, fixed — the publisher raced the seat (2026-11-23).** Under mirrored
     mode the WS handshake is slow enough (~300 ms) that `enterRoom`'s
     `media.publish` sent its offer *before* the socket attached. The server seats
     a credential only in `ws_handler`'s `attach`, so the second joiner's pub
     offer was refused `403 "not a member of this room"` and never retried: that
     person saw only themselves, and the host had nothing to subscribe to. The
     publisher now starts on `onOpen` (which *is* the seat), and
     `web/e2e/helpers.ts`'s `pidOf` waits for the eventually-consistent roster
     instead of reading once.
   - **Gate result:** `.\scripts\e2e.ps1` under mirrored mode is **30 passed, 6
     skipped, 0 failed** (57.1 s) — the six skips are the same opt-in and
     self-skipping specs as always, with `room.spec` now proving both sides encode
     *and* decode the other's video.

2. **Audio crackle (Part 2) — done, committed.** The receive path's click round
   shipped in five commits: `9e6b98b` (record every stage plus an offline
   reference), `e522c55` (the record-mode verdict; the ear harness now passes the
   budget gate it needs to join), `c593bd5`, `1507a7f`, `22fd139`. Evidence:
   [`perf/raw/`](perf/raw/), [`perf/raw/audio-clickfix-2026-11-22.md`](perf/raw/audio-clickfix-2026-11-22.md),
   [`audio-listening-checklist.md`](audio-listening-checklist.md).
   - **One claim is UNPROVEN.** The fixed default reads 743.6 events/min against
     the Test-1 clean default's 2,750.9/min — 3.7× lower — but every run so far
     replays the Chrome fake-mic fixture, which is ~3.7× smoother than a live
     mic, so it cannot be set against a live-mic count. The operator's live-mic
     capture is what settles it; the checklist has the exact run.

3. **Opus decoder conformance — done, committed.** `scripts/opus-conformance.sh`
   passes the RFC 8251 vectors 12/12, mono and stereo, against the official
   reference decodes
   ([`perf/raw/opus-conformance-2026-11-23.txt`](perf/raw/opus-conformance-2026-11-23.txt)).
   This is the check the record mode cannot make, because the record mode's
   offline reference *is* this decoder.

4. **M3 pre-flight — done; M3 is GO (2026-11-23).** The send-path candidates'
   build-time cost is measured and recorded in
   [`desktop-rust-inventory.md`](desktop-rust-inventory.md) — openh264 and
   opus-pure need no system package. Of the two candidates that would have
   needed one, the **camera adapter no longer does** (M3 Step 2, below), so the
   echo canceller is the only one left, and the directive decides it by
   measurement. The operator's "go" has arrived; ADR-0030 and the refreshed
   [`m3-plan.md`](m3-plan.md) are the first M3 artifacts.

5. **M3 Step 1 — done, `34ee8bb`.** ADR-0030: OpenH264 built from source for
   encode (Cisco's grant covers Cisco's *binary*, not a source build — stated,
   not resolved), `opus-pure` for Opus, the send path's budget inside the media
   thread's 1.0 core, and the stop rule armed by measurement before any code:
   **0.020 core** (camera-like) / **0.034 core** (worst-case noise), far under
   the 0.5-core line, so it does not fire.

6. **M3 Step 2 — done, `69fe5fd` + `ba9dcc9`.** The synthetic send sources
   (`CounterSource`, `ToneCapture`, `WavReplay`) behind the existing M2 traits,
   and both camera adapters, `cfg`-gated and **off by default**:
   - Linux: `camera_v4l.rs` speaks V4L2 through `libc` (open/ioctl/mmap) —
     **no crate, no package**, because `nokhwa`/`v4l` need `libclang-dev` and
     this host has no sudo. The struct layouts are measured against the
     machine's own `<linux/videodev2.h>` and asserted at compile time
     ([`perf/raw/m3-v4l2-abi-2026-11-23.txt`](perf/raw/m3-v4l2-abi-2026-11-23.txt)).
   - Windows: `camera_mf.rs` drives Media Foundation through the `windows` crate
     (a header projection, no `bindgen`); MF is part of Windows, so nothing is
     installed or shipped.
   - **The v4l2 adapter has not opened a device; `camera_mf` has.** v4l2 is
     compile-checked by `scripts/gate.sh camera`. `camera_mf` **met MSVC on
     2026-11-26** and opened this host's camera through its asynchronous reader
     (receipt [`perf/raw/windows-native-2026-11-26.txt`](perf/raw/windows-native-2026-11-26.txt));
     a moving scene and the NV12 path were not exercised. The `windows.yml` step
     that enables `camera-mf` is still prepared but **never dispatched**, so a
     clean CI runner has not run it. The device run is
     `docs/desktop-manual-checklist.md` §1, which now carries
     the exact command (`examples/camera_probe.rs`) and the two known limits.

7. **M3 echo-canceller measurement — done, `181ae16` + `a706073` (this is the
   canceller only; the send path that carries it is still open).** The canceller,
   decided by measurement and recorded in ADR-0030 §"Decision — echo cancellation".
   A
   pure-Rust NLMS (`crates/openroom-client-media/src/aec.rs`) with a fast-attack
   double-talk detector over the residual floor and a 100 ms hangover **clears
   the directive's bar**: across 50–200 ms, **ERLE 29–33 dB / preservation 27–31
   dB** at noise sd 0.002 and **21–24 / 21–24** at sd 0.005, with the headset-only
   control at 0.0 dB (receipt:
   [`perf/raw/m3-aec-2026-11-23.txt`](perf/raw/m3-aec-2026-11-23.txt); reproduce
   with `cargo run -p openroom-client-media --example aec_measure`). The candidate is
   **experimental and library-side at the time** — the shipped client then wired the
   headset-only `NoCanceller`. Since the Track 1B acceptance (2026-11-27) the
   default is the pure-Rust AEC3 (`OPENROOM_AEC` unset; `off`/`headset-only` opts back
   to `NoCanceller` with its dock warning).
   - **No package is requested.** The pure-Rust candidate won, so the Step 1
     conditional apt output (`libwebrtc-audio-processing-dev`, or the autotools
     chain + `libclang-dev`) is **not** taken — the operator is asked for nothing.
   - **UNVERIFIED on real acoustics:** the bar is on a *synthetic* path, not a real
     acoustic loop, and WSLg's ~1 s output buffer cannot represent one, so no text
     claims echo *is* cancelled for `Nlms`. Device behaviour is
     `docs/desktop-manual-checklist.md` §3 (rows 9–11), and it needs the send path
     to carry the canceller (still open below).
   - A `style(m3)` commit `f8af30c` rustfmt's the camera supervisor: `main`'s
     `gate fmt` was red when this host's WSL `stable` moved 1.99.1 → 1.100.0
     (rustfmt 1.10.0 → 1.11.0, import order and wrapping only, no behaviour).
     `rust-toolchain.toml` now pins **1.100.0** so a tool update cannot flip it.

## What changed in this pass (LAN)

- `http.advertise` accepts one address **or a list** (`openroomd` / `openroom-media`
  `spawn_multi`), so a deployment can advertise the LAN IP and `127.0.0.1`.
- `http.public_base_url` is new and optional; the invitation link (and QR) uses
  it when set, so a page opened on `localhost` still hands out a LAN link.
- `GET /api/mode` now also reports `media_advertise` and `public_base_url`.
- The share screen's "other devices cannot open this link" warning follows the
  **link's** host, not the page's.
- Share-screen items (ledger 1c-i/ii/iv/v): QR warning, local-only warning,
  masked passcode + reveal, CSPRNG passcode generator, clipboard fallback.

## Standing rules (unchanged)

- No history rewrite. Sensitive-pattern scan before every push.
- Never touch SAC, the trust store or `.wslconfig` from an agent session; never
  run `scripts/install-ca.ps1`; no `sudo`.
- Do not weaken an assertion without a logged reason. Never report a result you
  did not run. Every path in a report must exist.
- No E2EE/P2P claims. "Encrypted in transit" only.

## Next actions

1. **Done — the LAN round.** Applied, gated, and **reverted by the operator**
   (2026-11-23). Receipts: `perf/p1-gate.md` §8. The revert left two desktop-side
   items (elevated firewall-rule removal; the dev leaf's LAN SAN) — see
   `docs/phone-test-checklist.md`.
2. **Done — the host-side trial protocol (2026-11-23), accepted at `0589362`.**
   Every gate under mirrored mode was green: `e2e plain` **30 passed, 6 skipped,
   0 failed**; `-Audio -Repeat 3` **3 passed**; `-Drill -Repeat 3` **3 passed**
   (the drill flaky on plain loopback was 3/3 here); `-Tls` both halves **3
   passed** each; `-Lan` **1 passed**; the native-client meeting **1 passed**;
   `audio-latency-real.ps1` **PASS** (drift +0.130 s, click 14.8 % FS).
   `clientload` **passed** but read **1.029 / 0.974** cores, above the 0.819
   baseline — recorded in `perf/raw/`, cause unattributed (installed Chrome moved
   157 -> 158 and the media path is now mirrored). Receipts: `perf/p1-gate.md` §8.
3. Operator (deferred): the **phone test** in `docs/phone-test-checklist.md`. It
   was **not run on hardware**, and the LAN setup is reverted — re-apply Option A
   first. It is the one step nothing automated covers.
4. Operator: the live-mic ear round in `docs/audio-listening-checklist.md` (the
   record-mode section, `OPENROOM_RECORD=1`) — this is what settles the **UNPROVEN
   3.7×** claim above. *(The audio item is otherwise closed by decision: the
   default stays; `PULSE_LATENCY_MSEC=60` + `OPENROOM_AUDIO_JITTER=mean` is the optional
   low-latency profile.)*
5. **M3 — GO (operator, 2026-11-23).** Steps 1–3 are done: the codecs, the
   dependencies, the budget, the **echo-canceller measurement**, and the **audio
   send path** (capture → AEC (default AEC3 since the Track 1B acceptance;
   `OPENROOM_AEC=off`/`headset-only` opts back to `NoCanceller`, `OPENROOM_AEC=nlms` is the
   adaptive control) → Opus → RTP →
   the publisher, with mute/DTX, host-mute compliance in both modes **and the
   host's strict release route** (`POST /release`, rendered as *Allow {name} to
   speak* in the roster; it hands the mic's control back without opening the
   microphone — the guest unmutes himself), a visible dock control whose echo
   warning is **acknowledgeable**
   (*I'm on headphones* hides it for the meeting), the `-Native` real-Chrome smoke
   gate, device robustness and the
   unsafe inventory). Status detail: [`m3-plan.md`](m3-plan.md) §"Step 3 send-path
   status"; the operator's ear round is
   [`audio-listening-checklist.md`](audio-listening-checklist.md) §3f. The send path
   now reads the **device-layer** delay at open (the capture callback's
   `InputCallbackInfo` gap plus the output stream's `OutputCallbackInfo` buffer
   delay), feeds the playback mix back as the far-end reference, and tracks the
   live play-to-capture delay with `crate::aec::DelayEstimator` — reported per
   minute as `aec_dev_delay_ms` and `aec_est_delay_ms` — passing a settled
   estimate to the canceller. The shipped default is AEC3 (since the Track 1B
   acceptance, 2026-11-27); `OPENROOM_AEC=off`/`headset-only` opts back to `NoCanceller`,
   and the number is **not** `mouth_to_ear_ms`.
   The cancelled-package question is settled (no package).
6. **Step 4 — video simulcast, keyframe on PLI, the encode-cost governor
   (done in this pass, 2026-11-25).** A `zr-video-send` thread encodes the
   camera's frame into two H.264 simulcast layers (`q` 320x180 + `h` 640x360,
   ADR-0009) with the RIDs the SFU parses, under the encode-cost governor
   (shed `h`, then halve the rate; recover with hysteresis). An incoming RTCP
   PLI/FIR is folded into a shared mask the encoder thread reads and rate-limits
   (300 ms/layer), so the transport never touches a codec. The video queue is
   drained *after* the microphone's frame each pass, and at most two access units
   per pass (`VIDEO_AUS_PER_PASS`) — audio never waits behind an encode or a
   burst. `-Native` proves it end to end in real Chrome (video decode, the
   `q`<->`h` switch on a keyframe, camera-off isolation), with `OPENROOM_VIDEO=off` /
   `OPENROOM_PLI=off` negative controls. The IDR cadence is pinned to the stream start,
   a two-second intra period and PLI (`scene_change_detect` off, so no unsolicited
   IDR can be read as a PLI answer), and `OPENROOM_VIDEO_GOVERNOR=off` runs the send
   ungoverned for a full-cost measurement. Evidence: [`status-ledger.md`](status-ledger.md)
   §"Step 4 — video simulcast…". The Windows native bring-up was carried out on 2026-11-26: the MSVC toolchain
   built and ran `openroom-desktop.exe`, the WASAPI `audio_device` example and the
   Media Foundation `camera_probe` on this host
   ([receipt](perf/raw/windows-native-2026-11-26.txt); `system-changes.md` rows
   15–18 installed it). The operator's manual check — video visible in Chrome, camera
   toggle, clean leave — is the acceptance on top.