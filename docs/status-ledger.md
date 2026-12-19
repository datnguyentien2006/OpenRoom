# Status ledger — closure task before M3 and the LAN setup

Reconstructed from the repo, `docs/` and `git log` on 2026-11-22. Status is
**done** only when a path in this tree proves it; anything I could not prove is
**not done** (or **UNVERIFIED** when it ran but left no receipt). The "commit"
column is the commit that carries the evidence, or `step 1` for this pass.

| # | Item | Status | Evidence | Commit |
|---|---|---|---|---|
| 0 | `openroom-ear/` ignored, never committed; scan rejects `*.wav`/`*.raw` and the path | done | `.gitignore`; `scripts/sensitive-scan.ps1`; `git rev-list --all -- openroom-ear` = 0 | 5003157 |
| 1a-i | TLS gate for the anonymous flow (`-Tls -Repeat 3`), current tree | done | both halves on `6310cc4`: accounts `-Tls -Repeat 3` **3 passed** (Secure+HttpOnly cookie stored, `/api/me` 200, wss roster 1) and anonymous `-Tls -AuthMode anonymous -Spec tls.spec.ts -Repeat 3` **3 passed** (secure context, `getUserMedia`, wss roster, no cookie); `scripts/e2e.ps1` gained `-AuthMode` because one server is one mode | step 7 |
| 1a-ii | `-Audio -Repeat 3`, current tree | done | `gate.ps1 -Full` on `571e98e`: e2e-audio **3 passed** (receipt `docs/perf/gate-latest.txt`) | step 8 |
| 1a-iii | `-Drill -Repeat 3`, current tree | done | `gate.ps1 -Full` on `571e98e`: e2e-drill **3 passed** on the WSL NAT venue, where the drill is flaky (`perf/p1-gate.md` §6: **4 of 6** over two invocations), not deterministic; at HEAD it fails **0 of 3** on WSL and passes 3/3 on native loopback, so `gate.ps1` now runs drill+plain on `-NativeServer` (receipt `perf/raw/gate-venue-native-2026-12-02.txt`) | step 8 |
| 1a-iv | `-Parity`, current tree | done | `gate.ps1 -Full` on `571e98e`: e2e-parity **4 passed** | step 8 |
| 1a-v | `-Audit` (axe), current tree | done | `gate.ps1 -Full` on `571e98e`: e2e-audit **13 passed** | step 8 |
| 1b-i | Clean-room audit re-run on current CSS/markup | done | `docs/ui/clean-room-audit.md` — REVIEW: 2 phrase-level, 5 colour, 0 identifier overlaps | step 1 |
| 1b-ii | `vi-review --check` | done | `docs/ui/vi-review.md`; `python scripts/gen-vi-review.py --check` rc=0 | step 1 |
| 1b-iii | QR encoder ADR: names, versions, licences, sizes | done | `docs/adr/0022-qr-encoding.md`; `web/package.json` (`qrcode-generator` 1.4.4 MIT, `jsqr` 1.4.0 Apache-2.0) | historic |
| 1b-iv | Bundle size vs the 150 KB gzip budget | done | 34.17 KB gzip total (index 4.6 + CSS 5.1 + JS 25.3), 22.8 % of budget | step 1 |
| 1c-i | Share-screen warnings: anyone with the QR can join; localhost/127.0.0.1/WSL-address warning | done | `web/src/screens/share.ts` (both warnings) + `web/src/net-info.ts` `isLocalOnlyHost`; `web/e2e/share.spec.ts` "the share screen warns that anyone with the code can join and that a loopback link is local-only" | 3edae3b |
| 1c-ii | Password masked by default with reveal | done | `web/src/screens/share.ts` (`MASK`, `revealed`, `b-pass-show`, `aria-pressed`) + `web/src/styles/components.css`; `share.spec.ts` "the passcode is masked by default, can be revealed, and can be generated" | 3edae3b |
| 1c-iii | Room-ID generator uses `crypto.getRandomValues` | done | `web/src/screens/welcome.ts` (`block()` seeds a `Uint32Array`) | historic |
| 1c-iv | Password generator | done | `web/src/screens/welcome.ts` (`b-pass-gen`, `crypto.getRandomValues`); `share.spec.ts` "the passcode is masked by default, can be revealed, and can be generated" | 3edae3b |
| 1c-v | Copy fallback | done | `web/src/clipboard.ts` (`copyText`/`selectText`, legacy `execCommand` path); `web/e2e/share.spec.ts` "copy falls back to a legacy execCommand when the clipboard API is absent" | 3edae3b |
| 1c-vi | `docs/phase1-manual-checklist.md` for the anonymous flow | not done | the checklist is the accounts flow only | — |
| 1d-i | `parity/index.html` with prototype/product diffs | done | `docs/ui/parity/index.html`; `docs/ui/parity.md` | historic |
| 1d-ii | ADR-0021 Accepted; ADR-0013 amended | done | `docs/adr/0021-rune-canvas-web-frontend.md`; `docs/adr/0013-ui-shell-typescript-native-dom.md` | historic |
| 1d-iii | `deny.toml` and the Rune clone cleaned | done | `deny.toml` ignores only `paste`/`ttf-parser`; `Cargo.toml` has `exclude = ["spikes"]` | historic |
| 1d-iv | `docs/rust-inventory.md` and README/architecture wording | done | `docs/rust-inventory.md` exists; no E2EE/P2P claim in `README.md` or `docs/architecture.md` | historic |
| 1e-i | Rate-limiter pruning with the 100,000-address test | done | `crates/openroom-http/src/ratelimit.rs` `a_hundred_thousand_addresses_leave_a_table_that_is_bounded_and_expires` | historic |
| 1e-ii | Capacity defaults: ~20, unlimited; large plan 100/30 h; both auth modes | done | `crates/openroomd/src/main.rs` asserts 20/0 and 100/108000; the gate runs both modes | historic |
| 1f-i | 30-minute churn run | done | `docs/perf/s6-load.md` §4.2; `docs/perf/raw/churn-30min-2026-11-22T09-51-11.json` (+`.jsonl`, `.load`) — 1326 sessions created and closed, stale routes 0, fds/threads restored | step 6 |
| 1f-ii | 1-room vs 2-rooms RSS | done | `docs/perf/s6-load.md` §4.2; `docs/perf/raw/rss-1room-2026-11-22T10-21-14.json` and `rss-2room-2026-11-22T10-31-18.json` - 213 MB vs 397 MB for 2× the streams | step 6 |
| 1g-i | Chat / raise-hand / reactions: status only | done (status) | not implemented; rendered disabled with the "not wired yet" badge in `web/src/screens/room.ts` | historic |
| 1h-i | `docs/m3-plan.md` exists (refresh in step 7a) | done | `docs/m3-plan.md` | historic |
| 1h-ii | `docs/m4-plan.md` exists | done | `docs/m4-plan.md` | historic |
| 1h-iii | `docs/project-memory.md` is canonical; what was merged | done | repo copy is a 7-line strict superset of the Downloads original (`openroom-proto`, the desktop-client bullet, S7/ADR-0021, Next-Step 4); 0 lines missing, nothing merged | step 1 |
| 1h-iv | `.github/workflows/windows.yml` is `workflow_dispatch`-only | done | `.github/workflows/windows.yml` — the `push`/`pull_request` triggers were removed | step 1 |
| 1h-v | `.github/workflows/windows.yml` is **not pushed** | not met | tracked at 10011de and present on `origin/main`; cannot be un-pushed without a history rewrite, which the standing rules forbid | 10011de |
| 1i-i | `docs/desktop-acceptance.md` | done | path exists | historic |
| 1i-ii | `docs/desktop-manual-checklist.md` | done | path exists | historic |
| 1i-iii | `docs/phone-test-checklist.md` | done | path exists | historic |
| 1i-iv | `docs/network/second-device.md` | done | path exists | historic |
| 1j | e2e `moderation.spec.ts` co-host race (was unlisted in every report) | done | 7/20 on d70e8b9, 9/20 on the pre-fix HEAD, 20/20 after; WS regression in `crates/openroom-http/tests/smoke.rs` (fails on the old fan-out); five plain runs green | step 3 |

**Counts: 35 rows — 32 done, 1 not done, 0 UNVERIFIED, 1 not met, 1 done (status).**
(Re-verified 2026-11-23: rows `1c-i`/`1c-ii`/`1c-iv`/`1c-v` moved to **done** on
the evidence of `3edae3b`, which shipped the share warnings, the mask/reveal
control, the passcode generator and the clipboard fallback.)

Open P0/P1: none. The single not-done row is `1c-vi` (a phase-1 anonymous-flow
manual checklist), **P2**; the `windows.yml` "not pushed" clause is a P2 history
fact, not an open defect: the workflow is dispatch-only, so it cannot run on its
own.

## The `e1ae89e` prerequisites check (2026-11-25) - Step 4 unlocked

The operator ran the gate-built `openroom-desktop` (`--version` = `e1ae89e`,
`[audio: audio-device]`), headphones on, NAT mode. The log lines below are the
operator's live output, quoted here; they are not a stored receipt.

| # | Check | Result | Evidence |
|---|---|---|---|
| P1 | 2-minute real WSLg mic -> Chrome ear check | first syllable clean = **y**; crackle/buzz = **n**; felt delay **~0.4-0.5 s** (down from 0.6-0.8 s, then 0.5-0.7 s) | operator ear check (this repo has no instrument for the absolute figure); live line `dev_delay_ms=23.2-23.9`, `dev_delay_p50_ms=25.0-25.7`, `dev_delay_p95_ms=37.1-37.8`, `capture_queue_ms_avg=8.5-8.7`, `frame_age_ms_avg=20.8`, `rtp_dropped=0`, `capture_overrun=0` |
| P2 | Camera F7/F8/F9 | camera off -> on and Leave exited cleanly = **y**; `OPENROOM_CAMERA=fault:once` logged `Opening -> Running (opens=1) -> Lost (opens=1, drops=1, lost=1, retries=1) -> Running (opens=2, frames=2)` in ~253 ms; Ctrl-C exited cleanly | `crates/openroom-desktop/src/camera.rs`; `docs/desktop-manual-checklist.md` section 1 |
| P3 | Host policy | **Smart App Control is OFF** on this Windows host (operator action), so native unsigned `.exe` execution is no longer blocked; the MSVC + Rust host prep is Item 3 of this pass | `docs/system-changes.md` row 14; `docs/project-memory.md` section 3 |
| P4 | Product target | **100 % Rust desktop for native Windows + Linux**; WSL2 stays the build/test venue until the native bring-up | `docs/project-memory.md` section 3; `.github/workflows/windows.yml` stays dispatch-only and claims no MSVC build until a real build runs |

Step 4 is **GO**. Item 1 closes the F2 `aec_dev_delay_ms` wiring defect,
records that the `-Tls` count never dropped (the `e1ae89e` receipt says 2
distinct tests x 3 = 6, with 3 auth-mode skips), and adds a gate-level
spec-count guard; the Windows toolchain host prep is Item 3.

## Step 4 — video simulcast, keyframe on PLI, the encode-cost governor (2026-11-25)

Reconstructed from the tree and this pass's commits on 2026-11-25. Step 4 is
**done** in the media crate and in `openroom-desktop`; the operator's manual check is
the acceptance on top of it. Encoder: the same **OpenH264** the decoder already
uses (`openh264` 0.9, OpenH264 2.6.0 source, **BSD-2-Clause**, built by
`openh264-sys2` with `cc`; already recorded in `docs/desktop-rust-inventory.md`
lines 53/108). **No new crate and no new `unsafe`** in that pass —
`encode.rs`/`scale.rs`/`governor.rs`/`simulcast.rs`/`video.rs` are safe Rust. The
inventory **now stands at 58 / 7 files** (`docs/rust-inventory.md` §4): the
2026-11-26 cross-platform work (the unix self-pipe / Windows console interruption
guards and the asynchronous MF reader) added `unsafe` blocks.

| # | Item | Status | Evidence | Commit |
|---|---|---|---|---|
| S4a | Pure-Rust video send pipeline wired to `CameraSupervisor`: encode and publish two H.264 simulcast layers (`q` 320x180 + `h` 640x360) with RIDs the SFU parses; synthetic/camera sources; camera off/on (F7) without breaking audio or leaking encoders; audio strictly isolated on `zr-audio-send` | done | `crates/openroom-client-media/src/{encode,scale,simulcast}.rs` + `lib.rs`; `crates/openroom-desktop/src/video.rs` (`zr-video-send`) + `media.rs`; the video queue is drained *after* the microphone's frame each pass and capped at two access units (`VIDEO_AUS_PER_PASS`, `media.rs`) — property test `a_video_backlog_is_never_written_ahead_of_the_microphone` and the bound test `a_video_burst_cannot_lengthen_an_audio_pass` (`media.rs`); `video.rs` tests `both_layers_are_encoded_and_sent_from_the_camera`, `camera_off_stops_the_packets_and_on_resumes_them`. The layers' bitrate limits are a config value (`simulcast::VideoConfig`, `Default` 180/600 kbit/s — the video analogue of `audio::EncodeConfig`, the directive's "bitrate limits from config"); the send can run with the shedding governor disabled (`Simulcast::ungoverned`, `OPENROOM_VIDEO_GOVERNOR=off`) for a run that wants both layers' cost on every frame | 8c31b4a / 2980672 |
| S4b | Keyframe on PLI: incoming RTCP PLI/FIR forces an immediate IDR on the named rid, rate-limited so a storm cannot saturate CPU/bandwidth; bounded latency proven by tests | done | `publish.rs` `RtcEvent::KeyframeRequest` folds the request into a shared two-bit mask; `video.rs` takes it with `swap(0)` and passes it through `KeyframeDebounce` (300 ms per layer); `simulcast.rs` tests `a_forced_keyframe_reaches_the_named_layer_only`, `a_keyframe_request_is_admitted_once_per_interval`; `video.rs` `a_keyframe_request_forces_an_idr_within_a_bounded_latency` (< 1 s). The encoder pins the IDR cadence to the stream start plus a two-second intra period (`encode.rs` `the_idr_cadence_is_the_stream_start_and_two_seconds`; `scene_change_detect` is **off**, so OpenH264's unsolicited scene-cut IDRs — which tripped every ~40 frames on the synthetic counter — cannot be mistaken for a PLI answer), and the PLI→keyframe counter records only a keyframe the request itself forced (`forced_now & layer.bit()`) | 8c31b4a / 2980672 |
| S4c | Encode-cost governor: measure per-frame encode cost vs the frame budget; step down gracefully under overload (shed `h`, then halve the rate, keeping `q` and audio) and recover with hysteresis; deterministic tests prove overload → step-down → recovery with no oscillation | done | `crates/openroom-client-media/src/governor.rs` — `EncodeGovernor`, water marks 0.75/0.35, `DEMOTE_AFTER` 8 / `PROMOTE_AFTER` 45; tests `sustained_overrun_sheds_the_high_layer_and_keeps_the_low_at_full_rate`, `continued_overrun_halves_the_frame_rate_but_never_silences_the_low_layer`, `headroom_restores_the_layers_with_a_longer_hysteresis_than_the_step_down`, `a_load_between_the_water_marks_does_not_oscillate`, `a_single_slow_frame_does_not_move_the_decision` | 8c31b4a |
| S4d | End-to-end `-Native` with real Chrome (NAT): Chrome decodes the native video (real geometry, non-black); `h`<->`q` switch + PLI keyframe recovery end-to-end; camera-off stops video while audio stays live (`rtp_dropped`/`capture_overrun` 0) and on resumes; **at least one negative control** proving the spec fails when video RTP or PLI handling is disabled | done | `web/e2e/native-publish.spec.ts` three new cases (`a real Chrome decodes the native client's published video...`, `the host's layer switch moves Chrome between q and h, on a keyframe`, `camera off stops the video while the audio keeps flowing, and on resumes it`); negative controls `OPENROOM_VIDEO=off` + `OPENROOM_NATIVE_VIDEO_NEGATIVE=1` (no frames, no picture) and `OPENROOM_PLI=off` (mask fills, no IDR). Media-level half with no browser: `crates/openroom-client-media/tests/send_video.rs` against the real SFU | eed435d / 9aa0316 |
| S4e | Perf receipts under `docs/perf/raw/`: H.264 encode ms/frame for `q`/`h`, total CPU/RSS, PLI-to-keyframe latency, and `-SendLatency` while simulcast is active proving no audio regression; encoder crate/version/licence/`unsafe` recorded | done | `docs/perf/raw/send-latency-under-video-2026-11-25T04-37-04-837Z.txt` — `q` 1.82 ms / `h` 4.13 ms vs a 33.33 ms budget, governor `full`, **2.455 cores / 224.9 MiB**, `capture_overrun`/`rtp_dropped`/`encode_errors` **0**, summed audio hops ≈ 95 ms; analysis in `docs/perf/send-latency.md` §"Under video load (Step 4)" and the raw-series index; encoder recorded in `docs/desktop-rust-inventory.md` L53/L108 | 1743a83 |
| I3 | Windows host prep for the native port (**carried out 2026-11-26**): `1.100.0-x86_64-pc-windows-msvc` toolchain, VS 2022 Build Tools (VCTools), Windows SDK 10.0.26100.0 installed; a real trivial-`.exe` smoke check, then the product built and ran | done | rows 15-18 in `docs/system-changes.md`; `vcvars_rc=0`, `cl.exe` 19.44.35230, `link.exe` 14.44.35230.0, `rustc 1.100.0`, `build_rc=0`, `run_rc=0` (the prep pass). The product followed: `openroom-desktop.exe` (16.0 MB, `audio-device,camera-mf`) built, answered `--version`, and the `audio_device`/`camera_probe` examples opened this host's real WASAPI devices and camera — receipt `docs/perf/raw/windows-native-2026-11-26.txt` | this pass |

**Counts: 6 rows — 6 done, 0 partial, 0 not done.** Open P0/P1: none.

**Stated plainly.** The Rust-side evidence is green (no new `unsafe`, the encoder
is reused, every test above passed in this pass's `cargo test`). Three numbers
carry caveats a report must not hide: the `-SendLatency` receipt's
`pli_to_keyframe_ms_max=1610.7` is the **startup first-picture PLI**, not the
steady-state switch (that bound is the `-Native` case); `queue_dropped=28` is the
bounded video queue shedding a stale frame, by design; and the client's **2.455
cores** is the *software* H.264 encode of both layers at 30 fps on a synthetic
camera — the native port and a hardware encoder are where that would come down.
One known limit of the governor, found while making the wire-path tests
deterministic: the promote edge is a fraction of the frame budget measured on the
**reduced** send (`LOW_WATER` 0.35), so a host where `q`-alone encodes in 35–75 %
of the budget sits in the dead band once `h` is shed and does not restore it (a
debug build's `q` cost sits inside that dead band of the 33.33 ms budget). That
is conservative, not broken — the measured venue's full send is 18 % of budget,
well inside the promote band — and it is why the media and desktop wire-path
tests build the send with `Simulcast::ungoverned` / `governed: false`, the
shedding staying proven by the governor's own unit tests.

### Honesty lists, one line each

- **Verified:** the Rust gate in both auth modes (the live counts are in the rolling receipt `docs/perf/gate-latest.txt`; this line deliberately does not pin a number that the next gate run renames), the video encode/PLI/governor unit tests, the media wire-path suite, and the perf receipt `docs/perf/raw/send-latency-under-video-2026-11-25T04-37-04-837Z.txt` — each produced by a command run in this pass.
- **Unverified / Mock:** the video is a **synthetic camera counter** (`OPENROOM_CAMERA=synthetic`), not a real webcam; the CPU/RSS is the **software** H.264 encode of both layers; the microphone → WSLg and Chrome → speaker legs of the latency sum are **UNMEASURED** (not reachable from inside WSL).
- **Not done / Blocked:** no hardware encoder is built. **The Windows native port was carried out on 2026-11-26** — the MSVC toolchain that the previous pass installed and smoke-checked (`docs/system-changes.md` rows 15–19, receipt `docs/perf/raw/msvc-openh264-probe-2026-11-25.txt`) built and ran `openroom-desktop.exe`, the WASAPI `audio_device` example and the Media Foundation `camera_probe` on this host; receipt `docs/perf/raw/windows-native-2026-11-26.txt`. A joined meeting (rows 12–13 and 15–20; row 14 is verified for the device path only) and the hardware encoder remain unrun.

The operator's manual check (video visible in Chrome, camera toggle, clean leave)
was the acceptance on top, exactly as the ear round was for audio. It was
**accepted on `1a0cef8`** (2026-11-26) — see the next section.

## Step 4 manual re-test acceptance on `1a0cef8` (2026-11-26) — Step 4 closed

The operator re-ran the Step 4 manual check on the pushed `1a0cef8`
(headphones on, NAT mode). The lines below are the operator's own report; they
are not a stored receipt, and the felt delay is the ear, not an instrument.

| # | Check | Result |
|---|---|---|
| A1 | Audio under video (the Step 4 defect-1 symptom) | **crackling/popping gone at 0–80 % volume.** Live send lines: `capture_queue_ms_max=26` (down from 66 ms), `frame_age_ms_max=28.8–36.5` (down from 89.6 ms), `dev_delay_p95_ms=30.6–31.0`, `capture_overrun=0`, `rtp_dropped=0`, `encode_errors=0` |
| A2 | `q` <-> `h` host switch, both directions | `HTTP 200 {"changed":1}` on every call: `sw("q") 640x360 -> 320x180`, `sw("h") 320x180 -> 640x360`, `sw("q") 640x360 -> 320x180`; `q_encode_ms_avg=0.72`, `h_encode_ms_avg=1.82`, `pli_to_keyframe_ms_max=3.6 ms` |
| A3 | PLI invariant across camera off | held: `pli_requests=5, pli_keyframes=4, pli_pending=1, pli_ignored=0` (defect 2's fix, `2170002`) |

Step 4 is **accepted** and closed. The two non-blocking observations the operator
logged are recorded as items below, not folded into this step.

### Post-bring-up audio-polish backlog (from the `1a0cef8` re-test)

| # | Observation | Classification | Owner |
|---|---|---|---|
| AP1 | At **90–100 % headphone volume** a continuous low-level **hiss** ("xì xì") is audible — not popping. Likely the unprocessed microphone noise floor: the client has **no noise suppression and no noise gate**. | **audio polish, post-Windows-bring-up.** Not a Step 4 defect (the crackle is gone) and deliberately **not** scoped into the Windows bring-up turn, which is a port, not a DSP change. | after the native Windows port |
| AP2 | Felt WSLg delay **0.5–0.6 s**, `aec_dev_delay_ms=705–743` (`cap 24.7 + out 680–719`), WSLg output `xruns` climbing `25 -> 40` (`resyncs=0, errors=0`). | the WSLg RDP audio bridge itself, **which the native Windows port bypasses** via WASAPI. Recorded for comparison; the native receipt is the answer. | native Windows port (this pass) |

## Windows loopback SFU flake (2026-11-26) — diagnosed, one leak fixed, one wedge left

While the native port was being brought up, `openroom-client-media`'s loopback SFU
suite (`crates/openroom-client-media/tests/receive.rs`, six tests, single-threaded)
was found to fail intermittently on native Windows under MSVC. Diagnosis receipt:
`docs/perf/raw/windows-loopback-dtls-2026-11-26.txt`.

| # | Item | Status | Evidence |
|---|---|---|---|
| W1 | The rate, by DTLS/SRTP provider (20 runs each, back to back on one idle host) | measured | `str0m-wincrypto` **14/20** failing runs (21 failing tests) vs `str0m-rust-crypto` **5/20** (5 tests) — so the Windows provider is worse without being the whole cause |
| W2 | The failure mechanism | diagnosed | a captured run reaches ICE **Completed** and never DTLS-`Connected`; `str0m-wincrypto`'s handshake match has a fatal catch-all (any status but `SEC_E_OK`/`SEC_I_*` sets a **permanent** `Failed`) and its `handle_timeout` is a no-op, so the wedged handshake never retransmits or recovers |
| W3 | The SFU media thread never exited on `MediaHandle` drop | **fixed** | the `media_loop` drain now returns on `TryRecvError::Disconnected`; the leak was a thread + `SO_REUSEADDR` socket per finished test, proven by an SFU from a finished test logging indefinitely |
| W4 | Per-datagram error tolerance, both ends | **changed** | the SFU and the client now treat `Packet` and `Dtls` alike (`is_bad_datagram` in `crates/openroom-media/src/sfu.rs`, `is_per_packet_error` in `crates/openroom-client-media/src/lib.rs`) instead of the SFU budgeting `Packet` only and the client ending on any error (`Net` is dropped by the `DatagramRecv` conversion before `handle_input`, so it is not in either set) |
| W5 | The DTLS wedge itself | **not fixed** | it is a `str0m-wincrypto` limitation; nothing callable from this repository can revive a `Failed` provider, so the suite **remains non-deterministic on Windows** at the W1 rate. Not a gate step: `scripts/gate.ps1` runs in WSL and the Windows runs here are manual |

Not diagnosed: the **372-vs-400** byte video failure mode (a relayed keyframe
access unit 28 bytes short of the publisher's — exactly the SPS 19 + PPS 9 the
publisher prepends) is recorded in the receipt, not explained.

## Two pre-existing test flakes found in `eb1ec28` verification (2026-11-26) — recorded, no code change

Verifying the pushed `eb1ec28` (a native Windows MSVC release build and the full
`gate.ps1 -Full`) surfaced two intermittent failures. The commit does not alter
either assertion (`git diff eb1ec28^ eb1ec28 --
crates/openroom-client-media/tests/send_video.rs crates/openroom-desktop/src/media.rs`
is empty). Whether it changes either failure's likelihood is **not
established** — the commit does change production code in F1's delivery path
(W4's per-datagram tolerance; see below). They are recorded here so a later red
gate is not read as a regression. Both assertions are deliberately left as they
are — widening either bound would hide the latency behaviour under question —
and the `send_video` late-delivery question is scheduled for its own
investigation. These are in-pass measurements with no stored receipt: the two
test commands are given so those rates can be reproduced, but the standalone
probe, the repeat loops and the two `gate.ps1 -Full` runs leave no command or
file here.

| # | Item | Status | Evidence |
|---|---|---|---|
| F1 | `send_video::stopping_video_stops_the_packets_and_resuming_opens_a_fresh_keyframe` — the 500 ms quiet window after camera-off. **~5 %, Linux/WSL, gate-affecting** | measured | The first `gate.ps1 -Full` on `eb1ec28` failed only `test-accounts` (`rc=101`, 311 passed + 1 failed): the quiet-window assertion in `crates/openroom-client-media/tests/send_video.rs` (line 470 at `eb1ec28`, `:471` in the current tree) panicked with `camera-off still forwarded 22 video packets in a quiet window`. Reproduced once in ten isolated WSL runs (`cargo test -p openroom-client-media --test send_video stopping_video_stops_the_packets_and_resuming_opens_a_fresh_keyframe -- --exact`), then 0/30 on the same idle host — 2 failures in 41 observed runs. The re-run of `gate.ps1 -Full` passed with both auth modes at **547/547**. The publisher is excluded as the source: the test never calls `write_video` while the camera is off and `Sender::pump` only flushes RTC (`publish.rs`), so the burst is a late SFU/subscriber delivery into the window, not a camera-off leak |
| F2 | `media::tests::a_hung_camera_pull_never_stalls_or_drops_the_audio_send` — the `gap < 60 ms` bound. **23/30, Windows-only, not a gate step** | measured | On native Windows MSVC, **23 of 30** isolated runs (`cargo test -p openroom-desktop --features audio-device --target x86_64-pc-windows-msvc --bin openroom-desktop -- --exact media::tests::a_hung_camera_pull_never_stalls_or_drops_the_audio_send`) panicked **only** at the last assertion, `media.rs:2213` then — `:2241` after this pass's additions — (`gap < Duration::from_millis(60)`), at 61.3–99.2 ms. Every other assertion in that test passed — `during >= 5`, `Shutdown::TimedOut`, `shutdown < 400 ms`, `after >= during + 8`, `sent >= after`, `capture_overrun == 0`, `encode_errors == 0`, `frames >= 20`, `served > 0` — so no audio was dropped and the sink kept receiving; the only failed check is the 60 ms gap bound itself. A standalone probe issuing one blocking `recv_timeout(Duration::from_millis(1))` per pass — the send loop's `SEND_TICK` wake-up (`media.rs:614` then, `:621` now) — measured `max` 10–17 ms over five 600 ms runs with **0** gaps ≥ 60 ms, suggesting Windows' ~10 ms timer granularity rather than a real audio stall — though that reading was the probe's, not the failing runs', and it was **refuted** once the resolution was raised (next section). The Linux gate runs the same 110 desktop tests green |

Not established, and left open on purpose: (F1) that the 22 late packets are a
single 640×360 keyframe access unit, and whether W4's per-datagram tolerance
widens the delivery window; (F2) the cause — the timer-granularity reading just
given was itself refuted when the timer resolution was raised in the next
section (F2 did not move). No assertion was changed.

## Windows-native defect pass (2026-11-26) — four defects fixed; the timer change does not fix F2

The native Windows/MSVC bring-up surfaced four defects: a crackling microphone,
a camera that reported only a faceless "could not open" while another process
held it, a `dev_delay_ms` of zero from the audio backend, and a `localhost` join
that failed against a server bound to IPv4 only. All four are fixed in this
tree, with the change named per row and the backing test named where one exists.
This pass also raised the process timer resolution to 1 ms; that narrowed the
audio send loop's period but, measured, did **not** make the `F2` max-gap bound
hold (last paragraph).

| # | Item | Status | Evidence |
|---|---|---|---|
| N1 | Microphone crackle: the capture/mixer thread ran at default priority | **fixed** | `crates/openroom-client-media/src/device.rs` asks the OS for realtime once, on the audio callbacks' first invocation — MMCSS `"Pro Audio"` via `avrt.dll` on Windows (`AvSetMmThreadCharacteristicsW`, the handle reverted on the thread that took it) — and reports granted/refused on the `audio-rt-report` startup line (`realtime_summary`, `realtime_granted_line`, `realtime_refused_line`). The FFI and its `unsafe` justification are in `docs/rust-inventory.md`. No unit test: it is a live OS scheduling call |
| N2 | Camera "busy" surfaced only as an unlabelled open failure | **fixed** | `crates/openroom-client-media/src/camera_mf.rs` wraps every open step with its call name and raw `HRESULT` (`step`), and `describe_open_error` names `E_ACCESSDENIED` (`0x80070005`) and `MF_E_VIDEO_RECORDING_DEVICE_IN_USE` (`0xC00D3704`) as "another application is using the camera". The supervisor keeps the sentence in `last_error()` and the desktop logs it on the `camera state changed` line. No unit test: `describe_open_error` is Windows-only |
| N3 | Camera reopen storm after a success-then-immediate-close | **fixed** | `crates/openroom-client-media/src/camera_supervisor.rs` resets the backoff only after a *delivered frame from a still-open device*; a `Some(frame)` + `is_open() == false` pull no longer resets it. Tests `an_open_that_succeeds_but_never_yields_a_frame_backs_off` and `a_frame_from_a_device_that_then_reports_closed_does_not_reset_the_backoff` |
| N4 | `dev_delay_ms = 0` from a backend with no capture timestamp | **fixed** | `crates/openroom-client-media/src/device.rs` falls back to one device period when the backend reports none (`capture_delay_us_effective`, `capture_period_us`), and `capture_delay_is_backend` lets the send log say whether the figure is measured or a floor. Test `the_capture_delay_falls_back_to_one_period_when_the_backend_reports_none` |
| N5 | `localhost` join refused when the server bound IPv4 only | **fixed** | `crates/openroom-client-core/src/http.rs` tries every resolved address in order (`connect_any`) instead of only the first; `crates/openroom-desktop/src/media.rs`'s `route` prefers the IPv4 address when a name resolves to both (an IPv6-only host still gets IPv6). Tests `a_dead_first_address_falls_through_to_the_live_one`, `every_dead_address_is_reported_not_just_the_first`, `localhost_reaches_a_server_bound_to_ipv4_only` |
| N6 | Process timer resolution left at Windows' 15.6 ms tick | **changed** | new `crates/openroom-desktop/src/win_timer.rs` (`timeBeginPeriod(1)` behind a process-lifetime `OnceLock`, no-op off Windows) is installed in `crates/openroom-desktop/src/main.rs` at startup and at the top of `send_pass` (`media.rs:617`). It makes the send loop's 1 ms wake and the camera's 5 ms poll real. **It does not fix F2** — see the last paragraph |

Verification on the frozen tree:

- **WSL** (`Ubuntu-24.04`): `cargo fmt --all --check` rc 0; `cargo clippy --workspace --all-targets -- -D warnings` rc 0; `cargo clippy -p openroom-client-media --all-targets --features camera-v4l -- -D warnings` rc 0; `cargo test -p openroom-client-media --lib camera_supervisor` **13/13**; `cargo test -p openroom-desktop --bin openroom-desktop` **111/111**; `cargo test -p openroom-client-core --lib` **33/33**.
- **Native Windows MSVC** (`rustup run 1.100.0-x86_64-pc-windows-msvc`): `cargo clippy` with `-D warnings` for `openroom-client-media` (`camera-mf`, and `audio-device,camera-mf`) and `openroom-desktop` (`audio-device`) — all rc 0. This is what caught two `///`-documented `unsafe extern` blocks in `device.rs` that the WSL gate never compiles (`#[cfg(windows)]`); both were converted to plain `//` comments.

**F2 re-measured after N6, and it did not move.** Isolated MSVC runs of
`a_hung_camera_pull_never_stalls_or_drops_the_audio_send` failed **13 of 20**,
panicking only at the max-gap assertion (`media.rs:2241`) with parsed gaps of
**60.1–181.0 ms** — the same failure as before the change, and far past the
15.6 ms tick N6 raises. So the "~10 ms timer granularity" reading in the flakes
section above is **refuted**; the cause of that test's Windows-only max-gap
failure is still unidentified, and both assertions are unchanged. The same batch
showed the `send_video` loopback pair failing heavily on MSVC — `stopping_video...`
**8/10** (`send_video.rs:415` / `:498`) and
`a_native_publisher_sends_two_simulcast_layers...` **4/10** (`send_video.rs:267`).
That is consistent with the loopback-SFU DTLS wedge recorded above (W1–W5: a
handshake that never reaches DTLS-`Connected` carries no media), which would
leave a subscriber with nothing to decode; it is **not proven** for these runs
(no DTLS trace was captured), and this pass touches neither `send_video` nor the
SFU.

## Windows-native audio round (2026-11-26) — the send loop joins MMCSS; camera error surfaced

The operator's re-test on `be37b58` still heard a continuous "xè xè" buzz and a
~0.4–0.5 s delay through Chrome's playout while `openroom-desktop.exe` owned the real
WASAPI mic. Diagnosis and the change are in
`docs/perf/raw/windows-native-audio-2026-11-26.txt`. In short: a local probe
(`crates/openroom-client-media/examples/capture_diag.rs`) on the product's own capture
path drains it on cadence and the device ring drops **0** samples with the backlog
never past **10 ms**, so the register/queue/downmix/Opus setup is not the fault;
and the native in-meeting 1B run now shows the meeting line's
`capture_queue_ms_max=170` is the **pre-connect startup** — the connected-only
peak is **20–30 ms** — so the send loop, not the device, is where a whole ring
period went missing. It was an
ordinary-priority thread, unlike the capture callback (N1), competing with the
tile render and the H.264 encode on the same cores.

| # | Item | Status | Evidence |
|---|---|---|---|
| A1 | Audio send loop starved on Windows MSVC (ring saturates, RTP bursts) | **fixed; accepted live on `1b762cc`** | `crates/openroom-desktop/src/win_timer.rs` `enter_pro_audio()` registers the thread with MMCSS "Pro Audio"; `media.rs`'s `send_worker` holds the guard for the loop's life and logs `mmcss_pro_audio=`. Tests `win_timer::tests::a_pro_audio_grant_or_a_refusal_is_survivable`, `pro_audio_registration_is_balanced`. The native 1B runs (`send-latency-native-before`, `-after-long`, `-after2`) all read clean (`packetsLost=0`; concealment events 1, 1, then 0), so those receipts alone did not prove the live buzz removed — the operator's `1b762cc` run hears it gone at 0–80 % volume (acceptance section below); receipt §5–§6 |
| A2 | The 170 ms peak could be pre-connect startup, and device-ring drops were invisible | **instrumented, read** | `SendStats::{device_dropped, capture_queue_ms_max_connected}`, `SendPath::set_connected`, `AudioCapture::dropped_samples`; the send line prints `dev_dropped=` and `capture_queue_ms_max_connected=`. Tests `device::tests::a_producer_that_outruns_the_reader_drops_the_oldest_and_counts_them`, `device::tests::the_discard_count_shrinks_when_the_consumer_frees_a_slot`, `send::tests::a_pre_connect_capture_burst_does_not_set_the_connected_peak`. Both native AFTER runs read `capture_queue_ms_max=170` (since open) against `capture_queue_ms_max_connected=20–30`, and `dev_dropped` (`179456` / `185216`) identical on both minute lines — all startup, none at runtime |
| A3 | Busy camera reached only the log | **fixed** | `CameraReply.last_error` carries `CameraSupervisor::last_error()`; `crates/openroom-desktop/src/screens/meeting.rs` draws `room.camError` (VI+EN) while the camera is `Lost`/`Retrying`/`Paused` and clears it on `Running`/`Off`. Test `uitest::the_dock_shows_the_camera_error_and_clears_it_when_the_camera_runs` |

Verification this pass (native Windows MSVC, `1.100.0-x86_64-pc-windows-msvc`):
`cargo clippy --all-targets -- -D warnings` rc 0 for `openroom-client-media`
(`audio-device,camera-mf`, incl. the new `capture_diag` example) and
`openroom-desktop` (`audio-device,camera-mf`); `cargo test` — `openroom-media --lib`
**12/12**, `openroom-client-media --lib` **227/227**, `openroom-desktop --bin
openroom-desktop` **115/115**. The in-meeting 1B capture now runs on the native client (receipt §5):
the three native runs read clean (`packetsLost=0`; one concealment event, one, then zero), so A1
is the change the evidence points at, **not** one proven to remove the live buzz,
and the delay is not shown to be a native regression — the earlier WSLg ear report
of 600–800 ms is about `a792265` (`web/e2e/send-latency.spec.ts` header names it),
and the ledger's own `1a0cef8` row (AP2) recorded that round's felt WSLg delay as
0.5–0.6 s; both are at least the 0.4–0.5 s heard here. The connected-only counter
and the `mmcss_pro_audio=` line are what the operator's re-test reads. The
`OPENROOM_CLIENT_OS=native` branch now proves its own publisher too: `scripts/e2e.ps1`
requires the Windows `openroom-desktop.exe`'s `--version` SHA to equal HEAD and its
line to carry the `audio-device` marker (`[audio: audio-device, ...]`), and
HEAD-checks the WSL `openroomd` (the SFU)
with `binary-sha.sh openroomd`, so a stale Windows build cannot produce a passing
native receipt.

Literal output for the clippy and test lines above is in
`docs/perf/raw/windows-native-audio-verify-final-2026-11-26.txt` (the earlier
`windows-native-audio-verify-2026-11-26.txt` is the pre-fix run, including the F2
20-run appendix); the 1B runs are
`docs/perf/raw/send-latency-native-before-2026-11-26T17-07-11-305Z.txt` and
`docs/perf/raw/send-latency-native-after2-2026-11-26T17-29-42-607Z.txt` (the
first-pass AFTER is `send-latency-native-after-long-2026-11-26T16-58-16-819Z.txt`).

## Windows-native audio acceptance on `1b762cc` (2026-11-27) — the buzz is gone, the hiss is Track 1

The operator re-ran the native Windows path on the pushed `1b762cc` (Windows 11
host, RTX 4050 Vulkan, `http://localhost:8080`, Chrome's camera and microphone
blocked so the native client owns them, `OPENROOM_PUBLISH=mic`, `OPENROOM_CAMERA=real`,
headphones on). This accepts item **A1** above and agrees with the device-path
probe (`docs/perf/raw/windows-native-audio-1a-after-20261126T172617.txt`). The
lines below are the operator's own report; the felt delay is the ear, not an
instrument, and there is no new stored receipt for this run.

| # | Check | Result |
|---|---|---|
| N1 | The `be37b58` "xè xè" buzz (the reason for the MMCSS change) | **gone at 0–80 % volume** over an 8-minute continuous meeting (`frames=24009`, `blocks=24001`). `send loop priority mmcss_pro_audio=true`, `MMCSS "Pro Audio" granted (task index 6452)` |
| N2 | The 8-minute send/playback line | `capture_queue_ms_max_connected=20`, `frame_age_ms_max=29.8`, `aec_dev_delay_ms=40.9–41.0` (`cap 10.0 + out 30.9–31.0`, `dev_delay_measured=false`), `capture_overrun=0`, `rtp_dropped=0`, `dev_dropped=183296` **static** across the run; playback `xruns` `436 -> 437` (+1 in 8 min), `errors=0, stalls=0, resyncs=0` |
| N3 | Felt delay | **0.5–0.6 s** (Windows client → WSL2 `openroomd` → Chrome playout) — unchanged, so **not a native regression**; the in-process desktop leg is `aec_dev_delay_ms≈41 ms` |
| N4 | Real MF webcam + simulcast over the same run | smooth over 8 min (`frames=4935`, `lost=0`, `retries=0`); the governor absorbed a `35 ms` encode spike (`high-shed` → `full`); `sw("q") -> 320x180`, `sw("h") -> 640x360`, `sw("q") -> 320x180`, every call `HTTP 200 {"changed":1}` |
| N5 | The 4-tap `capture_diag` ear check — the tool's four raw f32 stage taps (`stage1-left.f32`, `stage1-right.f32`, `stage2-mono.f32`, `stage3-decoded.f32`), each wrapped to WAV for playback | the buzz/static appears **only in the first ~1 s** of each capture (the mic-open/AGC startup transient) and every later second is **clean in all four stages** — ruling out the `(L+R)/2` downmix and the `opus-pure` 32 kbit/s encode |
| N6 | The in-UI busy-camera banner (A3) | **not re-triggered** in this run (Chrome's camera was blocked); the visual check stays the operator's external-app test. The state transitions are covered by the unit test |

**What this run leaves open, stated plainly.** The low-level hiss at 90–100 %
headphone volume **remains** (item AP1) — the client still ships no noise
suppression and no noise gate. The ~1 s mic-open startup transient (N5) remains
too. Both are **Track 1** of [`feature-roadmap.md`](feature-roadmap.md), not
defects of this round. The A3 banner visual check, the F1/F2 flakes and the W5
DTLS wedge are unchanged.

## Track 1A — noise suppression and the startup fade (2026-11-27)

Closes the two audio items the `1b762cc` acceptance left open (AP1, the 90-100 %
hiss, and the ~1 s mic-open transient). This is **not** an AEC change: the
headset-only default was untouched at this point (Track 1B was then only an
opt-in; AEC3 became the default at the acceptance later in this ledger).

**What is in the tree.**

- `crates/openroom-client-media/src/ns.rs` — a `Suppressor` trait, `NoSuppressor`
  (the library default, named `"off"`), and `RnnoiseSuppressor` over
  `nnnoiseless` 0.5.2 (pure Rust, BSD-3, `default-features = false`). It chunks
  any frame length into the model's 480-sample blocks, scales to the model's i16
  range, keeps fixed scratch buffers (no per-call allocation), passes the first
  block through because the model's first output frame is an artifact, and
  `clamp`s every output sample.
- `crates/openroom-client-media/src/fade.rs` — `StartupFade`: 250 ms of silence then
  a 250 ms ramp (**500 ms** total), plus the 10 ms resume ramp used after a mute.
  The roadmap said "~300 ms"; the measured transient is ~1 s (`per-second RMS`
  in the receipt below), so the fade covers the louder half of it and stops there
  rather than muting a caller for a full second.
- `crates/openroom-client-media/src/send.rs` — the order is now
  **capture → startup fade → mute → AEC → noise suppression → recorder tap →
  Opus**. The fade runs in `drain_capture` on the samples each read appends (and
  is skipped once done, so steady state does no per-sample work); the resume ramp
  arms on the first frame after a mute; `SendStats` gains `ns_us_sum`/`ns_frames`
  and the path gains `with_suppressor`, `suppressor_name`, `ns_us_avg`,
  `fadein_done`, `fadein_remaining_ms`.
- `crates/openroom-desktop/src/media.rs` — `OPENROOM_NS` selects the suppressor: unset or
  `rnnoise` runs RNNoise, `off`/`none` runs the pass-through, anything else warns
  and keeps RNNoise. **The default is on** (unlike `OPENROOM_AEC`), because the hiss is
  heard by the listener, not the sender. The startup log carries `ns=`, and the
  once-a-minute `audio send` line appends `ns= ns_us_avg= fadein_done=
  fadein_remaining_ms=` after the existing fields.
- `crates/openroom-client-media/examples/capture_diag.rs` — new **stage 2b**: the
  same fade plus RNNoise over the captured mono signal, sample-aligned with it,
  written as `stage2b-ns.f32`; stage 3 and the speech comparisons now use that
  signal as the reference. `meta.txt` gains
  `stage2b_ns= ns_us_avg_us= fadein_ms=500`.

**What was measured (real WASAPI mic, 48 kHz 2 ch, release build at `97dcb6d` +
this pass).** Receipt:
[`perf/raw/windows-native-audio-ns-2026-11-27.txt`](perf/raw/windows-native-audio-ns-2026-11-27.txt).

| Reading | Value |
|---|---|
| RNNoise cost on the media thread | **702.7 µs per 20 ms frame** (3.5 % of one core) |
| First 500 ms (the fade's window) | rms 0.00147 → 0.00019, **-18.0 dB** |
| Loudest 100 ms window (transient tail, pre -44.9 dBFS) | → -88.2 dBFS, **-43.3 dB** |
| Quietest 100 ms window | digital silence before and after, 0.0 dB (no information) |
| Microphone noise floor today | L -54.6 dBFS, R -55.4 dBFS, 0 clipped |
| Ring drops over 12 s | **0** |

The run is a **silent-room** measurement: nobody spoke, so it shows what happens
to the noise the hiss is made of and says nothing about voice. Voice preservation
is the unit test below.

**Operator acceptance (by ear) on `8549d31` — checklist row 9a ACCEPTED
(2026-11-27).** Windows 11, RTX 4050 Vulkan, headphones at 90–100 %,
`OPENROOM_PUBLISH=mic`, `OPENROOM_CAMERA=real`:

- **Round A** (`OPENROOM_NS=rnnoise`, default): the mic-open startup
  transient/buzz/pop and the between-phrase hiss are gone; speech natural — not
  hollowed, not clipped at phrase starts. `audio send` after 1 min: `ns=rnnoise
  ns_us_avg=332.7 fadein_done=true fadein_remaining_ms=0`,
  `capture_queue_ms_max_connected=10`, `frame_age_ms_max=29.8`,
  `aec_dev_delay_ms=41.6` (cap 10.0 + out 31.6), `rtp_packets=3000
  rtp_bytes=177948` (~59.3 B/pkt), `capture_overrun=0`, `rtp_dropped=0`,
  `dev_dropped=181376`.
- **Round B** (`OPENROOM_NS=off`, control, same room and mic): the hiss returns
  clearly ("Tiếng xè ở vòng B rất rõ"), directly proving the RNNoise effect.
  `audio send` after 1 min: `ns=off ns_us_avg=0.0 fadein_done=true
  fadein_remaining_ms=0`, `capture_queue_ms_max_connected=10`,
  `frame_age_ms_max=27.8`, `aec_dev_delay_ms=41.2`, `rtp_packets=1206
  rtp_bytes=93980` (~77.9 B/pkt), `capture_overrun=0`, `rtp_dropped=0`.

Minor follow-up — **fixed (2026-11-27).** `crates/openroom-desktop/build.rs` and
`crates/openroomd/build.rs` now emit `rerun-if-changed` for `.git/HEAD`, the resolved
symbolic ref (`git rev-parse --git-path <ref>`) and `packed-refs`, so a warm
`target/` picks up a new commit instead of keeping a previous commit's `OPENROOM_GIT_SHA`
stamp; the `OPENROOM_GIT_SHA`/`build.rs` watches are unchanged, and a git-less build
still stamps `unknown`. Verified that the build emits all three watches, that
`--version` stamped the parent commit, and that after this work landed a warm
target re-ran the script and re-stamped the new commit — see the
[receipt](perf/raw/track1b-sonora-audit-2026-11-27.txt).

**Verification this pass** (native Windows MSVC, `1.100.0-x86_64-pc-windows-msvc`,
under `vcvars64`):

- `cargo fmt --all -- --check` rc 0.
- `cargo clippy -p openroom-client-media --all-targets --features
  audio-device,camera-mf -- -D warnings` rc **0**; the same for `openroom-desktop`
  rc **0**. (`cargo` still prints its pre-existing `unused dependency libc`
  manifest warning on MSVC, as it did in the accepted `1b762cc` receipt.)
- `cargo test -p openroom-client-media --lib --features audio-device`:
  **242 passed, 0 failed**.
- `cargo test -p openroom-client-media --test send` (**WSL** `Ubuntu-24.04`,
  `CARGO_TARGET_DIR=$HOME/openroom-target`; the gate's `test-anon`/`test-accounts`
  run the same way): **2 passed, 0 failed**. This file is where the first
  `gate.ps1 -Full` after this work went red, and the cause was this work: its
  tone test collected 200 ms of decoded audio from the first packet, and the new
  startup fade holds the first 250 ms silent, so the whole assertion window was
  silence (`0 crossings over 0.2s, expected 176`).
  It was deterministic, not a flake — 5 of 5 isolated runs failed at `8549d31`,
  3 of 3 passed at `97dcb6d`, and 3 of 3 passed with the test reading past the
  fade. The test now collects `FADE_TOTAL_SAMPLES + 200 ms` and measures
  crossings and RMS on the samples after the fade, the same "read past the
  500 ms startup fade" rule the unit tests follow, and asserts it got there.
  **The earlier 242 count is the `--lib` target and never ran this file**; the
  integration tests run only under `gate.ps1`'s `test-anon`/`test-accounts`,
  which is why the local pass did not catch it.
- `cargo test -p openroom-desktop --bin openroom-desktop --features
  audio-device,camera-mf -- --test-threads=1 --skip
  a_hung_camera_pull_never_stalls_or_drops_the_audio_send`: **117 passed, 0
  failed, 1 filtered**. The channel is named because the same suite is flaky
  **in parallel** on this host: with the default thread count one run failed
  `video::tests::
  a_suppressed_keyframe_request_is_not_counted_against_the_periodic_idr`
  (116 passed / 1 failed), which passes both alone and single-threaded. It is not
  on the NS or fade path, so it is a host-side flake of the opposite kind to F2:
  F2 fails when run **alone** yet passes inside the full suite, while this one
  passes alone and failed only in the **parallel** suite. Both are unrelated to
  this change.
- **Catch-up receipt from `97dcb6d`** — that commit gated the MMCSS balance test to
  Windows but recorded no Windows run of it. Filled in here on `8549d31`:
  `cargo test -p openroom-desktop --features audio-device --target
  x86_64-pc-windows-msvc pro_audio_registration_is_balanced` → **1 passed, 0
  failed, 117 filtered out**, rc 0.

The skipped test is the documented **F2** flake, unchanged by this work: run
alone on this host it fails only its last assertion (`gap < 60 ms`) at
**93.2-138.9 ms**, and it fails the same way with Track 1A **stashed** — at HEAD
`97dcb6d` it stalled for **138.9689 ms** — so the cause is the host, not this
change. F2's record above (23/30 isolated runs; cause unidentified) stands.

The unit tests that carry the quality claims:
`ns::tests::rnnoise_suppresses_the_noise_between_speech_and_keeps_the_speech`
(4 s of synthetic speech + noise: speech moves ≤ 3 dB, noise-only gaps fall
-15 dB or more; the run reads about -25 dB) and
`ns::tests::the_first_block_passes_through_and_later_blocks_are_denoised`. A
straight white-noise test was **removed** after it measured only -3.7 dB: RNNoise
attenuates broadband noise weakly and speech-shaped noise strongly, so asserting
a flat 10 dB on white noise would have tested the wrong thing (and did fail).

**Track 1B - real AEC: research, then an opt-in.** [ADR-0030](adr/0030-m3-codecs-and-send-path-budget.md) carried a claim that
is now corrected: it weighed only the C++ `webrtc-audio-processing` crate and
concluded "AEC3 cannot build here". Pure-Rust AEC3 ports exist and build with no
package — `aec3` 0.4.0 (MIT OR BSD-3-Clause) and `sonora-aec3` 0.3.0
(BSD-3-Clause), both confirmed on crates.io on 2026-11-27 — so the ADR now says
what was rejected (the binding, not the algorithm), and revisit trigger 5 is a
*measurement* (all 16 held-out cases at ERLE ≥ 20 dB **and** preservation
≥ 20 dB, then a real Windows loop) rather than a build-cost question. Nothing was
adopted by that research alone, and at that point `NoCanceller` remained the
shipped default; the wiring bullet at the end of this section turns `sonora`
into the opt-in `OPENROOM_AEC=aec3` (later promoted to the default by the acceptance
below).

**Track 1B measurement (2026-11-27).** The held-out set was then run against both
pure-Rust candidates for real ([receipt](perf/raw/track1b-aec-candidates-2026-11-27.txt);
harness `docs/perf/raw/track1b-harness/`, a detached research crate that
`gate.ps1` does not build): `sonora` 0.3.0 (APM: high-pass + AEC3) and `aec3`
0.4.0 (linear pipeline: high-pass + AEC3), 14 rows each. Findings, plainly:

- **Both cancel echo.** sonora's ERLE clears 20 dB on **11 of the 13** rows that
  carry an echo (21.6–67.1 dB); aec3 clears it on **6** (control 33.2, both tails,
  delay −50 ms, gain change, far-end silence) and misses several by a hair
  (19.2–19.5 dB), against the frozen NLMS failing every perturbation.
- **Both fail preservation on all 14 rows** (sonora −1.3 to −0.0 dB; aec3 down to
  −22.2 dB; the bar is +20 dB). `preservation = 10·log10(Pnear / P(out−near))`, so
  0 dB is a removed near end. `out_rms` separates the two causes: sonora's output
  sits 4.4–30.8 dB below the near end on every row (the near end is being removed);
  aec3 removes it too on most rows but its drift rows sit at ±0.5 dB and its
  200 ms-tail row is 22.1 dB *above* the near end, i.e. residual echo. The spot
  probes toggle the far end with the near end fixed: the near end is attenuated
  only 0.7/0.3 dB with the far end silent (sonora/aec3, shaped signal) and 17.8/
  17.9 dB with it present, and a tonal near end is barely touched either way
  (1.1/2.4 dB at 140 Hz). That is the AEC3 residual-echo
  suppressor gating on far-end activity; NLMS preserves the same near end
  (22.2 dB on the control) because it has no suppressor.
- **Therefore the held-out set cannot gate an AEC3-class candidate**: "all cases at
  ERLE ≥ 20 **and** preservation ≥ 20" is unreachable for it on this synthetic
  near end. What the run does establish: both crates build here with no system
  package (no C, no `build.rs`); the licences are permissive (`aec3` MIT OR
  BSD-3-Clause, `sonora` BSD-3-Clause); `sonora` 0.3.0 declares rust-version 1.91
  (edition 2024), satisfied by the pinned 1.100.0, and `aec3` 0.4.0 declares none;
  their normal dependency closures are 22 and 10 crates.
- **On these numbers sonora is the stronger candidate** — higher ERLE on 12 of the
  13 scored rows and at least as much preservation on every row, though aec3's
  control ERLE is higher (33.2 vs 21.6 dB) — so it is the one to take into a real
  loop. **Nothing adopted by the measurement:**
  `NoCanceller` remained the shipped default (the opt-in wiring follows below).
- **The gate is corrected, not weakened:** the trigger for these candidates is a
  **real-speech Windows loop** (headset-only vs speakerphone), with preservation
  measured against a real near-end talker; the held-out set stays a regression set
  for the linear canceller. **UNVERIFIED:** CPU, latency, memory and real-acoustics
  behaviour — none measured; the run is native Windows on the GNU host target (the
  product builds MSVC), and involved no device.
- **Wired as an opt-in (2026-11-27).** `sonora` 0.3.0 is now the opt-in
  `OPENROOM_AEC=aec3`, constructed behind the `EchoCanceller` seam as
  `openroom_client_media::aec3::Aec3Canceller` (`crates/openroom-client-media/src/aec3.rs`)
  and selected once in `crates/openroom-desktop/src/media.rs`; `OPENROOM_AEC=nlms` still
  works and an unknown value keeps headset-only. At this point the shipped default
  stayed `NoCanceller`/headset-only, and the dock's "echo cancellation off - use
  headphones" warning is now hidden when `aec3` **or** `nlms` is selected, because
  the path is no longer the un-cancelled `NoCanceller`. **The gate was unchanged:**
  the opt-in is promoted to the default after the operator's real-speech
  Windows speakerphone A/B ear check. The gate-venue cost (WSL, where `gate.ps1`
  runs), the dependency `unsafe` audit, and the send-path `aec_us_avg` cost are in
  [receipt](perf/raw/track1b-sonora-audit-2026-11-27.txt); no `aec_us_avg`
  value is quoted here — see the receipt.
- **The ear check is now one command (2026-11-27).** The gate above needs speakers
  and a microphone, and the three-terminal + Chrome DevTools route proved too
  error-prone to repeat. `examples/aec_ear_check.rs` (device half, behind
  `audio-device`) runs the product's own `SendPath` on the default WASAPI devices —
  `NoCanceller` in round A, `Aec3Canceller` in round B — over a 47 %-silent /
  53 %-double-talk round and writes each round's post-suppressor signal as a
  16-bit WAV; `src/ear.rs` (hardware-free) owns the writer, the round timeline and
  the window RMS, so the gate tests them on any machine. **The hardware run has
  not been made**: rows 9–11 in
  [`desktop-manual-checklist.md`](desktop-manual-checklist.md) §3 stay UNVERIFIED,
  and the opt-in stayed opt-in until a listening round filled them. Receipt:
  [`perf/raw/track1b-ear-check-harness-2026-11-27.txt`](perf/raw/track1b-ear-check-harness-2026-11-27.txt).
- **AEC3 accepted and promoted to the shipped default (2026-11-27).** The
  operator ran the one-command harness on the Windows 11 host (MSVC release
  `aec_ear_check.exe` at `7dc7e7d`), headphones unplugged and speakers at
  90-100 %, with the speech clip boosted x10.00 so Round A carried loud acoustic
  echo. Round A (`NoCanceller`) echo window 0-7 s read `-27.2 dBFS`; Round B
  (AEC3) `-48.4 dBFS` — **measured echo reduction 21.3 dB** — and double-talk
  stayed natural (`-27.1` / `-29.5 dBFS`). MSVC release cost `aec_us_avg=172.1 us`
  (~0.86 % of one core), `ns_us_avg=117.5 us`, combined 1.45 % of a 20 ms frame;
  `capture_overrun=0`, `ring_dropped=0`. Receipt:
  [`perf/raw/track1b-aec3-ear-check-2026-11-27.txt`](perf/raw/track1b-aec3-ear-check-2026-11-27.txt).
  **Promotion:** `OPENROOM_AEC` unset now selects `Aec3Canceller`; `off` /
  `headset-only` still select `NoCanceller` (dock warning visible); `nlms` is
  unchanged. **Honest scope:** the standalone harness runs the product's own
  WASAPI + fade -> AEC3 -> RNNoise send path on one machine; a 2-device live
  WebRTC speakerphone call is an optional follow-up and is **not** claimed here.

## LAN round (2026-11-23) - automated gates accepted, manual phone test not run

The LAN trial's host-side protocol passed under mirrored networking and is
**accepted at `0589362`** (`perf/p1-gate.md` §8): `e2e plain` 30 passed / 6
skipped, `-Audio`/`-Drill` 3 passed each, `-Tls` both halves 3 passed each,
`-Lan` 1 passed, native-interop 1 passed, `audio-latency` PASS (drift +0.130 s).
`clientload` passed but read above the recorded baseline (cause unattributed).
The operator then **reverted** the setup (`lan-revert.ps1` + `wsl --shutdown`;
`.wslconfig` back to no `networkingMode`, WSL on NAT). The **manual phone test was
not run on hardware** (`phone-test-checklist.md`). The revert left two
desktop-side items: the standard firewall store's `OpenRoom LAN TCP 8443` and
`OpenRoom LAN UDP 7000` rules (the Hyper-V store was already clear) and the
dev leaf `%LOCALAPPDATA%\mkcert\openroom\dev.pem`, which still carries `172.20.10.3`
in its SAN (pre-LAN backup present). The operator **deleted both firewall rules on
2026-11-24**; re-checked read-only here, `Get-NetFirewallRule -Name 'OpenRoom-LAN-*'`
returns nothing, so only the dev-leaf SAN remains.
The clean-room result is REVIEW, not PASS: the second phrase-level overlap is
`crates/openroom-desktop/src/i18n.rs` "Start or join a meeting" (also in the APK and
already in `web/src/catalog.en.ts`). It is generic UI vocabulary, not copied
prose — recorded as P2.

## M3 send path, AEC and the venue (2026-11-24) — the operator's follow-up list

Reconstructed from the tree, `docs/` and `git log` on 2026-11-24. Same rule as
above: **done** only when a path in this tree proves it. The three device rows are
recorded at the priority the operator set (**P1**); each is a prerequisite of
**Step 4** (video simulcast q/h, keyframe on PLI, the encode-cost governor), which
is now **closed** (`docs/m3-plan.md` §"Step 4 manual acceptance").

| # | Item | Status | Evidence | Commit / priority |
|---|---|---|---|---|
| F1 | The e2e venue regression: cause, and the commit that fixed it | done | `ddc195a` added a pre-flight to `scripts/e2e.ps1` that threw whenever `ip route get <wsl eth0>` answered `local … dev lo`, on the theory a host browser could not reach the SFU. Under **NAT** (the shipped default) that address is WSL's own, so the route is `local` there too, yet a browser on this host still reaches it over the vEthernet pair — the check rejected a working venue and every browser spec failed for the wrong layer. `d9b5420` reads `wslinfo --networking-mode` first and asserts only under `mirrored` (skips if the tool is absent, prints the mode either way) | d9b5420 (cause: ddc195a) |
| F2 | The AEC delay taken from the **device** layer plus an estimator — not a hard-coded `mouth_to_ear_ms` | done | **App-wired at `5fe2d2d`.** *Device half:* `crates/openroom-client-media/src/device.rs` sums the capture callback's own delay (`InputCallbackInfo::timestamp`, `capture_delay_us_avg`) **and** the output callback's render delay (`OutputCallbackInfo`: playback − callback, `output_delay_us_avg`), exposed as `Playback::output_delay_us`; `crates/openroom-desktop/src/media.rs` adds both, converts once at open (`frames_for_us`), and passes the frame count through `SendPath::with_device_delay`. *Estimator half:* every mixed block the speaker plays is handed to the send thread on a bounded 8-block queue and pushed with `push_playback`, so `DelayEstimator` tracks the real play-to-capture delay live; the per-minute send line carries `aec_dev_delay_ms` and `aec_est_delay_ms` (tests `the_device_delay_given_at_open_is_reported_in_ms`, `the_estimator_tracks_the_real_play_to_capture_delay_from_playback_reference`, `a_silent_far_end_leaves_the_estimate_unset`). **Default at `5fe2d2d` (F4, superseded):** `NoCanceller` unless `OPENROOM_AEC=nlms`, which is re-aligned from the live estimate (`an_opt_in_canceller_is_re_aligned_from_the_live_estimate`, `the_apps_default_canceller_is_aec3_and_off_is_the_opt_out`). *Live evidence:* `docs/perf/raw/send-latency-after-thread-isolation-2026-11-24T16-43-45-162Z.txt` logs `aec_dev_delay_ms=0.0 aec_est_delay_ms=183.5` (run 2: 183.2). **Stated plainly:** in those two runs the device half was the open-time snapshot (0.0 there because no callback timestamp existed yet) and the estimator carried the real number. The F2 fix recomputes the device half every tick, so it is non-zero: `docs/perf/raw/send-latency-under-video-2026-11-25T04-37-04-837Z.txt` logs `aec_dev_delay_ms=480.3` (the ~24 ms capture leg plus the WSLg sink's own buffer), and `mouth_to_ear_ms` is never fed to the canceller | 5fe2d2d |
| F3 | The **HELD-OUT** AEC robustness set, per-case ERLE/preservation, and the failures | done | Receipt `docs/perf/raw/m3-aec-heldout-2026-11-23.txt`; generator `crates/openroom-client-media/examples/aec_heldout.rs` (`cargo run --release -p openroom-client-media --example aec_heldout`). Bar **ERLE ≥ 20 dB AND preservation ≥ 20 dB**; the frozen `Nlms` passes only 3 of 16 cases and **FAILS every perturbation** — full per-case table below | 6eacc4d |
| F4 | `Nlms` worded as *opt-in, experimental*; the default was `NoCanceller` (superseded: AEC3 since the Track 1B acceptance, 2026-11-27) | done | `docs/adr/0030-m3-codecs-and-send-path-budget.md` §"Decision — echo cancellation" (experimental library candidate; the shipped client wires `NoCanceller`, exposes no switch); `crates/openroom-client-media/src/aec.rs` 9–12; the app's default `Box::new(NoCanceller)` at `crates/openroom-desktop/src/media.rs:456`; test `the_test_pipeline_uses_the_headset_only_control` (`send.rs`); `Nlms` is constructed only in `examples/` and tests | 97f4d23 |
| F5 | `rust-toolchain.toml` present, pinning the toolchain, with the rustfmt change that turned `fmt` red | done | `rust-toolchain.toml` — `channel = "1.100.0"`, `components = ["rustfmt", "clippy"]`. Its header records the cause: `gate fmt` went red on `main` when this host's WSL `stable` moved **1.99.1 (rustfmt 1.10.0) → 1.100.0 (rustfmt 1.11.0)**, whose edition-2024 style reordered imports and re-wrapped the camera supervisor; `f8af30c` re-formatted the tree | 209389f |
| F6 | Which Opus encoder: crate, version, licence, maturity, and the independent check | done (the "SNR" half is **not** in the tree) | `opus-pure` **0.2.3**, licence **BSD-3-Clause**, pure Rust — no C, no `build.rs`, no FFI, **empty `[dependencies]`** (`docs/desktop-rust-inventory.md` lines 95, 109; `docs/adr/0025-opus-in-rust-not-libopus.md`; ADR-0030 §"Decision — audio encode"). Maturity: complete SILK/CELT/hybrid codec at every rate/frame size, pre-1.0, and its own measurement puts **decode at 0.84–1.02× libopus** (slower). Independent check: RFC 8251 vectors decode **12/12** (`docs/perf/raw/opus-conformance-2026-11-23.txt`) **and** a real Chrome (libopus) decodes the native stream in `web/e2e/native-publish.spec.ts` (the `-Native` gate) — `getStats` decoded samples/energy growing, plus Web Audio on the received PCM for the **440 Hz** tone, its level and gaps. Note: **no SNR is measured anywhere** in the repo; the frequency check is the 440 Hz tone | 3549958 (conformance) / d729a08 (decoder) |
| F7 | (i) Camera-off releases the device | done | **App-wired at `cf5058a`.** `crates/openroom-desktop/src/camera.rs` owns one `CameraSupervisor` on the media thread; the dock's camera control flips an atomic (`Camera::set_enabled`) and a read is an atomic load (`Camera::state`), so no device is ever pulled on the UI thread. Off transitions the supervisor to `CameraState::Off` and drops the capture object (fd/handle closed); on opens a fresh one. The supervisor is built with the meeting's initial state *before* its worker starts, so a camera-off meeting never opens the device at all. Source policy: the machine's own backend (`camera_backend` on Linux - PipeWire then V4L2; `camera-mf` on Windows), a synthetic frame counter for a headless host, or `OPENROOM_CAMERA=fault:once\|always\|flap`. Test `camera_off_releases_the_device_and_on_opens_a_fresh_one` (`camera.rs`), plus `the_env_selects_the_source_and_a_typo_falls_back_to_the_default` and `no_source_off_build_means_no_camera_supervisor` | cf5058a |
| F8 | (ii) The capture thread's watchdog, with bounded shutdown | done | **App-wired at `cf5058a`.** `CameraSupervisor::shutdown_timeout` runs on meeting leave, on window close (the app now handles the close request itself) and on Ctrl-C through the media crate's self-pipe signal guard (`crates/openroom-desktop/src/signal.rs` `install_exit_guard`), so a hung `frame()` pull is *detached* and reported `Shutdown::TimedOut` rather than freezing the UI or holding process exit past the bound. Test `a_hung_pull_shuts_down_within_the_bound_and_says_so` (`camera.rs`). **Stated plainly:** a `frame()` that never returns can still not be *force-closed* at the OS layer — the bounded shutdown detaches the worker and reports the timeout; the Windows async `ReadSample` force-cancel is implemented in this pass (the reader is asynchronous, so a pull never blocks and dropping it cancels the request) — built and run under MSVC against this host's camera (`docs/perf/raw/windows-native-2026-11-26.txt`, `camera_probe`); a meeting and a moving scene remain unrun | cf5058a |
| F9 | (iii) The `Running → Lost → Retrying → Running` capture supervisor with fault injection | done | **App-wired at `cf5058a`.** State transitions (`Opening`/`Running`/`Lost`/`Retrying`/`Paused`/`Off`) are surfaced **once per change** — a dock control and a status line driven from the supervisor's own state, and one log line carrying its counters (never a line per tick, `a_transition_is_reported_once_not_every_tick`). Faults are injectable on the shipped binary via `OPENROOM_CAMERA=fault:once\|always\|flap`; tests inside `openroom-desktop` cover transient recovery (`a_transient_error_is_recovered_from`), persistent failure with bounded backoff and no spin (`a_persistent_failure_backs_off_without_spinning`), and a flapping device (`a_flapping_device_is_reported_and_recovers`); `uitest::the_dock_shows_the_camera_the_supervisor_reports` renders all four dock states (`Running`, `Off`, `Lost`, `Paused`) | cf5058a |

**Counts: 9 rows — 9 done, 0 partial, 0 not done.**

### F3 — the held-out set, every case

`Nlms` frozen params: `taps=32 mu=0.1 dt_ratio=9`, aligned to the **true** t=0
delay (so the numbers isolate the canceller; the estimator's own tracking is
tested separately in `aec.rs`). Bar: ERLE ≥ 20 dB **and** preservation ≥ 20 dB.

| case | ERLE dB | preserve dB | verdict |
|---|---:|---:|---|
| control 60 ms, 6-tap, noise 0.002 | 32.0 | 22.2 | **PASS** |
| delay jump +50 ms (110→160) | −2.8 | −12.6 | FAIL |
| delay jump −50 ms (160→110) | −3.1 | −12.6 | FAIL |
| clock drift +100 ppm | −2.8 | −12.3 | FAIL |
| clock drift −100 ppm | −2.1 | −11.6 | FAIL |
| tail 128 ms @ 32 taps | −0.8 | −45.1 | FAIL |
| tail 128 ms @ 6144 taps | 35.2 | −8.9 | FAIL |
| tail 200 ms @ 32 taps | −0.6 | −45.0 | FAIL |
| tail 200 ms @ 9600 taps | 28.6 | −14.2 | FAIL |
| soft clip k=3 in the echo path | 25.0 | 16.3 | FAIL |
| gain change 0.5 → 1.0 at 1.5 s | 6.9 | −9.2 | FAIL |
| far-end silence 1.0–1.8 s | 28.5 | 19.4 | FAIL |
| near-end only (far end silent) | n/a | 22.2 | **PASS** |
| double-talk +0 dB near vs control | 29.7 | 20.1 | **PASS** |
| double-talk −6 dB near vs control | 29.7 | 14.1 | FAIL |
| double-talk −12 dB near vs control | 29.7 | 8.1 | FAIL |
| headset-only control (`NoCanceller`) | 0.0 | −9.1 | control |

**13 cases FAIL the bar.** Three quarters of the tail cases clear ERLE but break
preservation; the delay-jump and drift cases (−2 to −3 dB) show the filter is
fixed to the t=0 delay and does not re-lock; the widening to matched taps recovers
ERLE but not the near end. That failure surface — not the synthetic-sweep pass — is
why the canceller originally shipped **opt-in, experimental** with `NoCanceller`
as the default (F4; superseded — AEC3 is the default since the Track 1B
acceptance below).

### What the follow-up changed

- **F1** restores the pre-LAN e2e behaviour: the pre-flight is a *mirrored-mode*
  assertion, not a NAT fault test. (The LAN setup itself was reverted by the
  operator; `scripts/e2e.ps1` was mid-gate and was not touched by this pass.)
- **F2** is the one row that turns on a wrong **claim**: `docs/HANDOFF.md` (lines
  203–204) and ADR-0030 say the canceller "is aligned to the device play-to-capture
  delay"; in the tree that alignment exists only in `aec.rs`'s `DelayEstimator`
  and its tests. The device-report half and the send-path wiring are **Step 4**.
  *(Resolved this turn at `5fe2d2d`: the device-report half and the send-path
  wiring are in — see the F2 row above, now `done`.)*
- **F6**: the operator's wording says the independent check reports "SNR and the
  tone frequency". The receipt measures the **tone frequency (440 Hz)** and level,
  and `getStats` sample/energy growth — there is no SNR number anywhere in the
  repo, so that half of the claim is not backed and is recorded as such, not
  silently accepted.

## The native consent round-trip (2026-11-24) — the item-2 spec

The last round's gap was a test, not a feature: *no automated test drove the
**client's socket** against a real `openroomd` and a host mute* (`docs/m3-plan.md`,
Step 3). It is now closed. `web/e2e/native-publish.spec.ts` (the `-Native` gate)
gains two cases, and the desktop client gains a measurement-only mic driver
(`OPENROOM_MIC_CONTROL`, `crates/openroom-desktop/src/media.rs`) that emits the same
`ClientMsg::MediaState` the dock's control does — the product reads no file.

| # | Item | Status | Evidence | Commit / priority |
|---|---|---|---|---|
| C1 | The native consent round-trip: allow mode (only the guest's own unmute restores his voice) and strict mode (the host's release leaves him muted until he unmutes himself), driven on the client's socket against a real `openroomd` | done | `web/e2e/native-publish.spec.ts` — `.\scripts\e2e.ps1 -Native` in NAT mode: **3 passed / 1 env-gated skip / 0 venue-missing** (allow + strict green); negative controls shown — with `MediaState` disabled the allow case fails on the roster, and with the old "release clears both flags" the strict case fails on the mic flag | this pass |

**Probe fix (2026-11-28).** The two cases above now read the SFU gate from
**`getStats` packet arrival** (`packetsReceived` growth over a 1.2 s window), not
from the RMS of the decoded PCM through Web Audio. The switch is required by the
gate venue, not a weakened assertion: that venue's analyser returns **digital
silence (`RMS 0.0000`)** even while `getStats` counts the tone arriving — the very
probe the sibling tone test documents and defers to `getStats` for. Packet arrival
is also the *direct* test of the rule: a gated publisher's access units are
dropped at the SFU, so the count stalls under a host mute and restarts on the
guest's own unmute. The roster assertions (`mic_muted` / `host_muted`) are
unchanged. Re-run green with this fix in the working tree over `2f3353c` (whose
committed full gate is red only at `e2e-native`):
`.\scripts\e2e.ps1 -Native -Spec @("native-publish.spec.ts","--grep","unmute")`
→ **2 passed** (allow + strict); receipt
[`perf/raw/native-consent-probe-2026-11-28.txt`](perf/raw/native-consent-probe-2026-11-28.txt). The fix is
committed as `af4ef0d`, and the full `gate.ps1 -Full` on that commit is **PASS
(20/20)** with `e2e-native` green (receipt `docs/perf/gate-latest.txt`).

## The Step 0 clean state and the remaining follow-up rows (2026-11-24)

The earlier `STEP 0` asked for one table confirming the LAN revert (read-only, an
elevated command instead of a change). Re-measured on this tree. **One row is
still not clean** — the dev leaf's SAN, **P2** and the operator's, neither a repo
change nor a blocker for M3. The firewall row and the sudoers file were both
cleared by the operator on 2026-11-24.

| Check | Result | Evidence |
|---|---|---|
| `.wslconfig` equals the timestamped backup, no `networkingMode=mirrored` | **clean** | SHA256 `3C097B67A46CAC203D1733167A62D8514A541A007853965BAB072142A931D9AC` is identical for `.wslconfig`, `.wslconfig.openroom-bak-20261123-103658` and `.wslconfig.bak-nat`; the file is `[wsl2] memory=10GB` + `[experimental] autoMemoryReclaim=gradual`, no `networkingMode` line |
| WSL networking mode is NAT | **clean** | `wslinfo --networking-mode` → `nat`; `hostname -I` → `172.19.217.76` |
| No firewall rule with the LAN-rule prefix | **clean** | Closed by the operator on 2026-11-24 (they deleted both `OpenRoom-LAN-Tcp-8443` and `OpenRoom-LAN-Udp-7000`); re-checked read-only here: `Get-NetFirewallRule -Name 'OpenRoom-LAN-*'` returns nothing |
| Nothing on 8080/8443/7000; no `openroomd`/`pub.js`/`parec`/`openroom-desktop` | **clean** | `Get-NetTCPConnection -LocalPort 8080,8443,7000 -State Listen` → none; `pgrep -af 'openroom[d]\|pub\.js\|parec\|openroom-desktop'` → none |
| `git status` clean; `origin/main` in sync | **clean tree; 8 ahead** | `git status --porcelain` empty; `HEAD=e0c5ca8`, `origin/main=f61c820`, ahead 8 / behind 0 — these commits are pushed in item 5 |
| No LAN IP, `lan.toml`, key or certificate tracked | **clean** | `git ls-files` matches for `lan.toml\|*.key\|*.pem\|dev.pem` → none |
| Dev leaf in `%LOCALAPPDATA%\mkcert\openroom` still carries the LAN SAN? | **still carries it** | `dev.pem` SAN = `localhost, 127.0.0.1, ::1, **172.20.10.3**, 172.19.217.76`; pre-LAN backup `dev.pem.openroom-bak-20261123-103638` / `dev-key.pem...103638` present. Restoring it is the operator's call (the standing rule forbids touching the trust store here) — **P2** |
| `Get-NetConnectionProfile` (Wi-Fi) | reported | `Caubengocnghech_5G`, `Wi-Fi`, `Public`, `Internet` (read-only; the operator sets it back) |
| No sudoers file of ours | **clean** | Closed by the operator on 2026-11-24: `ls /etc/sudoers.d/openroom-apt` → *No such file or directory* (their `ear test done` receipt). It had been re-created during the AEC3/SpeexDSP experiment, the package ADR-0030 records as **not taken**; `docs/system-changes.md` row 8 now carries the deletion. |

| # | Item | Status | Evidence | Commit / priority |
|---|---|---|---|---|
| G1 | The Step 0 clean-state table | done (1 open operator row, above) | this section | this pass |
| G2 | `unsafe` inventory | done | `docs/rust-inventory.md` §4 — **58 occurrences / 7 files** (camera_mf 30, record 11, camera_v4l 9, device 4, record_sigint 2, plus one prose use each in `openroom-desktop/camera.rs` and `camera_supervisor.rs`), each shape with its stated invariant; re-counted, matches | historic |
| G3 | `v4l2` `compile_error!` on unmeasured architectures | done | `crates/openroom-client-media/src/lib.rs` 88–102 — the module is `cfg(target_os="linux", target_arch="x86_64")`; any other arch or a non-Linux target with `feature="camera-v4l"` is a `compile_error!` naming the header to measure | 209389f |
| G4 | `windows.yml` wording (no MSVC claim) | done | `.github/workflows/windows.yml` header: prepared, `workflow_dispatch`-only, **never dispatched, so this workflow has never produced a build** (a *local* MSVC build and run happened 2026-11-26 — `docs/perf/raw/windows-native-2026-11-26.txt`, so the header now says the workflow's value is a clean runner, not first contact) | 31c2285 |
| G5 | ADR-0030 sections | done | `docs/adr/0030-m3-codecs-and-send-path-budget.md` §"Decision — echo cancellation" acknowledges the held-out set, names the `NoCanceller` default, and words NSLMS as opt-in | 31c2285 |
| G6 | UTF-8 normalisation of `web/e2e/moderation.spec.ts` comments | done | the file decodes as strict UTF-8; its only non-ASCII is `U+2014`/`U+2026` (em-dash/ellipsis), no mojibake. Four older e2e files (`helpers.ts`, `audio.spec.ts`, `ridswitch.spec.ts`, `room.spec.ts`) still hold `U+00E2`-style mojibake in comments; **not touched** — the standing rule keeps the web client's gates untouched beyond what is logged — **P2** | this pass |

## The ear round and the send path (2026-11-24) — Step 3 closed, the latency finding

The operator's ear round on `a792265` (NAT mode, headphones), then this round's
answers to it. Step 3 is closed by the round below.

### The ear round, as the operator reported it

| Row | What they did | Result |
|---|---|---|
| A | 5 min native mic → Chrome, 5–10 s bursts + 10 s silences | first syllable clean = y; no buzz/crackle/artefacts; the delay did **not** grow over 5 min; **but mouth-to-Chrome-ear ≈ 0.6–0.8 s** — too high for interactive calling |
| B | allow mode, host **Mute Send** | the dock shows "Muted by host" and stays clickable = y; self-unmute restores voice in Chrome = y |
| C | strict mode, host **Mute Send** | the control is disabled = y; after the host clicks **Allow Send to speak** the dock re-enables as "Unmute" and Chrome stays silent = y; voice returns only after the guest's own **Unmute** = y |
| D | the headphone warning | red warning shown, hides on **I'm on headphones** = y; returns next session (`ear-strict`) = y |
| Step 0 | the operator's closure | `/etc/sudoers.d/openroom-apt` deleted (`ls` → *No such file or directory*) |

### This round's items

| # | Item | Status | Evidence | Commit |
|---|---|---|---|---|
| L1a | The ear round recorded; `docs/status-ledger.md` and `docs/system-changes.md` close the sudoers P1 row | done | this section; the Step 0 table row "No sudoers file of ours" is now **clean**; `docs/system-changes.md` row 8 | this pass |
| L1b | `tap.drops.txt` written on a clean/SIGINT shutdown, and the 63/33 MB sizes explained | done | `crates/openroom-client-media/src/record.rs` arms a self-pipe SIGINT/SIGTERM handler (one async-signal-safe `write`; a waiter thread runs the ordinary `finish` and exits 130); test `crates/openroom-client-media/tests/record_sigint.rs` raises SIGINT in a child process and requires the file to exist. Sizes: the receive taps are 48 kHz **stereo**, `tap.send` is **mono** and fills only while the microphone is open — `docs/audio-listening-checklist.md` §3f | this pass |
| L1c | `openroom-desktop` embeds its git SHA; `-Full` and `-Native` verify **both** release binaries | done | `crates/openroom-desktop/build.rs` (`OPENROOM_GIT_SHA`), `--version`/`-V` in `crates/openroom-desktop/src/main.rs`, `scripts/binary-sha.sh` checks `openroomd` **and** `openroom-desktop`, and `scripts/e2e.ps1 -Native` runs it before spawning anything | this pass |
| L1d | The `-Tls -Repeat 3` count audit | done | `scripts/e2e.ps1` prints a `repeat:` line — (distinct specs) × N against the report's `tests[]` entries, `OK`/`MISMATCH` — plus a `tests:` line with per-repeat counts; `scripts/gate.ps1` keeps both lines in the receipt | this pass |
| L2 | The send-path hop table, the optimization, the floor, the device-delay API | done | `docs/perf/send-latency.md`; receipts `docs/perf/raw/send-latency-before-2026-11-24T06-43-42-381Z.txt` and `...-after-...06-45-29-570Z.txt`; the shipped capture period is 10 ms (`crates/openroom-client-media/src/device.rs`). The earlier "≈430–630 ms WSLg RDP floor" is **withdrawn**: it was `600…800 − 170`, arithmetic on the ear estimate. A later `500–700 ms` figure is **also withdrawn** — it was subtraction from the ear estimate, not a measurement. The Windows mic → WSLg RDP input and the Chrome → Windows speaker legs are **UNMEASURED** | this pass |
| L2b | The SFU audio pacing and Chrome's adaptive jitter buffer — the two reported-but-untuned hops | done | `e242d9a` (same-poll-pass forwarding + a 3-packet audio reorder window) and `ba5e849` (5 ms send cadence); `b1a5a33` reports the capture delay as p50/p95 and drops the unfounded `PULSE_LATENCY_MSEC` default. Receipts `docs/perf/raw/send-latency-after-l2b-2026-11-24T12-08-22-470Z.txt`, `...-legacy-...12-14-45-175Z.txt`, `...-playout30-...12-19-11-132Z.txt`, `...-after-l2b-final-...12-43-13-417Z.txt`. Residence p50 **27.8 ms → 0.035 ms**, Chrome playout **90.3 → 37.8–50.6 ms**, `rtp_dropped` **5 → 0**, `capture_overrun` 0, sum of hops **≈171 → ≈99 ms** | e242d9a / ba5e849 / b1a5a33 |
| L2c | The 2f42cc7 ear re-test + control recorded; the gate feature fix; the PulseAudio capture audit; the audio-first loop; the 10 ms Opus benchmark | done | **Closed at `ca05150` (the receipts commit).** The operator accepted L2c there and **skipped the standalone 2-minute ear check on `ca05150`**, combining it with the combined post-F2/F7/F8/F9 check. **Operator's ear on `2f42cc7` (NAT, headphones):** first syllable clean = y, crackle = n, delay only slightly faster (~0.5–0.7 s); a same-machine **Chrome-to-Chrome** control (tab 1 → `openroomd` → tab 2, no WSLg mic) was **~200–300 ms**, isolating the extra ~300–400 ms to the WSLg/RDP capture leg. **Gate:** `4e3d0e1` builds release `openroom-desktop` with `--features audio-device` and `binary-sha.sh` fails a stripped build (`--version` prints `[audio: audio-device]`). **PulseAudio audit:** `pactl` grants the `RDPSource` a constant 10 ms `Source Latency` to cpal's ALSA→Pulse shim and to `parec` alike; the shim adds ~0.19 ms; `libpulse-dev` is absent (no `sudo`). **Loop:** `844d05f` drains the mic before the video decode and polls every 2 ms while publishing. **10 ms framing:** `a4cd206` makes it a `OPENROOM_OPUS_FRAME_MS` opt-in; measured, it halves frame age but Chrome buffers 153/248 ms across two runs, so **20 ms stays the default**. `docs/perf/send-latency.md` now carries the L2c table's missing *sum of measured hops* row (≈99 / ≈113 / ≈202·≈324) and the run-to-run `dev_delay` band (p50 29–58 ms, p95 87–111 ms). Receipts `send-latency-after-L2c-{20ms,10ms,10ms-run2}-2026-11-24T14-*.txt` | 4e3d0e1 / a4cd206 / 844d05f / ca05150 |

**Counts: 7 rows — 7 done, 0 not done.** L2b and L2c are closed above. F2, F7,
F8 and F9 were **P1 prerequisites of Step 4** after the L2c round; this turn wires
all four into `openroom-desktop` (`5fe2d2d`, `cf5058a`, `9bee441`) — see the F-row
table above, where every one is now **done**.

**The acceptance consequence.** The "below 200 ms" target is not reachable by any
change to this repository on this host. Our instrumented share is **≈99 ms**
(99–108 across the four after-L2b runs); the Windows microphone → WSLg RDP input
transport and the Chrome → Windows speaker output cannot be timestamped from
inside WSL, so both are **UNMEASURED** rather than attributed. Step 4 is not
blocked on a code defect here; the ear re-test is the acceptance on top of the
measured sum. The one in-repo framing lever (10 ms Opus) was measured in L2c and
**rejected for the default** — it makes Chrome buffer 150–250 ms (see L2c below).

## Screen share — the media plane and the two client halves (2026-11-28)

Track 2's screen share is split in two: a **control plane** (who may share, who
is sharing, and how every client learns it) and the **media plane** (capture,
encode, SFU routing, the Stage UI). The control plane (SH1–SH5) and the server
media plane (SH6–SH9) landed first; this pass adds the **client halves** — the web
client's capture, second encoded track and Stage (SH10), and the desktop client's
screen receiver and Stage (SH11). Screen share runs end to end in the web
client. The desktop client watches a share, and (SH13) it can now start one
when it has a screen source - an explicit `OPENROOM_SCREEN`, or the real display on a
build with the `screen-wgc` feature - the share control, the `Screen` offer tag and
the screen encoder are wired - and that start path has now been run live end to
end through a real server with the synthetic source
([receipt](perf/raw/screen-live-2026-12-02.txt)).

| # | Item | Status | Evidence |
|---|---|---|---|
| SH1 | Screens are a single-presenter slot with a room policy | done | `openroom-domain/src/room.rs`: `share_policy`, `presenter`, `may_share`, `start_share`, `stop_share`, `set_share_policy`, `clear_presenter_if_gone`, and `RoomError::PresenterBusy { name }`; `Room::restore` heals a presenter who is no longer seated. Tests `openroom-domain::room::tests::{the_default_policy_lets_everyone_share_and_the_slot_is_single (L2063), a_host_only_policy_blocks_guests_but_not_the_host_or_a_cohost (L2097), changing_the_policy_is_host_or_cohost_only (L2123), narrowing_the_policy_does_not_evict_the_presenter (L2138), stopping_someone_elses_share_follows_the_moderation_matrix (L2164), leaving_removing_or_ending_the_room_clears_the_presenter (L2199), share_state_round_trips_through_the_snapshot_and_heals_a_stale_presenter (L2220), a_presenter_keeps_the_slot_when_retrying_after_the_policy_narrows (L2150)}` |
| SH2 | The room service surfaces it as events | done | `openroom-app/src/rooms.rs`: `start_share` (L1131), `stop_share` (L1155), `set_share_policy` (L1175), `share_state` (L1290); `RoomEvent::{ShareStarted, ShareStopped, SharePolicyChanged}` (L170–187). `ShareStarted::changed` and `Left`/`Removed`'s `was_presenter` are decided inside the service's lock, so the HTTP/WS fan-out cannot race a concurrent start into a missed or duplicate `PresenterChanged`. Tests `openroom-app::rooms::tests::{starting_stopping_and_restricting_a_share_produce_events (L2539), a_stage_change_is_reported_only_when_it_happens (L2576), a_second_presenter_is_refused_with_the_holders_name (L2619), a_guest_cannot_change_policy_or_stop_another_presenter (L2635), share_policy_and_presenter_survive_a_restart (L2655)}` |
| SH3 | HTTP endpoints and WebSocket fan-out | done | `openroom-http/src/api.rs`: `POST /api/rooms/{id}/share`, `/stop-share`, `/share-policy`, and `share_policy`/`presenter_id` on `GET .../state`; `PresenterBusy` maps to 409. `openroom-http/src/ws.rs`: both fields on `joined`, and a cleared presenter fanned out when a presenter leaves or is removed. Wire types `ServerMsg::{PresenterChanged, SharePolicyChanged}` and `RoomStateDto::{share_policy, presenter_id}` in `openroom-proto`. A transition and its `PresenterChanged` fan-out are serialised under one `App::stage_order` gate, so the four stage-changing paths (start, stop, remove, socket leave) cannot mutate and then broadcast in the opposite order and deliver an older frame last. Test `openroom-http::smoke::screen_share_is_enforced_over_http_and_fans_out` (smoke.rs) drives start → conflict (409, names the holder) → a retried start (idempotent, no duplicate frame) → policy change → stop → refusal (403) → a stale `stop-share` target (404, whether or not another participant is presenting) over real HTTP and a real WebSocket. Also `a_departing_presenter_clears_the_stage_for_the_room` and `removing_the_presenter_clears_the_stage_but_removing_a_guest_does_not` (a non-presenter's removal must not clear the stage) |
| SH4 | The SDP offer carries a camera/screen tag | done | `OfferBody::video_kinds` in `openroom-proto/src/api.rs`; the `Signaller::offer` seam extended through `openroom-client-media/src/session.rs`, `openroom-client-core/src/http.rs` and `openroom-desktop/src/media.rs`. The SFU reads it (SH7): a `Screen`-tagged m-line binds to a screen route. The web client sends `[camera, screen]` in offer order once a share starts; the desktop client sends camera-only unless it has a screen source (an explicit `OPENROOM_SCREEN`, or the real display on a build with the `screen-wgc` feature), when it sends camera-then-screen (or screen-only on a build with no camera) |
| SH5 | The wire contract is pinned by name | done | `openroom-proto/tests/wire_shape.rs`: `RoomStateDto`'s `share_policy`/`presenter_id` serialise by name, and an old `RoomStateDto` body (no fields) parses to the defaults (`share_policy: all`, no presenter); `joined`'s new fields are asserted and an old `joined` frame (no fields) parses to the defaults; `OfferBody::video_kinds` serialises as `["camera","screen"]` and is omitted when empty |
| SH6 | A dedicated screen-share H.264 encoder profile | done | `openroom-client-media/src/encode.rs`: `Content::{Camera,Screen}`, `OpenH264Encoder::screen_encoder` (`ScreenContentRealTime`; search complexity **High at ≤720p / Medium at 1080p** so the encoder still clears the 24 fps budget; 2–6 threads; scene-cut detection **on** — OpenH264 asks for it on screen content; frame-skip **off** and AdaptiveQuant/BackgroundDetection **off**, so a shared desktop never drops a picture and OpenH264's screen-content warnings are silenced — *revised in 2A-1c*), and the tier constants `SCREEN_1080P`/`SCREEN_720P`/`SCREEN_FPS_{MIN,MAX,DEFAULT}`/`SCREEN_{1080,720}P_BPS`. The camera path is unchanged (`OpenH264Encoder::new` delegates to one shared `build`; camera arm byte-identical). Tests `encode::tests::{each_profile_is_recorded_and_a_screen_encoder_encodes, a_screen_encoder_refuses_an_odd_picture, the_screen_search_effort_tracks_the_tier, the_screen_profile_never_drops_a_picture}` and `tests/screen_codec.rs` (720p and 1080p crisp-text round-trips, opening IDR, forced mid-run IDR) |
| SH7 | The SFU routes a `Screen`-tagged m-line as its own stream | done | `openroom-media/src/sfu.rs`: `Route.{camera_mid, screen_mid}`, `Client.{pub_camera, pub_screen, pub_kinds}`, `accept_offer_kinds` accepting, **for a subscriber**, camera-only or `[Camera, Screen]×n` (any other shape refused); a publisher's tags bind its own m-lines by kind, defaulting to `Camera`. Plus a screen-specific first-keyframe gate and a 1.2 s (`SCREEN_KF_HOLD`) PLI cadence, and screen frames skipped by the camera layer policy by construction (`apply_policy`/`force_layer` stay camera-only). Audio is still forwarded before video. Tests `openroom-media/tests/screen.rs`: `camera_and_screen_coexist_on_different_mids`, `the_screen_is_not_clamped_to_the_camera_layer`, `audio_is_forwarded_under_a_heavy_screen_burst`, `a_subscriber_pli_on_the_screen_mid_is_relayed`, `a_second_screen_pli_inside_the_hold_is_dropped` |
| SH8 | Screen RTP is gated to the authorized presenter | done | `sfu.rs`: `screen_allowed` + `forward`'s pre-write drop, `screen_gated_drops`, `MediaJob::ScreenGate` / `MediaHandle::set_screen_sharing`. `openroom-http/src/api.rs` grants on `ShareStarted`, revokes on `stop_share` and on `Removed { was_presenter }`; `ws.rs` revokes on `Left { was_presenter }`. Default: nobody may forward screen. Tests `unauthorized_screen_rtp_never_leaves_the_sfu` (0 frames, `screen_gated_drops > 0`), `revoking_the_screen_gate_stops_screen_forwarding` (the presenter keeps sending; forwarding stops and the drop counter rises, while the camera keeps flowing), and `a_gated_screen_is_never_asked_for_a_keyframe` (a gated publisher is never PLIed for a screen keyframe — no unbounded 1.2 s (`SCREEN_KF_HOLD`) retry while `screen_waiting_kf` cannot be cleared) |
| SH9 | The screen tier is measured on crisp text | done | Receipt `docs/perf/raw/track2a1-screen-codec-2026-11-28.txt` from `examples/screen_codec_bench.rs` (release, WSL2 x86_64): 1080p PSNR-Y **31.37 dB**, encode 24.7 ms avg / 28.6 ms p95, 34.1 fps wall, 2374 kbps, **0 frames skipped**; 720p **35.68 dB**, 14.4/19.9 ms, 60.7 fps, 1194 kbps, **0 skipped**; dims preserved, opening and forced IDRs decode. **Revised in 2A-1c** from the 2A-1b numbers (32.14/32.37 dB with 62/50 frames skipped): frame-skip disabled, and the 720p search raised to High. A synthetic-text proxy, not an eye check |
| SH10 | The web client captures a display, sends a `Screen` track, and draws the Stage | done | `web/src/media.ts`: `getDisplayMedia` with `contentHint: "text"` (*revised in Step 6*), a transceiver→`{index, camera|screen}` map as the primary path (a mid-position fallback covers an engine that hands back a different wrapper object), `video_kinds` in offer order, `degradationPreference: "maintain-resolution"` and a 6 Mbps / 30 fps sender cap on a 1080p30 default (a hysteretic controller in `web/src/screen-tier.ts` walks a three-rung ladder `1080p30 -> 720p30 -> 720p15` and back one rung at a time on a sustained weak path, after a healthy cooldown - *revised in Step 6B*), and a clean-rebuild renegotiation. `web/src/api.ts`: `startShare`/`stopShare`/`setSharePolicy` (409 `PresenterBusy` preserved as meaning); `web/src/screens/room.ts`: the Stage (`data-layout="stage"`), `#stage-head`, `#panel-share`, the `#b-screen` control and `presenter_changed`/`share_policy_changed` handlers; catalogs 188 = 188 (en/vi). Gate `web/e2e/screen.spec.ts` (8 tests, a real `openroomd` and the real SFU): the host shares and the guest decodes it (asserted from the guest's own RTP counters), the host stops a guest's share from the people panel, a host-only policy disables the guest's control, two network-failure cases (own stop and moderated stop) abort the `/stop-share` POST with `page.route` and assert the in-place report, exactly one POST and no unhandled page error, a capture that never resolves never claims the slot, a peer joining keeps a fullscreen viewer on the same screen tile (the tile id is keyed on the presenter, not the RTP track, and the rebuild keeps the fullscreen element), and a late join plus a stop/re-share keep the viewer's screen — including that the stage holds exactly one screen tile (the presenter's), so a camera-only peer's empty `Screen` m-line cannot paint over the share; the same spec asserts **0 axe WCAG A/AA violations** on the live Stage for presenter and viewer, and again on the Stage with the people panel open (policy control, stop control and the fit/1:1/fullscreen tools on screen at once). Only the browser's display chooser is stubbed (a canvas via `fakeDisplayInit`); the track, encoder, RTCPeerConnection and SFU are real |
| SH11 | The desktop client receives a screen and draws the Stage with a fit choice | done | `openroom-client-media/src/{session,policy,seat}.rs`: `Subscriber::connect_with_screen` (`[Camera, Screen]` per publisher, screen m-line → its own slot), `stage_priorities` (Stage `Focused`, screens `Hidden`, cameras `Visible`), `ShareSignals` (`PresenterChanged`/`SharePolicyChanged` → the media loop). `openroom-desktop/src/{media,tile,grid,screens/mod,screens/meeting}.rs`: `Layout`/`ShareState` + `Event::{Layout,Share}` with a 500 ms share poll that re-ranks priorities, `Fit::{Cover,Contain,Native1to1}` + pan (the Stage offers contain and 1:1; `Cover` stays the grid tile's fit), the Stage with cameras in a horizontally scrolling strip of fixed 16:9 thumbnails (199×112 logical px), and `app.rs` wiring (`Message::Stage`, the two `on_media` arms). Unit-tested (policy table, offer tagging, fit/pan, stage arms) and **exercised against a live two-client server** in `.opencode/zr-cua-loop/iter-8/evidence.md` (WSL2 `openroomd`, a web publisher and the native viewer, Stage checkpoints `01`–`06` plus the received frames); that run found four UI defects — fullscreen kept all its chrome, the 1:1 fit drew five pan controls that could not move the picture, the Stage bar printed the participant id instead of the roster name, and Esc from a fullscreen Stage left the call. The fixes for all four are in `a79e5c2` (clamp + overflow-gated controls, roster names in `Layout`, a chrome-free fullscreen Stage with Esc restoring the window first); their live re-run is `.opencode/zr-cua-loop/iter-9/evidence.md` (8 checkpoints; `diag-visual.md` and `diag-media.md` both PASS), which shows the four fixes: the chrome-free fullscreen Stage, one `Esc` back to a windowed meeting, the bar reading `WebHost`, no pan row for a picture that fits and the five buttons only when the Stage is smaller, and the share-ended restore. Two limits are recorded there: the 1:1 pan could not be shown moving because the decoded 170x106 picture is smaller than the 1:1 device cell (the documented HiDPI approximation), and the latency pair is unusable because the re-share published no screen track. The desktop display-capture backend exists (SH12) and is wired to the share control (SH13), so the desktop can start a share as well as watch one; that start path was later run live end to end with the synthetic source (SH13, [receipt](perf/raw/screen-live-2026-12-02.txt)) |
| SH12 | A Windows display-capture backend behind the `Capture` seam | done (backend); wired (SH13) | `crates/openroom-client-media/src/screen_wgc.rs` (feature `screen-wgc`, Windows-only): COM MTA, a BGRA-capable D3D11 device (hardware, WARP fallback), the WinRT `IDirect3DDevice`, the chosen monitor's `GraphicsCaptureItem` (the 2026-12-02 probe opened the primary), a free-threaded `Direct3D11CaptureFramePool`, a per-pull copy to a reusable STAGING texture, one `Map`, and `src/screen.rs` converting BGRA8/BGRX8 to I420 (BT.601 limited range, 2x2 chroma average, padded stride). `examples/screen_probe.rs` opened this host's primary display on 2026-12-02: 1920x1080, **29/30 frames**, pixel luma 16..235 with 219 distinct values, the written luma plane readable as the live desktop ([receipt](perf/raw/screen-wgc-2026-12-02.txt)); MSVC clippy rc=0. Converter tests `screen::tests::*` (5 BGRA-to-I420 tests on Linux at the receipt's commit; the module now holds 15 with the SH13 `fit_even`/`bgra_to_i420_fit` tests counted). The start-share wiring is SH13. A monitor-and-window picker now exists (SH13: `CaptureTarget`, `TargetLabel`, `ScreenSource::targets`, `WgcScreen::open_target`), and a mid-share size change is now handled by recreating the frame pool rather than by a reopen; a mid-share change of the shared **target** (switching monitor<->window while live) remains out of scope, and the Wayland portal does not exist |
| SH13 | The desktop starts a share: control, offer tag, claim and encoder | done (wiring), **run live (synthetic source)** | `openroom-client-core/src/http.rs`: `ShareClaim`, `Api::start_share` (`POST /share`), `Api::stop_share` (`POST /stop-share`), `exchange_no_body` (a 2xx with no body is success). `openroom-client-media/src/screen_source.rs`: `ScreenSource::{from_env, from_target, parse}` over `synthetic`, `fault:open`, `fault:mid` and `wgc` (Windows + `screen-wgc`), with `FaultScreen` doubles, `CaptureTarget::{Primary, Monitor(u32), Window(u64)}`, `TargetLabel::{Monitor { number, size, primary }, Window { title }, WholeScreen}`, and `targets()` enumerating the attached monitors (primary first) then the capturable top-level windows; `screen_wgc.rs` resolves `open_target` (`Primary` through `MonitorFromPoint`, `Monitor(i)` through `EnumDisplayMonitors`, `Window(hwnd)` through `CreateForWindow`) and labels each `display_targets` row with its size and primary flag, or the window's already-clean single-line title. `openroom-client-media/src/publish.rs`: `Sender::connect_with_video_and_screen` tags the offer `[Camera, Screen]` in m-line order, the screen is a single stream (no simulcast or rid), `write_screen`, `has_screen`, screen counters, and a screen PLI that sets one mask bit. `openroom-client-media/src/send.rs`: `ScreenPacket` and `PacketSink::write_screen`. `openroom-desktop/src/screen.rs`: `ScreenRuntime<F: Floor>` (`Floor::claim`/`release`, `ShareNotice`, Idle/Claiming/Sharing, a mid-share loss releases the floor, and a live window share whose window closed reports `ScreenEnd::TargetClosed`/`ShareNotice::TargetClosed` rather than a failure), the `ScreenSend` capture thread (opens the source on its own capture thread, `fit_even` into 1080p, `OpenH264Encoder::screen_encoder`, an explicit stop flag and a dropped-queue check), and `source_from_env` (an explicit `OPENROOM_SCREEN`, or the real display on a build with the `screen-wgc` feature, which exports `SCREEN_WGC`; a build that cannot capture offers no screen source, and the dock draws the control disabled). `openroom-desktop/src/media.rs`: `Event::Screen(ScreenReply)` with `target_closed`, `Command::SetScreen { on, target }`, `HttpFloor`, `report_screen`, `apply_share`, a drain after the camera, and a teardown that gives the floor back. `openroom-desktop/src/app.rs` / `screens/meeting.rs`: `share_targets`/`share_target`, `share_picker_open`, `ToggleShare` always opens the target picker (a `Screens` section and a `Windows` section, with Refresh and Cancel), `Message::{StartShare, CloseSharePicker, RefreshShareTargets}` starts the chosen row, the dock's status line names the active target (and a closed window ends with `RoomShareWindowClosed`), plus `screen.rs`'s `PreviewSlot`/`PreviewFrame` and `Meeting::local_stage` so a local presenter's own frame draws on the Stage; the capture loop is paced to an absolute deadline and stamps each access unit with its capture wall clock. `i18n.rs`: en/vi labels, including the picker's title, section headings, Refresh/Cancel, active-target line, closed-window notice, primary marker and whole-screen row; a monitor row's facts are only a size and a flag, so a Vietnamese session's picker is Vietnamese (pinned by `openroom-desktop::screens::meeting::tests::the_picker_names_a_display_in_the_meetings_language`; a window row is its title, cut to one line by `a_long_window_title_is_cut_to_one_line`). Unit tests: `openroom-desktop::screen::tests::*` (19; 10 drive a floor double over the synthetic/fault source doubles, 1 pins the PLI bit's read-and-clear, 1 pins `open_source` on both arms, 1 pins the chosen target reaching the open factory, 1 pins a restart opening the display chosen for the second share, 1 pins the preview frame's publish-and-clear, 3 pin the pacer arithmetic itself (an early loop waits the remainder, an on-time or slightly late loop does not sleep, a loop a whole interval behind resyncs instead of bursting), 1 pins that a paced share stamps each access unit with its capture clock on the wire), `openroom-client-media::screen_source::tests::{targets_always_offer_a_display_and_name_the_primary_first, off_windows_the_one_display_is_the_whole_screen}`, `openroom-client-media::publish::tests::{a_screen_offer_tags_camera_then_screen_and_layers_only_the_camera, a_camera_only_offer_tags_one_camera_and_no_screen}`, `openroom-client-core::http::tests::{starting_a_share_claims_the_slot_at_the_share_route_with_the_credential, a_share_answer_that_omits_the_presenter_id_reads_as_no_one_named, stopping_a_share_names_the_target_in_the_wire_body, a_bodyless_stop_share_success_is_still_success, a_share_the_server_refuses_keeps_its_class}`, and the dock/claiming/offer media tests
`openroom-desktop::media::tests::{a_dispatched_start_reports_claiming_before_the_floor_answers, a_meeting_starts_with_the_share_control_its_offer_can_back, a_product_meeting_publishes_only_when_it_has_a_screen_source, a_rule_change_is_reported_by_a_publisher_that_has_a_microphone, a_microphone_publisher_reports_its_first_reply_once_the_rules_arrive, a_meeting_offer_pairs_the_publisher_the_screen_and_the_reply, every_publisher_carries_a_microphone_now, share_notices_map_to_the_docks_states, the_screen_control_file_reads_only_start_and_stop, a_chosen_display_reaches_the_share_command}`, and `openroom-desktop::screens::tests::a_local_share_draws_its_own_preview_on_the_stage`.
**Run live** (2026-12-02, [receipt](perf/raw/screen-live-2026-12-02.txt)): with
`OPENROOM_SCREEN=synthetic` and `OPENROOM_SCREEN_CONTROL`, the desktop claimed the presenter
slot through `openroomd`, the SFU routed a `Screen`-tagged stream a real Chrome
decoded into a `tile-remote-screen-...` at 1920px, and `stop` released the floor
with the frames ceasing (inbound video frames 12 -> 0). The source is synthetic,
so WGC capture through the wire and the manual rows 21-26 (a person on a real
display) stay UNVERIFIED. The always-open share picker (screens and windows) and the closed-window end
landed 2026-12-03; the local self-preview and the deadline pacing landed after
that run. All four are unit-tested, and none has been observed live yet. |

**Verified this pass.** Receipt
[`perf/raw/track2a1-gate-2026-11-28.txt`](perf/raw/track2a1-gate-2026-11-28.txt)
holds the literal output: `cargo fmt --all -- --check` → `fmt_rc=0`; `cargo clippy
--workspace --all-targets -- -D warnings` → `clippy_rc=0`; `cargo test --workspace`
green in **both** deployment modes (`OPENROOM_AUTH_MODE=anonymous` and `accounts`):
**646 passed / 0 failed** each (`test_rc=0`), including the new encoder,
screen-codec, render-governor and SFU screen tests. (Two earlier runs of this
same tree each flaked the documented **F1** `send_video` quiet-window test, once
per auth mode — the receipt's `anonymous` and `accounts` sections are green
re-runs, not the flaked output.) The same receipt holds the Windows **MSVC**
target clippy (`+1.100.0-x86_64-pc-windows-msvc --target x86_64-pc-windows-msvc`,
`msvc_clippy_rc=0` under `vcvars64`); the host's default Windows toolchain is GNU,
so that check names the toolchain and target explicitly.

- **Unverified / Mock:** the desktop's start-share path (SH13) has now been
  run live end to end through a real server with the synthetic source
  ([receipt](perf/raw/screen-live-2026-12-02.txt)); what is **not** yet run live
  is WGC capture through the wire (both a monitor and a top-level window), the
  dock's share picker (screens and windows), the local self-preview and the
  deadline pacing (the last three are unit-tested and postdate that run), and the manual rows 21-26 (a person on a real
  display) stay UNVERIFIED. The capture
  backend itself is
  **Verified** by the SH12 device run
  (`perf/raw/screen-wgc-2026-12-02.txt`). The desktop's receive and Stage path
  is **Verified** by
  the live two-client run in `.opencode/zr-cua-loop/iter-8/evidence.md` (WSL2
  `openroomd`, web publisher, native viewer; the four UI defects that run found are
  fixed in `a79e5c2` and re-run in
  `.opencode/zr-cua-loop/iter-9/evidence.md` (both diagnoses PASS), while the
  same harness limits what that run could show: the WSL NAT hop caps the
  decoded screen at ~292×318 for the
  960×1040 window it shared (`iter-8/evidence.md:38`), so the picture is readable
  but not sharp there. The web client's end-to-end gate runs a real screen track
  through a real `openroomd`, but the browser's display chooser is stubbed to a canvas
  (`getDisplayMedia` cannot open a real desktop in headless Chrome); the encode,
  `RTCPeerConnection`, SFU route and decode are all real. The "crisp text +
  smooth motion" bar is **measured** (SH9) on synthetic text and asserted
  end-to-end only by frame counts, not judged by eye.

**Not done — WGC through the wire, the Wayland portal and the eye check.** The web client
now captures, sends and draws a screen end to end (SH10), and the desktop client
receives and draws one (SH11). The iter-9 live re-run is done
(`.opencode/zr-cua-loop/iter-9/evidence.md`; both diagnoses PASS). The Windows
display-capture backend is in the tree and opened this host's primary display
(SH12), and the desktop's start-share path is wired (SH13: the control, the
`Screen` offer tag, the claim and the screen encoder) and has now been run live
end to end through a real server with the synthetic source
([receipt](perf/raw/screen-live-2026-12-02.txt)). Remaining: a live desktop share
from a real display (WGC through the wire) with a person pressing the dock
control - what the manual rows 21-26 need - a live look at the share picker (screens and windows), the local
self-preview and the deadline pacing, and
the by-eye sharpness check on a real desktop;
the "crisp text + smooth motion" bar in
[`feature-roadmap.md`](feature-roadmap.md) is measured on synthetic text (SH9),
not judged by eye.

## System audio on a share - W2-L6 (2026-12-06)

A Windows product build can now carry the machine's own speaker output with a
screen share. The dock picker gains a "share system audio" checkbox and a live
cue; ticking it starts a WASAPI **process-loopback** capture
(`crates/openroom-client-media/src/loopback_win.rs`, feature `audio-device` +
Windows) with `PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE` on our own
PID, so the room's own voices - rendered through this process' audio session -
are never re-captured and echoed back. The capture is downmixed to mono,
resampled to 48 kHz into a bounded lock-free SPSC ring (16 384 frames = 341 ms,
drop-oldest), and the send thread sums it into the microphone frame **after**
AEC3 and RNNoise and **before** the Opus encode. So music never passes through
the speech DSP, a microphone mute silences the voice without muting the share,
and a strict host mute silences both.

The capture is opened on a rising edge and torn down on a falling edge after a
10 ms fade; a 250 ms wall-clock bound (`loopback_stop_due`) stops it even if the
send path has stopped being pumped, so it cannot outlive the share. It runs only
while `sharing && share_audio && supported && !host_muted`. Capability is
reported by the thread (`ShareAudioReply::available`), not read from a `cfg!`
global, so a build without the backend draws the localized
`RoomShareSystemAudioUnavailable` notice and no cue.

Gate: **verdict PASS**, every step rc=0, `test-anon`/`test-accounts` **950
passed** each. Receipt: [`perf/raw/w2-l6-system-audio-2026-12-06.txt`](perf/raw/w2-l6-system-audio-2026-12-06.txt).
The gate's `audio-device` step is a mingw cross-check that **skips on this
host** (no `x86_64-pc-windows-gnu` target or `dlltool`), so the authority for
the Windows backend is the native MSVC clippy, which is rc=0 for
`openroom-client-media --features audio-device` and for
`openroom-desktop --features audio-device,camera-mf,screen-wgc`. That MSVC step
caught a real defect the Linux gate could not: reading the `packed(1)`
`WAVEFORMATEXTENSIBLE.SubFormat` as a reference (`E0793`, UB); it now reads
unaligned into a local.

**Unverified:** no live Windows run with a browser playing audio has been made,
so nothing here is an acoustic result - rows 27-29 of
[`desktop-manual-checklist.md`](desktop-manual-checklist.md) stay UNVERIFIED,
and neither the far-end mix nor the exclusion of the room's own voices has been
heard.

## Room entry when the host is alone - W2-A-FIX1 (2026-12-07)

`openroom-desktop` could not enter a room it had just created. `media::run_inner`
built the publisher list from the roster and returned `Err("nobody else is in the
room yet")` when it was empty - always true for a host who has just created a room
- so the media thread died before opening the seat, and `Event::Failed` reached
neither the log nor a pixel (`screens/meeting.rs` never drew `app.notice`). The
subscriber's offer fixes its publisher set for the call and the client does not
renegotiate, so the receive half is now deferred: while the roster names only this
client the loop runs the seat, camera, microphone and every dock command, and the
subscriber/pipeline is built by `install_receive` the moment a second participant
appears. `App::new` also seeds the welcome form from `OPENROOM_ROOM`/`OPENROOM_NAME` (an
invitation link still wins), and the meeting draws `app.notice`. A build that
fails is retried on a 2 s timer, and an immediate retry is taken only when the
roster differs from the last failed one, so presence churn (a speaking or chat
frame) cannot spin offers; that decision is a pure `deferred_decision`,
unit-tested in `media.rs`.

Gate: **verdict PASS**, every step rc=0, `test-anon`/`test-accounts` **956 passed**
each (six over W2-L6's 950: the five new `media::tests` for the retry decision and
the new e2e test). Receipt:
[`perf/raw/w2-a-fix1-empty-roster-2026-12-07.txt`](perf/raw/w2-a-fix1-empty-roster-2026-12-07.txt).

**Unverified:** no fresh live Windows run, and no media flows through the deferred
subscriber in the e2e (the guest joins and opens a seat, which makes the host
build the subscriber and emit `Layout`, but the guest publishes nothing, so the
SFU answers with `pub_id = 0` routes). The fix is proven by the e2e test
`a_host_alone_in_its_own_room_enters_without_a_failure` (a real `openroomd`, a real
media thread entering an empty room, then a guest joining and the deferred
subscriber coming up) and by code reading.

## A camera-off peer froze and PLI-stormed the SFU - FIX-L1 (2026-12-07)

Turning a camera off left the peer's tile frozen on its last decoded frame and
the off publisher PLI-stormed: the operator's log shows +532 PLIs in 2.6 min
while `camera=Off`, and `pli_to_keyframe_ms_max=163006.4` when one keyframe
finally answered a request that had been pending across the whole gap. Four
layers each kept it alive. The desktop publisher never reported its own
`camera_off` - the only client-side `MediaState` echoed the room's last word -
so `RosterEntry.camera_off` stayed false for a desktop peer and both renderers
kept drawing the last decode. The SFU's `retry_keyframes` re-asks every 300 ms
and its inactive-rid guard is bypassed exactly when a publisher looks fully idle,
which a camera-off publisher always does; the SFU gated audio and screen but not
camera. And `video.rs` armed `pending_pli` before its camera-state branch, so
the off gap was billed as request-to-IDR latency.

The fix: `Outbox` keeps this client's own camera truth and sends it in one
`MediaState` with the mic truth that already stands (`MicSignals::mic_muted`, so
a camera report can neither spend an allow-mode host mute nor claim an open mic),
and both camera entry points call one `apply_camera_control`, so the
`OPENROOM_CAMERA_CONTROL` driver reports exactly as the dock does; the join seed
yields to `Joined` (a host mute already stated is never spent by a stale lobby
answer), the supervisor's own transitions report too, so a camera lost
mid-meeting (or one that came back) reaches the room, and a build with no camera
reports off rather than a phantom on;
`retire_camera_preview` bumps a self-view stop epoch and clears under the slot
lock, so a frame taken before a stop cannot republish; `purge_camera_slots` drops
a peer's camera slot when the roster says off; the web tile hides its `<video>`
behind a `.cam-off` class; the SFU gains a `video_disabled` gate at its single
PLI choke point, fed from `ws.rs`, with the relay count moved behind an actual
request; and `video.rs` counts an off-window request (armed or arrived) as
`pli_ignored`, arms nothing, and forces one IDR on all layers when the camera
returns.

Gate: **verdict PASS**, every step rc=0, `test-anon`/`test-accounts` **966 passed
each** (ten over W2-A-FIX1's 956: the new epoch, purge, e2e, SFU-gate and the
three `enforcement.rs` tests, plus the camera-report, device-transition and
join-seed tests the review rounds added). Receipt:
[`perf/raw/fix-l1-camoff-pli-2026-12-07.txt`](perf/raw/fix-l1-camoff-pli-2026-12-07.txt).

**Unverified:** no live Windows run, so the frozen tile and the `163006.4` ms
latency remain pre-fix evidence. The desktop report path is proven by a new e2e
(a real `openroomd`, a real media thread, the room's own snapshot coming back with
`camera_off`), and the camera gate by in-process UDP peers - not by the desktop
client against the SFU with a live browser viewer.

## The camera self-view is choppy and the device is the cap - FIX-L2 (2026-12-07)

A live Windows run showed the operator's own camera as "delayed / very choppy" on
loopback while the desktop sent 155 frames in the first 10 s (15.5 fps with the camera's
warm-up, then 16.6-16.7) and
`pli_keyframes` climbed 35 -> 114. Two of the three candidate explanations are
disproven. The RTP clock cannot drift: `rtp_ms` is `Instant::elapsed` taken once
per frame (`video.rs:547`), `publish.rs:346` turns it into `MediaTime`, and str0m
rebases to 90 kHz, so the delta is 5400 ticks at this camera's 60 ms gap and 2970
at 33 ms - never a nominal 3000. The keyframe count is not a storm: the only
storm in the log is the camera-off one FIX-L1 fixed, and after the resume the
publisher answers one keyframe per ~6.8 s, below its own 3.6 s IDR cadence, with
its invariant exact at `94 = 79 + 15 + 0 + 0` and `pli_pending=0`; a forced IDR
can never be skipped, so the frame-skip flag cannot move that counter either.

What is left is the device, and it is measurable from the tree now:
`camera_probe` gained a five-second cadence phase because its fixed-33 ms loop
reads a 60 ms device as "50% pull success" rather than as 16.67 fps. On this
host's camera it delivers **31.14 fps at 640x360** (the size the product asks for,
`camera.rs:42-43`) and **10.15 fps at 1280x720**, then settles to **16.67 fps
after ~20 s** - and an interleaved 3x10 s A/B showed that an 8 ms retry on a
missed tick recovers no more than one frame once it has (44-52 retries, 167 hits
against 185 then 166), so the
pull loop tracks the device rather than capping it.

The one candidate change, camera `.skip_frames(false)`, was implemented, tested
and then **rejected on measurement**: OpenH264 warns that no bitrate can be
controlled without the skip, and a full-motion 320x180 source spends **3990 kbps
against a 180 kbps target** (640x360: 16127 against 600). All six modes were then
measured under the same config and none does both - `Quality` 3983/16093,
`Timestamp` 3983/16097, `RC_OFF_MODE` 9543/38103, `Bufferbased` errors after 11
pictures, `BitrateModePostSkip` errors on the first - so "never drop a picture"
means "ignore the budget", and the always-on `q` layer at 180 kbps would become a
~4 Mbps one. Nothing behavioural ships.

What does ship: `media_clock`, the one conversion all three writes make, and
`the_video_clock_follows_the_wall_clock_not_the_frame_count`, which calls that
function (not a restatement of it) and adds 1021 ms of irregular gaps summing to
exactly `1021 * 90` ticks - the producer's `Instant::elapsed` stamp is another
crate and not covered. Also `the_camera_profile_spends_pictures_to_keep_its_budget` (fewer
than half the pictures come back **and** the layer stays inside 3x its budget;
flipping the skip fails it with "gave up 120/120 pictures"), the measured trade
recorded beside the code in `encode.rs`, and the `camera_probe` cadence phase plus
its paragraph in `docs/desktop-manual-checklist.md`. Receipt:
[`perf/raw/fix-l2-camframe-2026-12-07.txt`](perf/raw/fix-l2-camframe-2026-12-07.txt).

Gate: **verdict PASS**, every step rc=0, `test-anon`/`test-accounts` **968 passed
each** (two over FIX-L1's 966 - the two tests this task adds), elapsed 581.6 s. The gate ran
four times: one red on the first draft on a load-sensitive `gap < 60 ms` assertion (recorded in
the receipt, which also records that it passed 3/3 run alone), then three green - pre-review,
after round-1 fixes, after round-2 fixes. Run 3 is the one `docs/perf/gate-latest.txt` holds.

**Unverified:** why the device settles at 16.67 fps - its own exposure/power
behaviour or its USB pipeline; the probe cannot separate them, and the
operator-side next step is a camera setting (lock exposure, raise light, or a
different device), not a patch. The screen arm's pre-existing
`.skip_frames(false)` cost was not re-measured either (screen content is mostly
static, so it is a separate question).

## The fullscreen Stage froze upstream of the client, and the Pre-Join Join button was pushed off the default window - FIX-L3 (2026-12-08)

Three findings: the operator's fullscreen-freeze run, the real Pre-Join blocker it
surfaced, and a read-only audit of the web client's screen share.

**The fullscreen freeze is not in our code.** The operator pressed the in-app
**Fullscreen** button while viewing a locally-shared screen (a Chrome window on
the same monitor) and the shared picture froze while Chrome kept playing; leaving
fullscreen resumed it. A temporary `diag:`-instrumented build answered the three
candidate explanations in one run. It had not stalled: through both long fullscreen
holds the presenter kept drawing and presenting at the display rate
(`view=prepare=render=presented=288` every 2 s, 288 ~= 144 fps), while the
captured picture alone stopped advancing - `frames=0` with `last_frame_seq`
pinned at `249` for 40 s (hold 1, 23:06:33..23:07:13) and at `592` for 22 s
(hold 2, 23:07:43..23:08:05). The instant the shared window was un-occluded the
frames resumed **while still fullscreen** (`23:07:17`: `frames=46`,
`last_frame_seq 249 -> 254 -> 300`). On a single monitor, entering fullscreen
sizes `openroom-desktop` to the whole display and occludes the locally-shared Chrome
window behind it; Chromium's Windows `NativeWindowOcclusionTracker` stops
painting an occluded window, so Windows Graphics Capture delivers no new frames.
The stall is upstream of the client. Nothing behavioural ships from it; the
instrumentation was reverted to clean `91730e9`. The same run also holds the
camera-off behaviour FIX-L1 fixed: `pli_requests=0 pli_suppressed=0` with
`camera=Off` across the run, with a peer connected. Receipt:
[`perf/raw/fix-l3-fullscreen-occlusion-2026-12-08.txt`](perf/raw/fix-l3-fullscreen-occlusion-2026-12-08.txt).

**The real blocker: the Pre-Join lobby's Join control could be pushed off the
window.** The operator joined an existing room at the shipped `980x640` window,
landed on the Pre-Join lobby, and could not see any control to enter the room; the
log shows the window at `980.0 x 640.0` and the operator having to drag it taller
(to `980.0 x 784.8`) before the room could be entered. The lobby drew its body -
the hero, the room, the `240` px preview well, the mic meter and the device card -
and the Back/Join row as **one flat column**, so the row sat below the fold when
the content was taller than the window. The screen now splits into a
**scrollable body** and a **pinned action bar**: the `prejoin::body` column
scrolls, and `prejoin::actions` (Back left, Join right) is fixed under it inside a
bounded `620` px column, so Join can never be pushed off the bottom of a short
window. Everything W2-L3 ships is intact - the mirrored camera preview, the live
mic RMS meter, the Test-speaker tone, the Mic/Speaker/Camera selectors, the
Mic/Camera toggles that carry into the meeting, and the error/locked-room notices.
Pre-Join is reached only by the **join** path (`to_prejoin`); **Create room**
lands on the Share/invite screen (`on_net`'s `Created` arm calls `open_share`,
not the lobby), so the fix covers every entry that does reach the lobby.

**The web client does implement screen share; the "no control" report is not a
missing feature.** A read-only audit of `web/` (no edits) found `getDisplayMedia`
in `acquireScreen` (`web/src/media.ts:148`) published by `publishScreen`
(`web/src/media.ts:242`), a dock button in `web/index.html:364` wired at
`web/src/screens/room.ts:118`, and a real transport (`POST /share`,
`/stop-share`, `/share-policy` in `web/src/api.ts:201`), proven end to end by
`web/e2e/screen.spec.ts`. The button is never hidden - only **disabled** when
there is no camera stream or the role may not share
(`web/src/screens/room.ts:722`), and a dock narrower than its content scrolls
horizontally (`web/src/styles/screens.css:766`). So FIX-L4 is a state/affordance
investigation (a disabled button, a scrolled dock), not a re-implementation; this
FIX-L3 audit made no `web/` edit (the fix is FIX-L4 below).

**Unverified:** the occlusion mechanism is inferred from the correlation above plus
Chromium's documented occlusion behaviour - the instrumentation cannot see inside
Chromium; the run had a single monitor, so the multi-monitor case (where the shared
window could stay un-occluded) was not exercised; and the instrumented counters no
longer exist (the patch is reverted), so the numbers cannot be re-derived from the
shipped build.


## A denied camera left the web Share screen control dead, and the dock's Invite glyph read as Share screen - FIX-L4 (2026-12-08)

The state/affordance question FIX-L3 left open, answered. A live browser test at
`http://localhost:8080` joined as view-only - the room banner read `No local capture
(NotAllowedError: Permission denied) - you can still see and hear others.` - and the
operator could not share a screen, reading the bright button as "Share screen" and
the dimmed one as something else.

**The defect was ours, in the shell.** The dock's Share screen control (`#b-screen`)
was disabled whenever `media.getLocalStream() === null`
(`web/src/screens/room.ts:722`), so a **denied camera** - a permission unrelated to
`getDisplayMedia` - silently killed screen sharing, even though the browser could
still have captured the display. The same audit found the **Invite** button
(`#b-share`, `room.invite`) drew `ICONS.share` - a monitor rect with an up-arrow and
a stand (`web/src/icons.ts:21`), a share-screen pictogram - while the real share
button drew a plain monitor, so the two read backwards. (Invite Link's own control,
the header `#b-copy`, already used the chain link.)

The fix drops the camera term: `room.ts` replaces `mayShare()` with
`shareBlockReason(): string | null`, which disables the control only when the
browser has no `getDisplayMedia`, another seat holds the single presenter slot, or a
guest is in a `host_only` room, and uses that reason as the control's `aria-label`
and `title`. A seat not yet in the roster (the window between `enterRoom` and the
`joined` frame) shows the neutral `room.shareScreenStart` label rather than the
host-only string, which the roster's arrival then replaces. `web/src/media.ts` lets
`publishScreen` run without a local stream and
emits the SFU's camera+screen+audio shape with the **camera and audio m-lines
carrying no track** when the capture did not produce one; read-only research against
`crates/openroom-media/src/sfu.rs` shows the publisher path does no track/m-line
validation and a silent camera mid is the ordinary "camera off" case, so **no Rust
file changed**. The icons are disambiguated: `#b-screen` draws the share-screen glyph
in both states (the accent tint carries "presenting", not a slashed monitor),
`#b-share` draws the person glyph, the header `#b-copy` keeps the chain link, and
the header icon buttons gained the `title` their `aria-label` already had. The control
no longer swaps its glyph for state, so the now-unused `screenOff` glyph was removed
from `web/src/icons.ts` (`monitor` stays - it is the system-theme glyph in
`web/src/theme.ts:40`). One new catalog key, `room.shareUnsupported` (EN + VI), takes
the catalogs to 196 = 196 and
`docs/ui/vi-review.md` was regenerated.

**Verified:** `npm run typecheck` (the `web/scripts/build.mjs` bundle step + `tsc --noEmit`) rc=0;
`scripts/e2e.ps1 -NativeServer -Spec screen.spec.ts` against the native MSVC
`openroomd.exe` stamped `22a5d45` on real headless Chrome -> **10 passed (1.0m)**, with the
new case `web/e2e/screen.spec.ts:712` (a `NotAllowedError` window keeps `#b-screen`
enabled, publishes the display, stops with exactly one `/stop-share` POST, and - at
`screen.spec.ts:781` - leaves no publisher holding the now-ended screen, which is
what the loosened `stopScreenPublish` guard closes). While the share is held, the
other seat's control is disabled with the busy reason, asserted at
`screen.spec.ts:756`. The host-only disable-reason tooltip is asserted at
`screen.spec.ts:283`, and a second new case - `web/e2e/screen.spec.ts:816` under the
`test.describe` at `:793` - stubs `getDisplayMedia` to `undefined` and asserts
`#b-screen` is disabled with `room.shareUnsupported` as its `title` and `aria-label`.
The negative proof ran for each new assertion: with the old clause restored, the
camera-denied case fails at `expect(locator('#b-screen')).toBeEnabled()` (received
`"disabled"`); with the `stopScreenPublish` guard back to
`if (!pubpc || !localStream) return;`, it fails at `screen.spec.ts:781`
(`toEqual([])` received a surviving screen publisher - `bytes: 55947, frames: 10`);
with the busy branch disabled, the camera-denied test alone fails at
`screen.spec.ts:756` (`toBeDisabled()` received `enabled`); with the
`shareUnsupported` branch disabled and the `#b-copy` `data-i18n-title` removed, the
suite is **2 failed** (the header tooltip received `""` at `screen.spec.ts:736`, and
`toBeDisabled()` received `enabled`) then **10 passed** restored. Receipt:
[`perf/raw/fix-l4-web-screen-2026-12-08.txt`](perf/raw/fix-l4-web-screen-2026-12-08.txt).

**Unverified:** no live operator re-test was made this round (the evidence is the E2E
suite above); the 96 tracked audit screenshots under `docs/ui/screenshots/` were not
regenerated, so their meeting-state captures still show the pre-FIX-L4 dock glyphs
(they are rewritten only by `scripts/e2e.ps1 -Audit -UpdateDocs`); and the dock
narrower than its content still scrolls horizontally
(`web/src/styles/screens.css:766`) - that is the prototype's own dock behaviour and
was left unchanged, so FIX-L3's "scrolled dock" note stands as a non-defect.

## A hot-unplugged microphone stayed dead (WASAPI `RPC_E_CHANGED_MODE`), and a switch that fell back ticked the wrong device - FIX-L5 (2026-12-08)

The live run at `32c8ee6` opened the microphone's specific device
(`wasapi:{0.0.1.00000000}.{c9659a22-...}`) at meeting start. A hot-unplug of it killed the
microphone for the rest of the meeting - the reopen on the system default failed with
`default input config: Failed to get audio client: Cannot change thread mode after it is set.
(os error -2147417850)` (`RPC_E_CHANGED_MODE`, `0x80010106`) - and the dock kept ticking the
removed device. Two defects, one task.

**Defect 1, the apartment.** cpal 0.18.2 opens a **default** device through
`ActivateAudioInterfaceAsync` (`cpal/src/host/wasapi/device.rs:571-593`; only the `Specific`
arm uses the apartment-agnostic `IMMDevice::Activate`). cpal initialises COM on first use as
STA (`cpal/src/host/com.rs:18`) and its `DefaultDeviceMonitor` notification callbacks run on
Windows thread-pool threads (`stream.rs:139-181`), where `get_current_default` ->
`com_initialized()` makes a pool thread STA. With the process also in an MTA - which it is,
because the camera (`camera_mf.rs:260`), screen (`screen_wgc.rs:389`) and loopback
(`loopback_win.rs:75`) guards each `CoInitializeEx(COINIT_MULTITHREADED)` - the default
activation is dispatched onto that STA pool thread and fails with `RPC_E_CHANGED_MODE`, while
a specific device keeps working. This is upstream `RustAudio/cpal#1402` (open; cpal 0.18.2,
Windows 11). The fix, in `device.rs`, resolves `DeviceSelection::Default` to the current
default's id and reopens it through `device_by_id` (a specific `IMMDevice`) in both
`input_device_for` (`:375`, `Default` arm `:378`) and `output_device_for` (`:394`, `Default`
arm `:397`) and both `describe()`s (`:1054`, `:1229`); every product open (`CpalPlayback::open`
`:1019`, `CpalCapture::open` `:1175`) routes through them, so `ActivateAudioInterfaceAsync` is
never called and cpal registers no `DefaultDeviceMonitor` (the pool-thread poisoner). `Default`
is still re-resolved on every open.

**Defect 2, the false tick.** `switch_with` (`media.rs:321`) returned its device and the
fallback reason but dropped the selection the open actually landed on; `switch_mic`
(`media.rs:380`) and the speaker switch logged and committed the **requested** pick even
after falling back to the system default (or degrading to silence), and `Event::DeviceNotice`
(`media.rs:2340`) carried no selection for the app to correct the modal's tick. `switch_with`
now returns `Switched { device, effective, fallback }` (`media.rs:307`), every caller commits
`effective`, and `DeviceNotice` gains `selection: Option<DeviceSelection>` which `app.rs`
(`on_lobby` `:1445-1446` and `on_media` `:1637-1638`) commits to
`app.mic_device`/`app.speaker_device` - so a fallback moves the tick to the System default row
instead of leaving it on a device that is not open. A swap the send path **rejects** (or the
speaker mixer refuses) keeps the previous device open, so `switch_mic` now takes the selection
in force and its rejection notice carries it (`media.rs:423-428`; the speaker refusal
`:3216-3224`) rather than `None`, which had left the modal ticked on the pick that failed.

**Verified:** `cargo fmt --check` (both crates) rc=0; `cargo clippy --all-targets --features
audio-device,camera-mf,screen-wgc --target x86_64-pc-windows-msvc -- -D warnings` rc=0 for
`openroom-client-media` and `openroom-desktop` (growing `build_publisher`'s return tripped
`clippy::type_complexity`, now the named `BuiltPublisher` struct, `media.rs:2056`;
`build_publisher` `:2066`). Tests on MSVC, exact commands and counts as run: `cargo test
-p openroom-client-media --lib --features audio-device,camera-mf,screen-wgc --target
x86_64-pc-windows-msvc a_default_pick` -> `2 passed; 0 failed; 347 filtered out`; `cargo test
-p openroom-desktop --features audio-device,camera-mf,screen-wgc --target x86_64-pc-windows-msvc
<name>` for `a_mic_fallback_notice_commits`, `a_speaker_fallback_notice_commits` and
`a_lobby_notice_commits` -> `1 passed; 0 failed; 341 filtered out` each. Five red-on-revert
proofs, each failing exactly its target then passing restored - the committed assertion line
first, the reverted-tree panic line in parentheses:
`a_default_pick_opens_a_specific_device_not_cpal_async_default_handle` (`device.rs:1866`;
restoring `host.default_input_device()` fails the input `assert!` at `:1873`, panic `:1874`,
with `Device { device: DefaultInput, ... }`), `a_lost_capture_is_reopened_and_reported_to_the_dock`
(`media.rs:5428`; removing the send-pass commit fails `assert_eq!(state.mic_sel, ...)` at
`:5499`, panic `:5497`, with `left: Specific(DeviceId("mic-gone")), right: Default`),
`a_mic_fallback_notice_commits_the_selection_in_force` (`app.rs:3115`, fails `:3136`, the same
`mic-gone` quote), `a_speaker_fallback_notice_commits_the_selection_in_force` (`app.rs:3144`,
fails `:3165`, with `left: Specific(DeviceId("spk-gone")), right: Default`), and
`a_lobby_notice_commits_the_selection_in_force` (`app.rs:2429`, `on_lobby`; reverting the
`DeviceKind::Mic` arm `app.rs:1445` fails `:2447` with the `mic-gone` quote, and reverting the
`DeviceKind::Speaker` arm `:1446` fails `:2461` with the `spk-gone` quote). The whole-workspace
gate (`scripts/gate.ps1`) result is the rolling `docs/perf/gate-latest.txt`. Receipt:
[`perf/raw/fix-l5-mic-apartment-2026-12-08.txt`](perf/raw/fix-l5-mic-apartment-2026-12-08.txt).

**Unverified:** no live hot-unplug run was made this round, and the apartment poisoning is not
reproducible on this host in isolation (the shipped test asserts the deterministic invariant -
a `Default` pick opens a `Specific` handle - not the raw error string, and it fails rather than
passing silently when the host exposes no default endpoint); the root cause is upstream in cpal
0.18.2 (#1402, open), so this is a mitigation, not a cpal repair; the refused-swap branch is not
red-on-revert proven (no unit test reaches the `Some(current)`/`Some(speaker_sel)` rejection
notices); and a `Default` capture no longer registers cpal's `DefaultDeviceMonitor`, so it no
longer watches for a live OS default change while open and instead re-resolves on the next open
(this removes no behaviour the client acted on: cpal reports a live default change as
`ErrorKind::StreamInvalidated`, which `note_backend` (`device.rs:862-863`) already did not latch
as a loss).

## Native Linux screen share over the XDG Desktop Portal - W2-L8 (2026-12-08)

A Linux product build can now share a display. Wayland has no in-tree grab an
unprivileged app may make, so the display comes from the compositor through the
XDG Desktop Portal's `ScreenCast` interface, and the portal hands it back as a
PipeWire remote: a Unix FD and a node id. The Windows WGC leaf is unchanged and
still the only other screen backend, so the Linux choice is **Portal or
Unavailable** - a machine with no portal service is told so in a sentence rather
than offered a picture it cannot produce.

Four modules, all behind the off-by-default `screen-portal` feature on x86_64
Linux:

- `crates/openroom-client-media/src/screen_dbus.rs` - the transport. A hand-rolled
  session-bus D-Bus client over a Unix socket: the wire codec (`y b n q i u x t d
  s o g h v`, arrays, `a{sv}`, structs), SASL `EXTERNAL` auth, `Hello`, `AddMatch`,
  a serial-matched blocking call, and `recvmsg`/`SCM_RIGHTS` so the PipeWire FD
  arrives as a descriptor. No crate: `zbus`/`ashpd` are deliberately absent (see
  `docs/desktop-rust-inventory.md`) and `dbus`/`libdbus-sys` needs a `-dev`
  package this workspace has no sudo for.
- `crates/openroom-client-media/src/screen_pipewire.rs` - the PipeWire screen leaf on
  the portal's FD, reached with `libc::dlopen`/`dlsym` (no `-dev` package, no
  crate), the same shape as `camera_pipewire.rs`. It connects with
  `pw_context_connect_fd` (the FD *is* the connection), consumes the portal's node,
  and converts each packed-desktop buffer to I420 with the shared `screen.rs`
  converter.
- `crates/openroom-client-media/src/screen_portal.rs` - the `ScreenCast` session: open,
  `SelectSources`, `Start`, then `OpenPipeWireRemote` for the descriptor - the node
  id is decoded from the `Start` reply and the fd from the `OpenPipeWireRemote`
  reply. Which of those two calls actually draws the picker is backend behaviour
  this venue cannot observe, so no doc here asserts the timing. It holds the bus
  connection for the life of the share, because the portal tears the session - and
  the stream it publishes - down when that connection drops; `Drop` asks the
  session to `Close` first.
- `crates/openroom-client-media/src/screen_backend.rs` - the chooser: a pure
  `choose_backend(probe())` (Portal or Unavailable) with its tests, plus `open()`.

`screen.rs` gained the packed RGB/BGR converter path the compositor's formats need
(the `fit_even` downscale now writes its averages back in the source's own channel
order, so an RGBx image is not silently channel-swapped) with tests; `screen_source.rs`
wires the `Portal` variant into `ScreenSource`, its `Capture`/`Switchable` impls and
the `OPENROOM_SCREEN` seam, and exports `SCREEN_PORTAL`; `openroom-desktop` forwards the
feature, states it in `--version`, and its `source_from_env` offers the Share
control off it (drawn disabled with `RoomShareUnavailable` when the build cannot
capture).

**UNVERIFIED at this venue.** There is no portal service, no session bus, no
PipeWire daemon and no compositor here, so nothing in the portal or PipeWire path
has been executed. It is compile-checked against the published PipeWire 0.3.85 ABI
and the xdg-desktop-portal `ScreenCast` v6 wire shapes, and exercised through its
pure halves (the D-Bus codec round-trips and documented offsets, the portal's
response parsers, the PipeWire format pod and its parser, the format-to-pixel-order
map). The live handshake and a real share are manual - `docs/desktop-manual-checklist.md`
§5 row 22. The FD-ownership assumption of `pw_context_connect_fd` and the `spa_hook`
storage size are stated as unverified in the module docs, because there is no
header at this venue to assert them against.

## Native Linux packaging & distribution artifacts - W2-L10 (2026-12-09)

A Linux product build can now be packaged reproducibly and verified without a
native desktop. `scripts/package-linux.sh` builds `openroom-desktop --release`
with the full Linux feature set and assembles, in the gitignored
`target/linux-pkg`, a real installable `.deb` (`dpkg-deb --build
--root-owner-group`, deterministic 0755/0644, `Installed-Size`), a portable
`.tar.gz` under a single top-level directory, an `AppDir`, an optional
AppImage (only when `appimagetool` is already on `PATH`; nothing is
downloaded) and a `SHA256SUMS` manifest. The `.deb` `Depends` is read off
the binary's own `readelf -d` DT_NEEDED, so the optional `dlopen` runtimes
(`libpipewire-0.3-0`, `xdg-desktop-portal`) are `Recommends`, never hard
dependencies. `scripts/verify-linux-package.sh` re-extracts the artifacts, runs
the packaged `--version`, and asserts the clean commit, all five Linux feature
tags, the deb metadata and the absence of a hard `libpipewire`/`libdbus`
link; four negative proofs (a one-byte `.deb` corruption, a stripped
`Exec=`, a synthetic `libpipewire` DT_NEEDED, and a `.deb` whose `Depends`
omits a hard-linked library) each fail it. `SOURCE_DATE_EPOCH` is pinned to
the commit time, so two runs over the same binary are byte-identical. `--version` now
names every compiled audio backend and both Linux camera halves (the audit showed
the banner omitted `audio-pipewire` and the second camera half; `main.rs` is
the allowed feature-banner exception, and the leading `audio-device` token is
preserved for `scripts/binary-sha.sh`). Four freedesktop assets join
`packaging/linux/`, and `docs/linux-packaging.md` documents the pipeline.

**UNVERIFIED.** Nothing here ran on a native desktop: the WSL2 venue has no
`apt`-installable target, no compositor launcher and no `appimagetool`, so the
live install, the application-menu/icon/`StartupWMClass` integration and any
AppImage remain unrun. `docs/desktop-manual-checklist.md` row 31 is where they
are checked.

## GPU frame shapes, a frame-buffer pool, MSAA off and redraw pacing - W2-L11 (2026-12-09)

The renderer now takes a picture in whichever of the three shapes a producer holds
it, without a CPU format conversion first. `Nv12Frame` uploads as one `R8Unorm`
luma plane and one interleaved `Rg8Unorm` chroma plane (`Rg8` chroma at the luma
width), so an NV12-native camera can skip the de-interleave; `PackedFrame`
uploads as one `Rgba8Unorm` texture and BGRA is drawn with the shader's channel
swap. The Rec.601/709, limited/full matrix moved out of the WGSL literals into a
per-frame uniform fed by `ColorMatrix::coefficients` in the media crate, so the
integer coefficients live once and are tested once. A tile's slot is recreated
when its size *or* its pixel format changes, not only on size. NV12 and packed
are the renderer's declared inputs - no live producer emits either to the tile
yet - so those two branches are proven by tests, not by a live capture.

A new bounded, thread-safe frame-buffer pool (`crates/openroom-client-media/src/pool.rs`)
recycles the three plane `Vec`s: a frame built with `YuvFrame::pooled` hands its
planes back on drop and the next same-size frame takes them instead of asking the
heap. Each size bucket keeps at most 8 free buffers (`OPENROOM_FRAME_POOL_CAP`
overrides), so a slow consumer cannot grow the pool without bound; a release into
a full bucket frees the buffer. It is wired into the camera, decoder, screen and
scale conversions, and a pooled frame compares equal to an unpooled one with the
same bytes.

MSAA is off by default: the window asks iced for no antialiasing unless `OPENROOM_MSAA`
is exactly `4` (the only mode iced 0.14 has), so a stray `2`/`8`/`x4` reads as
off rather than being rounded up (on by default under FIX-L7, then reversed by
FIX-L8 below after live A/B/C proof: off is the safe default again). The per-vsync `frames()` subscription is now
demand-driven: it is wanted only while the visible video is moving (`VideoFrameSet`
of the gallery cells, the Stage slot and the two local preview slots) or the probe
asks for it. The old fullscreen term fed the subscription its own next message
and built the self-sustaining 144 Hz loop of FIX-L3; it is gone (superseded by
FIX-L6 below for fullscreen in a live meeting, which restores the term gated on
`meeting.is_some()`; the windowed still-picture relaxation is unchanged). The grid `Ticker`
still presents during a live meeting.

**Evidence (native Windows MSVC, 1.100.0).** `cargo check --workspace
--all-targets --target x86_64-pc-windows-msvc` rc=0; `cargo fmt --all -- --check`
rc=0; `cargo clippy -p openroom-client-media -p openroom-desktop --all-targets --target
x86_64-pc-windows-msvc -- -D warnings` rc=0; `cargo clippy -p openroom-client-media
--features screen-wgc --all-targets --target x86_64-pc-windows-msvc -- -D
warnings` rc=0 (the feature-less run cannot see `examples/screen_probe.rs`) and
`--features camera-mf --all-targets` rc=0; `cargo test -p openroom-client-media
--lib --target x86_64-pc-windows-msvc` 381 passed / 0 failed; `cargo test -p openroom-desktop
--target x86_64-pc-windows-msvc -- --test-threads=1` 350 passed / 0 failed. The
default-thread desktop run ends 347 passed / 3 failed on the recorded Windows-only
parallel flake (ledger row F2 plus the two screen wall-clock deadlines): all three
pass alone and the whole suite passes single-threaded, and none is in a file this
pass touches - the full analysis is in the receipt. `claims-check` rc=0 and
`sensitive-scan` clean. Receipt: [`perf/raw/wave2-l11-gpu-frame-2026-12-09.txt`](perf/raw/wave2-l11-gpu-frame-2026-12-09.txt).

**UNVERIFIED.** No live producer emits NV12 or packed RGBA/BGRA to the tile, so
those shader branches are exercised only by the tests (a CPU mirror and, where a
device can be built, a real wgpu round-trip). MSAA-off was not A/B'd on a live Stage
(that default was reversed by FIX-L7 below), and the redraw-pacing effect (superseded by FIX-L6 below: a windowed still
picture stops repainting at the monitor rate, while fullscreen in a meeting keeps
the per-vsync pump) is manual row 32 of `docs/desktop-manual-checklist.md`. The
Linux `scripts/gate.ps1` run for this tree is post-commit: against HEAD `0e5459d`
(clean tree) it returned verdict PASS, all 13 steps rc=0, `test-anon` and
`test-accounts` each 1023 passed / 0 failed (receipt `docs/perf/gate-latest.txt`).

## Fullscreen/mouse-move freezes, choppy screen share and a 10 fps camera after W2-L11 - FIX-L6 (2026-12-09)

**Root causes** (full audit `.opencode/zr-cua-loop/fix-l6-smooth-playback/diag-fix-l6.md`).
RC1: `app.rs` Tick arm advanced `video_presented` on every grid tick, before iced
re-evaluated the subscription, so `should_redraw_video` read false at the pass that
decides the `frames()` pump; background `FrameSlot` writes send no message, leaving
mouse-move/drag/resize as the only wakes — the operator's freeze/thaw. RC3: W2-L11
removed the `window_fullscreen` term, dropping the vsync pump that re-presents until
a DX12 borderless-fullscreen present composes. Media ruled out as the 10 fps pacing
cause (pool miss allocates, no pacing change in `0e5459d`); `h_encode_ms_avg` rise is
PLI->IDR cost once spacing irregularizes. Four latent media defects fixed alongside:
pool hit zero-filled every plane, misses allocated under the pool lock, length-keyed
release stranded truncated buffers, and pooled `Clone` panicked on mismatched planes.

**Fix.** Tick seeds the baseline only when absent; `Message::Presented` is the single
advance point. `wants_frame_events` gains `(window_fullscreen && meeting.is_some())`;
the lobby never pumps. Pool hits return uncleared buffers, misses allocate outside
the lock, a capacity-sufficient fallback bucket serves stranded buffers, and pooled
`Clone` falls back to a plain copy on mismatched lengths. MSAA off at that time
(reversed by FIX-L7 below), the NV12/I420 shader path and the pool bounds are unchanged.

**Evidence (native Windows MSVC 1.100.0).** `fmt --check` rc=0; `clippy
-p openroom-client-media -p openroom-desktop --all-targets -- -D warnings` rc=0;
`cargo test -p openroom-client-media --lib` **385 passed / 0 failed**; `cargo test
-p openroom-desktop -- --test-threads=1` **353 passed / 0 failed** (default threads also
353/0 this run). Negative proofs run by reverting each fix with the new tests kept:
Tick/fullscreen desktop tests FAILED, truncated-release pool test FAILED and pooled
clone panicked (`copy_from_slice` length 1 vs 8); files restored byte-identical.
Receipt: [`perf/raw/fix-l6-smooth-playback-2026-12-09.txt`](perf/raw/fix-l6-smooth-playback-2026-12-09.txt).

**UNVERIFIED.** Live smoothness (fullscreen entry/exit, mouse-move/drag, YouTube
share drops, Chrome camera fps/PLI) is an operator re-check on the rebuilt binary —
manual row 32 of `docs/desktop-manual-checklist.md`. RC3 is medium confidence (the
DWM composition layer is unattributable from source). The Linux `scripts/gate.ps1`
run for this tree happens after the commit.

## Windowed YouTube still choppy and Fullscreen still freezing after FIX-L6 - FIX-L7 (2026-12-09)

**Root causes** (full audit `.opencode/zr-cua-loop/fix-l7-display-smooth/diag-fix-l7.md`;
openroom-desktop display loop only). Windowed: `Presented` advances the baseline and
`should_redraw_video` immediately reads false, so `window::frames()` disarmed after
exactly one presented frame — every new frame then waited for the next 60 Hz Tick and
paid a Presented-forced duplicate present plus two gathers. No slow-Tick cap and no
missing remote-screen generation exist (both refuted); tile upload and present mode
exonerated. Fullscreen: `window_fullscreen` tracking has no desync path and FIX-L3
changed no presentation code (its freeze was same-monitor occlusion, pre-dating 98b);
the only surface-affecting delta since smooth-at-98b is antialiasing default-on ->
MSAAx4 off (W2-L11), and the FIX-L6 pump restoration alone did not unfreeze it live.

**Fix.** `wants_frame_events` gains a continuity term: a live meeting with publishers
or a presenter keeps `frames()` armed continuously (lock-free reads; lobby, synthetic
grid and live-but-alone stay quiet at Tick cadence). `gpu::msaa` defaults ON at that
time (reversed by FIX-L8 below on live A/B/C proof), with explicit
`OPENROOM_MSAA=0`/`off`/`none` opt-out. Media crate untouched by FIX-L7 (FIX-L8).

**Evidence (native Windows MSVC 1.100.0).** `fmt --check` rc=0; `clippy
-p openroom-client-media -p openroom-desktop --all-targets -- -D warnings` rc=0;
`cargo test -p openroom-desktop -- --test-threads=1` **356 passed / 0 failed**.
Negative proofs: removing the continuity term FAILED the presenting + thirty-frame
tests; restoring off-by-default MSAA FAILED `msaa_is_on_unless_explicitly_disabled`;
files restored byte-identical. Receipt:
[`perf/raw/fix-l7-display-smooth-2026-12-09.txt`](perf/raw/fix-l7-display-smooth-2026-12-09.txt).

**UNVERIFIED.** Live windowed frame drops at zero input and fullscreen entry/exit on
DX12 are an operator re-check on the rebuilt binary (manual row 32). The MSAA
reversal was medium confidence by elimination and was itself reversed by FIX-L8
below on live proof. The Linux `scripts/gate.ps1` run happens after the commit.

## Choppy screen-share send and the MSAA default - FIX-L8 (2026-12-10)

**Root causes** (full audit `.opencode/zr-cua-loop/fix-l8-screen-send/diag-fix-l8.md`).
RC1: the screen encoder was RC_BITRATE_MODE with skip_frames(false) (encode.rs) —
OpenH264 then ignores the bitrate target (measured here: 82478 kbps at 720p against
a 1750 kbps tier with skip off), so a YouTube window floods the shared socket/SFU
egress and receivers PLI everything; the camera profile keeps skip on, which is why
camera send was clean before sharing. Send loop: 1080p Medium encode + WGC Map +
two-pass fit serialized per 41.7 ms tick at 24 fps, silent AU drops on a full queue
breaking the prediction chain, swallowed encode errors, PLI with no debounce.
Capture: one TryGetNextFrame per tick (no drain-to-latest), an 8.3 MB scratch
two-pass fit, silent infinite Recreate-failure loops and frozen encoder geometry
across resizes. Display paths (app.rs/tile.rs/grid.rs) are permanently locked after
FIX-L7's live PASS and are untouched here.

**Fix.** Screen encoder .skip_frames(true) (bounded-bytes test replaces the old
never-drops pin). One-pass packed_to_i420_fit (byte-equivalent, equivalence-tested);
drain_to_latest in WGC with size-change coalescing (same size twice) and 3-strike
Recreate failure -> open=false. Desktop send: 30 fps into a 1280x720 box with tier
bps (encode_box), encoder recreate on fitted-size change, 300 ms PLI debounce with
pending retention, encode timing/counters and a 10 s `screen send` telemetry line.
gpu::msaa defaults OFF again (opt-in 4/1/on/true) on the A1/A2/A3+B1/B2/B3 live proof.

**Evidence (native Windows MSVC 1.100.0).** `fmt --check` rc=0; `clippy
-p openroom-client-media -p openroom-desktop --all-targets -- -D warnings` rc=0;
`cargo test -p openroom-client-media --lib` **387 passed / 0 failed**;
`cargo test -p openroom-desktop -- --test-threads=1` **359 passed / 0 failed**.
Negative proofs executed: skip-off probe spent 82478 kbps at 720p (and reproduced
the operator warning verbatim); recreate-off probe FAILED the resize test on decoded
segment size (1280x720 stale vs 960x720); default-on MSAA probe FAILED
`msaa_is_off_unless_explicitly_enabled`; files restored byte-identical. Receipt:
[`perf/raw/fix-l8-screen-send-2026-12-10.txt`](perf/raw/fix-l8-screen-send-2026-12-10.txt).

**UNVERIFIED.** Live send smoothness (YouTube share fps/drops on viewers, PLI counts,
fullscreen transitions while sharing) is an operator re-check on the rebuilt binary
(manual rows 21-27/32). Zoom-fullscreen-covering-Chrome occlusion on one monitor
remains upstream Chromium/DWM behaviour. The Linux `scripts/gate.ps1` run happens
after the commit.

## Hardware H.264 encode (MF/QSV) with OpenH264 fallback; Linux VA-API probe - W2-L12 (2026-12-10)

**Why.** FIX-L8 telemetry measured CPU OpenH264 screen encode at 54-89 ms avg
(spikes to 326 ms) at 720p30 full-motion — 2-3x over the frame budget.

**Fix.** New `hw_codec` orchestrator in openroom-client-media: HwPolicy from
`OPENROOM_HW_VIDEO` (Auto default; 0/off/false/sw/software forces OpenH264; hw/force is
hardware-only), AutoH264Encoder/AutoH264Decoder over the existing traits with
warn-once runtime fallback to OpenH264 (frame re-encoded as keyframe;
HardwareOnly disables construction and runtime fallback for encoder and
decoder, and the decoder stays OpenH264 unless `OPENROOM_HW_DECODE=1`), pure
AnnexBJoin SPS/PPS normalization, and I420->NV12 packing. New `codec_mf`:
Windows MF hardware H.264 encoder (MFTEnumEx HARDWARE, async unlock on activate
and transform, output-first then input-first negotiation, CodecAPI low-latency/
CBR/B=0 set before output type, ISOLATED D3D11+DXGI manager, callback-flag async
pump now proven the only way the events flow, START_OF_STREAM required,
stream-change renegotiation by enumeration, CopyToBuffer sample reads) and MF
decoder (opt-in only). New `codec_vaapi`: dlopen-only query probe (no hard
DT_NEEDED); Linux encode stays OpenH264 this turn. Desktop screen share
constructs via Auto (camera simulcast stays OpenH264: the MF async delay broke
its synchronous layer contract at 180p/360p in three tests, and camera encode
there is negligible); `backend=mf-hw|openh264` prints at send start and in
both 10 s telemetry lines. Unsafe inventory updated (462 occurrences on recount, +codec_mf
95/+codec_vaapi 19). Display paths app.rs/tile.rs/grid.rs/gpu.rs untouched.

**Evidence (native Windows MSVC 1.100.0).** `fmt --check` rc=0; full-feature
`clippy --all-targets -D warnings` rc=0 both crates; `cargo test
-p openroom-client-media --lib` **400 passed / 0 failed**; `cargo test -p openroom-desktop
-- --test-threads=1` **359 passed / 0 failed**. Live MF round-trip on this host
(RTX 4050 + Intel UHD): Intel QSV encoder activated; mf_hw encode_ms_avg=41.0 ms
vs openh264 431.5 ms (debug profile, same frames; MF figure includes pump waits);
OpenH264 cross-decode of the emitted AUs PASS within the test's <=2-per-segment slack (dims asserted); MF decode blocked-timeout on both
segments (sync ProcessOutput block) so it stays opt-in via OPENROOM_HW_DECODE=1;
NVIDIA candidate rejected at ActivateObject on this driver (logged).
Negative proofs: fallback-arm, SPS/PPS-prepend and OPENROOM_HW_VIDEO=0 reverts each
FAIL their tests. Receipt:
[`perf/raw/wave2-l12-hw-codec-2026-12-10.txt`](perf/raw/wave2-l12-hw-codec-2026-12-10.txt).

**UNVERIFIED.** Live share smoothness and release-profile encode latency are an
operator re-check on the rebuilt binary (manual rows 21-27; watch backend= and
encode_ms_avg in the 10 s lines; OPENROOM_HW_VIDEO=0 forces the software path for A/B).
Linux VA-API execution is probe-only (WSL2 has no render node/libva). The Linux
`scripts/gate.ps1` run happens after the commit.

## FIX-L12 - T1 remote receive silence & T3 WGC resize pin (2026-12-11)

**Live failures on `d355fde`.** T1: Chrome shares a YouTube tab; openroom-desktop
shows the presenter banner but renders zero frames for 4+ minutes with no
decode WARN/ERROR (other web peers render fine; T1 worked at `4c98cd5`). T3:
a WGC window share stays pinned at `w=676 h=720` after shrink ->
minimize/restore -> expand/Maximize/Fullscreen with frames flowing and
`dropped=0`; stop/restart restores 1280x680. T2 mf-hw encode
(3.49-5.37 ms, `dropped=0`, `encode_errors=0`) and T4 restart cycles were
clean and are preserved here (encoder frozen). Audit in
`.opencode/zr-cua-loop/fix-l12/diag-fix-l12.md`.

**T1 root cause.** No default-path diff line silences frames: receive diff is
only `OpenH264` -> `AutoH264Decoder` (`pipeline.rs:983`), and unset
`OPENROOM_HW_DECODE` constructs plain OpenH264 (`hw_codec.rs:745-767`). The silencer
is the new MF decode path when selected: sync decoder documented blocking in
`ProcessOutput` (bounded-timeout live proof at W2-L12), `pump_sync` drained
once per AU and STREAM_CHANGE consumed the call, so a blocking/never-producing
MFT yields `Ok(None)` forever — counted as neither frame nor error, logged
nowhere. A second older branch (policy-Skip pin / SFU first-keyframe gate with
a one-shot ask) produces the same black Stage.

**T1 fix.** MF decode moves to a dedicated worker thread (decoder built and
owned inside it; COM handles never cross); the caller waits at most 250 ms
then falls back to prebuilt OpenH264 with a once-only log (HardwareOnly gets a
bounded `Unavailable` instead). `pump_sync` now drains until no picture and
`drain_one` retries once after STREAM_CHANGE (decoder section of
`codec_mf.rs` only). Policy-refused units set `resync_wanted` so Skip-pinned
slots keep PLI-ing, and the desktop presenter poll re-asks `request_keyframe`
~1/s while the promoted slot has no picture, warning once after 10 s.

**T3 root cause.** Latent target latch in `screen_wgc.rs` (no diff in range):
readback fits frames to the stored target whenever it fits inside native, and
`dimensions()` returns the target, hiding native size even after the pool
recreates larger. Frames therefore keep arriving at the stale 676x720 target;
the fitted-box comparison in the desktop loop never fires a recreate.
Stop/restart healed it only because a fresh runtime has no target yet.

**T3 fix.** The pool Recreate-success branch clears `self.target` (the target
was fitted from the old native size and is stale by definition at settle), and
the desktop send loop re-asserts `set_target_size(w,h)` after rescaling so the
fit path resumes. Pool coalescing, minimize skip, and 3-strike close intact.

**Tests.** New T1 watchdog test (gated blocking fake decoder): PASS <1 s with
fallback to OpenH264; negative proof with the wait temporarily 5 s FAILs
("decode blocked for 5.0116551s"). New T3 regression (target-honouring double,
1280x680 -> 676x720 -> minimize gap -> 1920x1080 -> 1280x680): PASS; negative
proof with the settle-clear disabled FAILs with runs stuck at the shrink size.
`fmt --check` rc=0, full-feature clippy rc=0, `hw_codec::`+`pipeline::` subsets
rc=0, `screen::tests::` 25/25. Totals by --list (default commands): media
401, desktop 360 (full-feature 410/361). Unsafe recount unchanged at 462/25
(codec_mf 95). Receipt: [`perf/raw/fix-l12-2026-12-11.txt`](perf/raw/fix-l12-2026-12-11.txt).
Gate + full suites run post-commit on the stamped HEAD.

**UNVERIFIED.** Live T1/T3 re-test on the rebuilt binary (checklist rows
34-35): Chrome share -> desktop renders; resize/minimize/maximize/fullscreen
tracking with `backend=mf-hw` recreates. MF decode producing pictures on this
host remains unproven; the watchdog bounds and logs the fallback instead of
hanging silently. The pre-fix live log was not in the workspace, so the
H>0/H==0 discriminator could not be applied; both branches are covered.

## W2-L13 - Desktop gallery pagination & off-page Priority::Hidden demotion (2026-12-11)

**Gap.** `Priority::Hidden` existed and demoted first, but the policy table
only skipped it at pressure >= 2 (pressure 0 = Full) and every tile stayed
visible, so large rooms decoded all 25 tiles; skipped slots also PLI-stormed
at ~3.3/s and unhiding had no explicit recovery. Audit:
`.opencode/zr-cua-loop/wave2-l13/diag-w2-l13-gallery.md`.

**Fix.** Pagination controller in the desktop shell: page size from
`OPENROOM_GALLERY_PAGE_SIZE` (clamp 4..=25, default 9), `PageUp`/`PageDown` keys,
Prev/`Page X / Y`/Next bar rendered only when `total_pages > 1` (rooms of
<=9 tiles are byte-identical to `0d5b147`), auto-clamp on shrink, self always
first. The visible set syncs UI -> media -> pipeline write-only-on-change
(`Command::Priority`, recorded loop-side so presenter re-ranks keep it).
In the pipeline, `Hidden` now skips decode at every pressure level, counts
`hidden_decode_skipped`, never PLIs while hidden, is exempt from frozen
accounting, and arms a throttled PLI on `Hidden -> Visible`. The Stage slot
arrives `Focused` and is never hidden; audio decoding is untouched.

**Measured.** Deterministic 25-slot x 60-frame decode benchmark: Windows
MSVC all-visible 58.4 ms/1500 decoded vs paginated (9+16) 19.4 ms/540
(-66.8%); WSL 59.7 ms -> 17.1 ms (-71.4%). Loopback receive test (25
publishers): hidden slot produces no frames and zero keyframe-request
growth while hidden, unhide resumes via PLI+IDR. Negatives: hidden branch
off -> PLI-storm assert FAIL; transition Arm off -> FAIL; page clamp off ->
FAIL. `fmt --check` rc=0, full-feature clippy rc=0, `screen::tests::` 25/25.
Totals by --list: media 405 default / 414 full-feature (+1 receive
integration), desktop 369 / 370. Unsafe recount unchanged 462/25. Receipt:
[`perf/raw/wave2-l13-gallery-pagination-2026-12-11.txt`](perf/raw/wave2-l13-gallery-pagination-2026-12-11.txt).
Gate + full suites post-commit on the stamped HEAD.

**UNVERIFIED.** Live 25-peer operator check (checklist row 36): page flips
paint promptly, snapshot shows `hidden_slots > 0` with audio uninterrupted,
Stage share never demoted. No live meeting was run for this receipt.

## W2-L14 - Hard KPI gates & Group C closure (2026-12-11)

**Gap.** Group C performance lived only as prose budgets and one-off
receipts; nothing stopped a future turn silently regressing binary size,
pool reuse, screen bitrate, paginated decode savings, HW policy invariants
or MSAA/pagination defaults. Audit:
`.opencode/zr-cua-loop/wave2-l14/diag-w2-l14-kpi-gates.md`.

**Fix (additive only, zero production code changed).**
`docs/perf/kpi-thresholds.json` (18 rules: pagination decoded ==64.0%,
wall >=45%, hidden skipped ==960, errors/PLI ==0, bitrate ratio <=3.0,
pool reuse >=99% + allocs ==0, nv12 pack profile-split, hw policy ==1,
MSAA/pagination invariants ==1, MF encode release <=15 ms / debug
<=100 ms + buffered <=1 on windows-msvc, binary ceilings 25/15 MB +
clean stamp under `--check-binaries`; 5 operator-only rows listed, never
evaluated). Deterministic Rust probes (`tests/kpi_gate.rs`, desktop
`kpi_tests`) emit `KPI_METRIC` lines and self-skip unless `OPENROOM_KPI=1`.
`scripts/kpi_gate.py` evaluates missing/invalid/breach as hard FAIL
(rc=1) with a margin ledger + JSON receipt; wired as the `kpi` step
after test-accounts in both gates (14 fast-tier steps, ~27 s WSL).

**Measured.** MSVC debug probes: pagination 64.0% decoded / 67.8% wall,
bitrate ratio 2.265, pool 100%/0, nv12 2.74 ms, MF debug avg 14.86 ms
buffered 0. WSL runner PASS (13 rules): wall 62.8% that run. Negative
proofs rc=1: pagination breach (20%/0%), 1.0 MB binary ceiling vs
19.61 MB actual, bitrate 47.0 + missing reuse metric; restored rc=0.
Totals: media 405/414, desktop 372/373 by --list. Unsafe recount
unchanged 462/25. Receipt:
[`perf/raw/wave2-l14-kpi-gates-2026-12-11.txt`](perf/raw/wave2-l14-kpi-gates-2026-12-11.txt).
Gate + windows-msvc release KPI run post-commit on the stamped HEAD.

**UNVERIFIED.** Operator-only rows stay manual by design (idle RSS/CPU,
cold start, GPU frame p95, live 25-peer smoothness — checklist row 37
runs the built gate end-to-end). MF release latency <=15 ms is proven
only by the post-commit Step D windows-msvc run.

## W2-L15 - In-app Settings UI, persistent config & live hot-swap (2026-12-12)

**Gap.** All media tuning was env-var-only (OPENROOM_HW_VIDEO/OPENROOM_AEC/OPENROOM_NS read
at construction), with no persistence and no runtime controls, even though
device enumeration, lobby/meeting device switches, a speaker test tone and
an atomic mic meter already existed. Audit:
`.opencode/zr-cua-loop/wave2-l15/diag-w2-l15-settings.md`.

**Fix.** `settings.rs` persists device picks + RNNoise/AEC3 toggles + HW
encode choice to the per-user config dir (atomic tmp+rename; missing
file -> defaults silently, corrupt/non-object/wrong-version/unreadable
-> defaults + one WARN; manual serde_json mapping, zero new deps); env
non-blank wins over file at startup (pure resolvers, UI badges
the override). The Settings overlay (Lobby controls card + meeting header,
Esc-first, PageUp/PageDown + PTT refused while open, FIX-L7 untouched)
reuses existing pick/test-tone paths. DSP toggles are desktop wrappers
around the real canceller/suppressor checked per audio frame (AEC rebuilt
fresh on re-enable); screen HW policy flips recreate the encoder at the
current size with a forced IDR via a new explicit-policy accessor in
hw_codec.rs (env-only constructors made any explicit HardwareOnly choice
unreachable — audit-proven; set_var approach rejected as UB). Camera stays
OpenH264 simulcast (W2-L12); decode stays env-only at pipeline
 build — the settings choice reaches only the screen encoder this turn
 (pipeline locked, no decode hot-swap claimed).

**Tests.** Settings round-trip/corruption/atomic-save/precedence,
DSP wrapper counting-fake tests, Esc-in-fullscreen and key-guard tests,
constant-fill policy-flip IDR test — PASS. Negatives FAIL->restored:
env precedence off, Esc arm off, swap block off (no post-flip IDR).
Totals by --list: media 405/414, desktop 391/392. Unsafe recount
unchanged 462/25. `fmt --check` rc=0, full-feature clippy rc=0. Receipt:
[`perf/raw/wave2-l15-settings-ui-2026-12-12.txt`](perf/raw/wave2-l15-settings-ui-2026-12-12.txt).
Gate + windows KPI run post-commit on the stamped HEAD.

**UNVERIFIED.** Live operator rows (checklist row 38): mid-call DSP
toggles, HW flip during screen share (Chrome recovers within a frame),
saved-device unplug fallback, speaker test audibility. AEC re-engage
reconverges over ~1 s by design.

## W2-L16 - Network resilience: ICE restart / auto-reconnect & network quality (2026-12-12)

**Gap.** Every mid-meeting failure was terminal: pipeline death broke the
media loop, publisher death was never rebuilt, seat death broke the loop,
and the SFU minted a fresh client per offer with no eviction of the old
leg (ghost peers until ICE expiry). No quality signal existed in the UI.
Audit: `.opencode/zr-cua-loop/wave2-l16/diag-w2-l16-reconnect.md`.

**Fix.** A pure `ReconnectSm` in `reconnect.rs` (Connected ->
IceRestarting -> Reconnecting -> Connected | Failed | Cancelled; backoff
1s->2s->4s->8s->15s cap, +-20% seeded jitter, ~75s budget, 2.5s ICE
debounce, sticky cancel on Leave) driven timestamp-based from the media
loop. Tier 1 rebuilds only the subscriber on a fresh offer (publisher and
capture threads untouched); Tier 2 reopens the seat, rebuilds subscriber
and publisher, and re-offers an active screen share — all without leaving
the meeting screen (camera publishing does not resume on Tier 2: the
rebuilt publisher carries no video feed, its single-owner receiver was
consumed by the first publisher; Tier 1 is unaffected). Budget exhaustion lands on a terminal banner with
Retry/Leave, never an auto-kick to Lobby. `net_quality.rs` estimates
Good/Weak with 3-sample hysteresis from existing pipeline counters at
~1 Hz (Reconnecting/Disconnected override immediately); RTT/loss stay
deferred (str0m stats need a locked-pipeline passthrough). Server side:
`drop_role` calls (Pub + Sub) in openroom-http's offer handler evict the
ghost leg before accept; openroomd/openroom-media untouched.

**Tests.** SM tables (backoff progression/cap/jitter bounds, Tier1->Tier2
escalation, budget exhaustion, manual retry, seat-dead immediacy, sticky
cancel) and estimator hysteresis/override suites PASS; loopback
drop-and-rejoin PASS on MSVC + WSL (media resumes, exactly one subscriber
leg, publisher untouched); app chip/retry tests PASS. Negatives executed FAIL -> restored: backoff cap deleted
(progression FAILs at 16000 vs 15000), STREAK_TO_FLIP 3->1 (single-spike
FAILs Weak), cancel() no-op (sticky-cancel FAILs). `fmt --check` rc=0,
full-feature clippy rc=0. Totals by --list: media 405/414 (+1 receive
integration), desktop 411/412. Unsafe recount unchanged 462/25. Receipt:
[`perf/raw/wave2-l16-reconnect-quality-2026-12-12.txt`](perf/raw/wave2-l16-reconnect-quality-2026-12-12.txt).
Gate + windows KPI run post-commit on the stamped HEAD.

**UNVERIFIED.** Live operator rows (checklist row 39): Wi-Fi toggle and
Wi-Fi<->4G handoff recover in place, long outage + Leave during
Reconnecting exits cleanly with no ghost roster entry, loss spikes move
the badge Good->Weak only when sustained. No live network impairment
was run for this receipt.
## W2-FnF-1 - Escape never leaves a (fullscreen) meeting; 3-tier Esc cascade (2026-12-12)

**Gap.** The sole Esc path (`app.rs:1464->1098->2285->2310->on_escape`)
called `leave_meeting()` unconditionally in the windowed Meeting arm
-> `Screen::Welcome`, with no leave confirmation existing: a second Esc
in a fullscreen-then-windowed meeting destroyed the call. `share_picker_open`
was absent from the old ladder entirely.
Audit: `.opencode/zr-cua-loop/wave2-fnf1/diag-wave2-fnf1.md`.

**Fix.** Pure `escape_action` helper (enum `EscapeAction` `app.rs:2441`,
fn `app.rs:2452`) with precedence settings > devices > share_picker >
remove_pending > panel > Meeting(fullscreen ? ExitFullscreen : NoOp) /
Prejoin|Share -> GoBack / Welcome -> NoOp; `on_escape` `app.rs:2496`
executes it. The Meeting `leave_meeting()` fallback is DELETED
(`leave_meeting` unchanged; dock Leave still uses it) — Esc never
leaves a meeting. `crates/openroom-desktop/src/app.rs` only; FIX-L7 untouched.

**Tests.** escap filter 12/12 PASS on both MSVC (full-feature) and WSL
Linux (default). Legacy test renamed+inverted to
`escape_from_fullscreen_then_windowed_meeting_is_noop` `app.rs:4405`;
6 new tests (settings-before-fullscreen `app.rs:4471`, share-picker
`app.rs:4493`, remove-disarm `app.rs:4510`, cascade `app.rs:4536`,
lobby settings `app.rs:4567`, precedence table `app.rs:4580`);
`#[test]` attrs 87->93 vs HEAD. Kept Esc tests PASS unchanged; W2-L15
guards PASS 2/2. Negative proof executed (Tier-3 executor reverted ->
`left: Welcome / right: Meeting`, NEG_RC=101) -> restored PASS.
Totals by --list: desktop 418 default / 419 full-feature (WSL default
415); full-feature suite 419/419 rc=0 pre-commit. Unsafe recount
unchanged 462/25; fmt rc=0, full-feature clippy rc=0. Receipt:
[`perf/raw/wave2-fnf1-esc-3tier-2026-12-12.txt`](perf/raw/wave2-fnf1-esc-3tier-2026-12-12.txt).
Gate + windows KPI run post-commit on the stamped HEAD.

**UNVERIFIED.** Live manual double/triple-Esc on Windows 11 (fullscreen
meeting Esc x3 stays in meeting; Settings-open Esc closes Settings
first then fullscreen; windowed Esc no-op) — checklist row 40. Tests
call `on_escape(&mut app)` directly (no synthetic key events, no live
window/fullscreen OS integration). FnF-2..FnF-7 untouched; one-line
banners (`notice`/`moderation_notice`) have no Esc arm by design
(button-dismissed).

**Operator-verified update (FnF-2 docs pass).** Checklist row 40 is
PASS (Operator Verified on `cb681fd`), superseding the row-40
UNVERIFIED above. K5 note: the label `K5` and its meaning came from
the FnF-2 task brief ("Prejoin 2nd Esc returning to Welcome accepted
as minor/deferred"); no standalone `K5` definition was found in
`docs/status-ledger.md`, `docs/desktop-manual-checklist.md` or
`docs/perf/raw/README.md`, and `git log` has no `K5` subject, when
searched for this pass — so that wording is recorded as
brief-supplied, not as a docs-verified definition.
## W2-FnF-2 - AEC3/RNNoise hot-swap telemetry truthful; device-switch logs; Test Speaker liveness; env badges (2026-12-12)

**Gap.** In-meeting AEC3/RNNoise toggles really bypassed the DSP (per-frame
atomic loads in the desktop wrappers), but `ToggleCanceller::name`
(`media.rs:1088`) and `ToggleSuppressor::name` (`media.rs:1168`) returned
the frozen choice labels (aec3/rnnoise) enabled or disabled, so the periodic
`audio send` log printed `canceller=aec3 ns=rnnoise` regardless — telemetry
lying while the DSP was off. Accepted in-meeting mic/speaker switches and
the in-meeting Test Speaker logged nothing (an in-meeting Test Speaker
failure was swallowed), and `OPENROOM_AEC`/`OPENROOM_NS` set the startup value with no
Settings badge. Audit verdict (b), with the seed caveat that a pre-meeting
toggle under a non-empty env re-wins the env at the next seed (env > file).
Audit: `.opencode/zr-cua-loop/wave2-fnf2/diag-wave2-fnf2.md`. Echo/noise
audit found NO genuine DSP defect: the AEC3 far-end is the meeting mix only
(`media.rs:4163` mix_block -> `media.rs:4171` p.reference), so Chrome on
open speakers is an external unfed loop; f32[-1,1] AEC3 / RNNoise x32768
inverse scaling, AEC -> RNNoise order and stereo (L+R)*0.5 downmix all
verified correct. The estimator-delay-on-AEC3 note is suspect-only and
unmeasured — not claimed fixed.

**Fix.** Both `name()`s return "off" when the atomic is disabled
(`media.rs:1089-1091` / `media.rs:1169-1171`), fixing the `audio send` log
(`media.rs:5039`/:5045` via send.rs delegation) and the startup log
(`media.rs:2479`-2480`) with no send-path change; pump frame counters still
count wrapper calls (`crates/openroom-client-media/src/send.rs:693`/:721`), so
off-stage averages fall to ~0. `set_aec` (`app.rs:1856`) / `set_ns`
(`app.rs:1885`) emit one INFO `audio dsp toggled aec3=<bool>
rnnoise=<bool>` per flip when a live handle is set (`app.rs:1862` /
`app.rs:1891`); the persist-only lobby path logs nothing. Test Speaker:
INFO started/finished (`media.rs:5191`/:5215`) in `play_test_tone`
(`media.rs:5183`); in-meeting Err now WARN `speaker test failed`
(`app.rs:1171`) instead of swallowed; second-stream WASAPI behaviour
unchanged (shared mode usually mixes, unproven on this host). INFO
`audio mic switched` (`media.rs:425`) / `audio speaker switched`
(`media.rs:3821`) on accepted switches; fallback WARN/DeviceNotice
unchanged. Env badges for non-blank `OPENROOM_AEC`/`OPENROOM_NS`
(`media.rs:1014`/:1022` helpers, `screens/settings.rs:128-141`, i18n keys
`i18n.rs:235`-236`, EN `i18n.rs:655`/:659`, VI `i18n.rs:973`/:977`): the
env sets the startup value and wins again on the next launch; in-meeting
the atomic wins live until relaunch. Device switch was already live
in-meeting at `cb681fd`; FnF-2 adds logs only there.
`crates/openroom-desktop/src/media.rs`, `app.rs`, `screens/settings.rs`,
`i18n.rs` only; FIX-L7 untouched.

**Tests.** MSVC targeted 6/6 (2 extended toggle tests `media.rs:6282` /
`media.rs:6387`, independence `media.rs:6442`, `set_ns_and_set_aec_each`
`app.rs:4730`, existing `set_aec` test, meeting speaker routing
`app.rs:2973`); regressions escap 12 + guards 2 + catalog 2 = 16/16 MSVC;
WSL targeted 17/17 (dsp 3 + set_ns + meeting_speaker + escap 12). Desktop
full-feature full run 422/422 rc=0 pre-commit; MSVC --list 421 default /
422 full-feature; WSL default list 418; delta vs FnF-1 = +3 new test fns
(independence, set_ns_and_set_aec_each, a_meeting_speaker_test) + 2
extended. Negative proof executed (reverting only the two name() guards ->
3 FAILs, `left:"fake" right:"off"`, NEG_RC=101; toggle-run panic lines
6307/6393/6463 sit 6 lines above the final-tree asserts
media.rs:6313/:6399/:6469) -> restored PASS rc=0, fmt --check 0. Unsafe
recount unchanged 462/25; fmt rc=0, full-feature clippy rc=0. Media crate
untouched (414 floor). Receipt:
[`perf/raw/wave2-fnf2-audio-hotswap-2026-12-12.txt`](perf/raw/wave2-fnf2-audio-hotswap-2026-12-12.txt).
Gate + windows KPI run post-commit on the stamped HEAD.

**UNVERIFIED.** Live in-meeting hot-swap audibility + log line on Windows
11 hardware; Test Speaker tone audibility in-meeting (detached thread, no
hardware-free completion seam — routing test only, outcome via the WARN
log); physical mic/speaker switch on real devices; real-ear echo/loudness
(operator 1-PC Chrome loop external to the reference; headset check is an
operator row); second-stream WASAPI mixing on the operator host —
checklist row 41. FnF-3..FnF-7 untouched; no DSP math/scaling changes
(none proven defective); AEC3 delay-estimator suspect note unmeasured
(would need ERLE measurement before any unlock).

**Operator-verified update (FnF-3 docs pass).** Checklist row 41 is
PASS (Operator Verified on `3bcb4ff`), superseding the row-41
UNVERIFIED above. K3 note: the label `K3` and its meaning came from
the FnF-3 task brief ("K3 speaker switch did not refresh selected
speaker in Settings (`audio speaker switched` absent in `3bcb4ff`
log) — accepted/deferred for future follow-up if needed"); no
standalone `K3` token was found in `docs/` when searched for this
pass (the primary likewise found none) — so that wording is recorded
as brief-supplied, not as a docs-verified definition.
## W2-FnF-3 - Tier-2 camera publisher reattach: retained receiver slot and PLI re-offer (2026-12-12)

**Gap.** After a Tier-2 rebuild the camera never came back. Premise
correction (audit): there is NO supervisor-to-publisher channel. The
camera supervisor is pull/latest-slot (worker fn
`crates/openroom-client-media/src/camera_supervisor.rs:498`); the
VideoSend encoder pulls, encodes and try_sends into ONE
sync_channel cap 8 created at `media.rs:3524` (`VIDEO_QUEUE_CAP`
`crates/openroom-desktop/src/video.rs:52`). The receiver was moved into
the first publisher generation and destroyed on publisher death —
the death path (`media.rs:4043`) drops the publisher BEFORE the
Tier-2 block — disconnecting the encoder sender
(`crates/openroom-desktop/src/video.rs:564`) and killing the encoder
thread, while the supervisor/MF device kept running untouched (its
opens counter does not move). Tier-2 then rebuilt the publisher
with no camera m-line and no receiver. Audit:
`.opencode/zr-cua-loop/wave2-fnf3/diag-wave2-fnf3.md`.

**Fix.** `crates/openroom-desktop/src/media.rs` ONLY (434+/27-
primary-measured): the receiver lives in a media-loop slot
(`VideoRxSlot` `media.rs:1327`, declared `media.rs:3518`, stored
`media.rs:3537`) owned outside any publisher generation.
`AudioSend::start` (`media.rs:1342`), `send_worker` (`media.rs:1781`)
and `send_pass` (`media.rs:1580`) take slot clones, and
`drain_video_slot` (`media.rs:1547`, call `media.rs:1755`)
lock-borrows the receiver (try_recv) only around the bounded drain,
poison-recovering. Join-before-attach is preserved by the untouched
`publisher = None;` lines (death path `media.rs:4043`, Tier-2
`media.rs:4648`). The PLI Arc is retained (`media.rs:3563`); Tier-2
re-offers it (`media.rs:4658`) even when the camera is OFF (OFF is
preserved by the supervisor/encoder; the m-line persists for a later
toggle-on), and on Ok with the slot present (`media.rs:4675`) it
reads cam_on (`media.rs:4676`), sets both Q|H bits after start only
when enabled (`media.rs:4680`) for a fresh both-layer IDR, and logs
`tier2 reconnect camera publisher reattached enabled=<bool>`
exactly once per successful Tier-2 with video offered
(message `media.rs:4683`; no line when no camera/video at join).
Repeated Tier-2 clones the same slot each generation; a
start-failure releases only the Arc clone (the slot survives for SM
retry). `video.rs`, `reconnect.rs` and `app.rs` untouched; locks
DIFF_LINES=0 (primary verified). Tier-1 untouched: its loopback is
in the LOCKED media crate (gate-proven) and the Tier-1 block
(`media.rs:4732`) references neither publisher nor slot.

**Tests.** NEW `a_reattached_video_receiver_survives_a_publisher_stop_and_start`
(fn `media.rs:7570`; real synthetic Camera + real VideoSend + slot:
consumer 1 stop/join/frozen-count, pli bits, consumer 2 both-layer
keyframe, SECOND rebind consumer 3, opens unchanged, video_send
alive) and NEW `camera_off_at_rebind_attaches_but_sends_nothing_until_on`
(fn `media.rs:7673`; OFF: slot Some, pli == 0, 0 drained 300 ms,
supervisor Off; ON: resume keyframes, opens +1 exact on the
OFF-to-ON reopen only). UPDATED `a_video_backlog_is_never_written_ahead_of_the_microphone`
(fn `media.rs:7224`) and `a_video_burst_cannot_lengthen_an_audio_pass`
(fn `media.rs:7333`) (slot wrap, assertions unchanged). Evidence
(primary-measured, pre-commit): MSVC targeted 4/4; regressions
escap 12 + dsp 3 + set_aec/set_ns + meeting_speaker + guards 2 =
20/20; WSL targeted bridge 2 + escap 12 = 14/14; MSVC --list
desktop 423 default / 424 full-feature (+2 new vs FnF-2 421/422),
WSL default list 420; fmt rc=0, full-feature clippy rc=0; unsafe
recount 462/25 identical. Flake disclosure: the first full MSVC
desktop full-feature run pre-commit was 421 passed, 3 failed —
`a_hung_camera_pull_never_stalls_or_drops_the_audio_send` (60 ms
wall-clock gap bound; measured 69-91 ms; the test passes videos
None so the slot lock is never taken — untouched path; isolated
reruns PASS then FAIL back-to-back = intermittent, the documented
hung-camera flake also seen in W2-L16) plus 2 screen MF tests
(NVIDIA MFT ActivateObject 0xC00D36B2; PASS isolated). No clean
424/424 pre-commit is claimed; the post-commit Step D rerun is the
final count in the turn report. Negative proof executed (only the
drain borrow-to-take toggle: consumer 1's take drops the receiver;
panicked at `media.rs:7594` `consumer 1 never received both layers`
NEG_RC=101 — the toggle-run line coincides with the final-tree
assert at `media.rs:7594`, message at `media.rs:7599`, so no shift)
-> restored PASS rc=0, fmt --check 0. Receipt:
[`perf/raw/wave2-fnf3-tier2-camera-2026-12-12.txt`](perf/raw/wave2-fnf3-tier2-camera-2026-12-12.txt).
Gate + windows KPI run post-commit on the stamped HEAD.

**UNVERIFIED.** The full Tier-2 sequence inside run_inner is NOT
unit-driven (seat reopen + subscriber + publisher in one thread fn)
— bridge-level proof plus code inspection; the pli-bit IDR landing
on a REAL rebuilt RTP leg (debounce/OPENROOM_PLI=off caveats in diag
section 4, SFU PLI backstop); live Windows 11 physical webcam
across a real Tier-2 outage plus a Chrome viewer — checklist row
42; repeated Tier-2 on a live network. FnF-4..FnF-7 untouched;
`video.rs`/`reconnect.rs` unchanged (no unlock needed), `app.rs`
untouched; K3 deferred (see the FnF-2 operator update above); the
encoder-restart alternative was rejected in the audit (fallback
only if the live gate shows the IDR missing).
## W2-FnF-3b - Tier-2 seat rejoin after a stale credential (2026-12-12)

**Gap.** A network drop kills the WS seat; the server evicts the seat
with no grace and consumes the ticket, so the retained credential
becomes unknown. Every Tier-2 reopen then fails with HTTP 401
"unknown participant credential" forever (the old Tier-2 block
flattened SeatError::Refused{status,reason} via to_string at old
media.rs:4611) until the reconnect budget ends in
reconnect_failed, even though the meeting and the FnF-3 camera
machinery are intact. Audit:
.opencode/zr-cua-loop/wave2-fnf3b/diag-wave2-fnf3b.md (note: the
W2-FnF-3 audit was diag-wave2-fnf3; this pass's audit is
wave2-fnf3b). Receipt:
[perf/raw/wave2-fnf3b-tier2-rejoin-2026-12-12.txt](perf/raw/wave2-fnf3b-tier2-rejoin-2026-12-12.txt).

**Fix.** Client-only; ALL server crates and the media crate
DIFF_LINES=0 vs 1baf6fc (primary verified). media::Start gains
display_name+passcode (media.rs:712-713; retained beside
token_plain at media.rs:3518-3519, never logged; prod fill
app.rs:687-691 role-matched: Host form.passcode, Guest/CoHost
prejoin.passcode) and camera_source_override/publish_override
seams (media.rs:732/736; None in prod at app.rs:700-701, env
behaviour unchanged; seams exist so E2E needs no env/unsafe).
Helper reopen_seat_with_rejoin (media.rs:3368, beside
rebuild_subscriber; gate stale_rejoin_enabled media.rs:842,
OPENROOM_STALE_REJOIN=off/none/0 disables, default on): plain Seat::open
first (unchanged-id fast path, media.rs:3377), and only
Refused{401, "unknown participant credential"} spends one
Api::join with JoinRoom{display_name, passcode, token:
Some(OLD)} (media.rs:3401-3410). Presenting the OLD token is
load-bearing for ADR-0017: the server tombstone is
per-credential-digest, so a removed credential presented at join
fires 403 Removed -> TerminalRemoved; discarding the token would
mint a new person and bypass a kick. Tier-2 integration
(media.rs:4753-4893): unchanged-id is today's swap/seeds
byte-for-byte; new-id reads the roster BEFORE commit (fail ->
tier2_error, old state intact), then assigns me/token_plain,
swaps+seeds signals, recomputes publishers/names excl. new me,
resizes hidden_cameras, clears last_stage_slot, rewrites
sub_rebuild, rebuilds a pending Http subscriber with the new
token, captures was_self_presenter pre-swap for the share
re-offer, logs exactly one INFO line (media.rs:4854, ids only,
never tokens) and sends Event::Reseated{participant_id, token}
(variant media.rs:2746); the app.rs:2070 arm rewrites Seated as
Guest with the fresh token, fixing App self-row/presenter/
moderation staleness. TerminalRemoved breaks with
removed_terminal=true (media.rs:4881-4884), the loop returns
Ok(true) (media.rs:5160) -> Event::Removed; no on_rebuild_failed,
no retry. The FnF-3 camera attach/PLI bits/log are unchanged and
now reachable live.

**Kick matrix (ADR-0017).** Kick = WS ServerMsg::Removed + socket
drop (client loop-breaks pre-Tier-2 today) and/or 403 removed at
the WS/HTTP steps; the helper presents the old token so the
tombstone check fires 403 Removed -> TerminalRemoved, and
fresh-credential minting NEVER happens for a kicked client. 401
unknown -> rejoin (gate on) or StaleCredential401 (gate off);
403 removed -> terminal-never; 403 locked/wrong-pass -> Terminal
via the Tier-2 budget (room may unlock within the window; Manual
Retry re-enters, D2); 410 ended / 409 full -> Terminal; 404 WS
no-room -> Terminal. Error map in the helper: JoinFailure::Removed
-> TerminalRemoved; retryable (Network/Disconnected/Server/
RateLimited via is_retryable(), transport/decode-class) ->
Retryable (SM budget); Locked/WrongRoomOrPassword/Ended/Full/
InvalidInput -> Terminal(sentence); fresh-seat Refused ->
Terminal(HTTP status: reason); first-open 403 removed ->
TerminalRemoved (mid-race kick).

**Decisions.** D1 (accepted, server-locked): a creator (host) who
drops rejoins as GUEST (host keyed to the original token hash;
ticket carries no host flag; creator+locked fails at WS attach
Locked) — display name retained so the roster shows the same name
as a single entry. D2: locked rejoin goes Terminal through the
budget, not immediate terminal. D3: the passcode is retained as a
plain String for the meeting lifetime (same class as token_plain)
and never logged.

**Tests.** Real openroomd subprocess via the existing e2e.rs harness
(no tests/ dir, no openroom-http dep): T1
tier2_rejoin_helper_mints_fresh_credential_after_eviction
(e2e.rs:1018; drop->poll401->helper->new id, roster exactly
{host,new}; repeat->3rd id, roster still 2); T5
tier2_rejoin_disabled_gate_returns_stale_401 (e2e.rs:1090);
T4a tier2_rejoin_helper_kick_returns_terminal_removed
(e2e.rs:1132); T2 tier2_rejoin_resumes_camera_end_to_end
(e2e.rs:1191; synthetic cam via severing TCP proxy e2e.rs:888-1013,
baseline observer decodes BEFORE sever, pause->host-roster-gone
poll->resume x2 cycles: Reseated + Room.me==new, roster single
desktop entry, fresh observer Layout contains new/excludes stale,
slot pictures grow); T3 tier2_rejoin_preserves_camera_off
(e2e.rs:1334; camera_off entry, observer 0 pictures 2 s); T4b
tier2_rejoin_kicked_thread_level_never_reseats (e2e.rs:1421;
Event::Removed, no Reseated 2 s, roster never regains 3 s).
Evidence (primary-measured): 6/6 PASS MSVC (28.85 s) + 6/6 WSL
(13.54 s); regressions escap12+bridge2+dsp3+guards2+reseat-restore
20/20 MSVC; counts MSVC --list 429 default/430 full-feature, WSL
default 426 (+6 vs FnF-3); fmt/clippy full-feature rc=0; unsafe
recount 462/25 identical (no unsafe added — seams avoid set_var).
Skipped-assert honesty: opens==1 skipped in T2 (CameraReply
counters fire at startup only; FnF-3 bridge test pins opens);
queue_dropped skipped (VideoSend stats not in Snapshot); observer
Layout asserted contains-new/excludes-stale (host id legitimately
present), slot found by label. Negative proof (verbatim in
receipt): OPENROOM_STALE_REJOIN=0 -> T2 panicked at e2e.rs:759 "no reseat
within 20 s" NEG_RC=101 (24.15 s); restored PASS rc=0. Locks:
source diff media.rs, app.rs, e2e.rs, screens/mod.rs,
screens/meeting.rs, uitest.rs (Start literals mechanical only);
reconnect.rs/net.rs/video.rs/camera.rs diff 0; protected
FnF-1/FIX-L7/W2-L15/FnF-2/FnF-3 ranges disjoint.

**UNVERIFIED.** Live Windows 11 via the Relay (127.0.0.1:18080 ->
8080) + Chrome + physical webcam retest — checklist row 42
(updated by this pass, stays UNVERIFIED); creator-as-host rejoin
demoted to Guest (D1); locked-creator attach failure (code-read);
opens==1/queue_dropped not asserted in T2 (bridge-pinned/control-
flow); was_self_presenter share re-offer after reseat not
E2E-covered (code-read, media.rs:4792-4793 capture, re-offer gate
media.rs:4975-4978); peer-churn roster refresh during an outage
covered only via T2 roster asserts. FnF-4..FnF-7 untouched;
server-side host-flag-on-ticket (D1 remedy) NOT done (locked); no
reconnect.rs SM changes (TerminalRemoved handled in the media
loop). Dual QA (zr-qa-code + zr-qa-audit) runs post-freeze before
commit per qa-loop.md and both must PASS with 0 defects; verdicts
are in the turn report, not claimed here.

Operator update: checklist row 42 is now PASS (Operator Verified on
c61c51b; Relay #1/#2).
## W2-FnF-4 - Real WebRTC RTT + windowed loss into the net-quality chip (2026-12-13)

**Gap.** The W2-L16 chip showed only the estimator word (Good/Weak/
Reconnecting/Disconnected) from decode gaps, decode errors and audio
jitter p95. No RTT or loss existed in the desktop: the subscriber had
no stats accessor and str0m 0.15 exposes stats only as push events,
so without capturing them inside the pump loops there was nothing to
poll. Audit: .opencode/zr-cua-loop/wave2-fnf4/diag-wave2-fnf4.md.
Receipt: perf/raw/wave2-fnf4-net-quality-2026-12-13.txt.

**Fix.** Conditional unlock used in 2 client-media files only
(additive stats only; primary verified): session.rs gains
TransportStats (session.rs:210), the per-mid IngressMediaMap cache
(session.rs:239), builder set_stats_interval(1s) (session.rs:318),
PeerStats and MediaIngressStats arms in on_rtc (session.rs:585/600),
and transport_stats_handle() (session.rs:429); publish.rs mirrors it
with EgressMediaMap (publish.rs:115), transport_stats_handle()
(publish.rs:305) and set_transport_stats_handle() (publish.rs:313).
pipeline.rs is untouched: install_receive captures the handle before
Pipeline::new moves the Subscriber (InstalledReceive alias
media.rs:3203). Sources: RTT is publisher-leg only (PeerStats TWCC
preferred, MediaEgressStats RR fallback; subscriber RTT is
structurally None in str0m 0.15 — TWCC-tx empty on a recvonly leg,
DLRR never answered, no ICE/STUN RTT exists); loss is
already-windowed fractions max-combined (subscriber ingress TWCC
with per-mid media-max fallback, publisher egress TWCC/RR), never
packets_lost deltas (24-bit signed/clamp trap); jitter p95 stays the
legacy axis. The feeder polls both caches at the existing 1 Hz
snapshot tick (lock-copied briefly, never on the audio thread;
combined_transport_metrics media.rs:3302), gated at one site by
net_stats_enabled_from (media.rs:857; OPENROOM_NET_STATS=off/none/0
reproduces exact legacy behaviour), and emits Event::NetQuality
{quality, rtt_ms, loss_pct} every sample (media.rs:2756; INFO
network_quality_changed on transitions only). App stores net_rtt_ms
(app.rs:191) and net_loss_pct (app.rs:194), cleared on Reconnected
(app.rs:2082-2083) and leave. Estimator::reset() and prev_stats=None
run at the install/Tier-1/Tier-2 rebuild sites. Weak splits into
Fair/Poor (net_quality.rs:43; NetFair i18n.rs:340, NetPoor
i18n.rs:341, NetWeak removed); the chip appends metrics_suffix
(meeting.rs:389) to Good/Fair/Poor only — Reconnecting and
Disconnected stay plain.

**Thresholds.** Raw tier = worst axis: RTT <150 Good, [150,300)
Fair, >=300 Poor; loss <2% Good, [2,5)% Fair, >=5% Poor; legacy
gaps>=2 / errors>0 / jitter>=80 Poor, 1 gap or jitter [40,80) Fair,
else Good. None metrics are neutral (exact legacy behaviour).
Hysteresis: candidate + 3-streak — a single spike never flips, a
candidate switch restarts the streak, direct Good-to-Poor is
allowed; 3 consecutive mid samples now flip Good-to-Fair
(intentional change). Reconnecting>Disconnected overrides
unchanged, never stored. Formatter: loss <0.5% omitted, RTT in
(0,0.5) ms reads <1 ms, None renders a plain word (never a fake 0).

**Tests.** net_quality units 17 final vs 8 at HEAD (+9: boundary
table, independent axes, non-finite-is-unknown, spike/alternation,
sustained Fair/Poor, direct Good-to-Poor, candidate-switch, reset,
formatter table; 8 legacy ported Weak-to-Poor); media +2 (combined
test media.rs:8287, gate test media.rs:8333; quality_sample test
media.rs:8204 extended); e2e +1 (network_quality_loopback_reports_
real_rtt e2e.rs:1480: real openroomd, Tone + Synthetic host + raw guest
seat for the deferred pipeline; a real RTT sample under a sub-second bound within PATIENCE (tier not asserted under parallel load; TWCC includes scheduling delay; transient
early samples tolerated; per-sample loss not asserted) — empirically proves the SFU
TWCC/RR path); app chain extended in place (Poor + 420 ms + 7.5%
fields at app.rs:5726-5734, Reconnected clears at app.rs:5779-5788;
count 95 vs 95). Total +12 new test fns. Evidence
(primary-measured): MSVC targeted units+e2e 28 PASS incl. loopback
and e2e tier2 suite 7/7; regressions 23/23; WSL targeted 20/20;
counts MSVC --list 441 default / 442 full-feature, WSL default 438
(+12 vs FnF-3b 429/430/426); fmt/clippy rc=0; unsafe 462/25
identical. Negative proof (production gate, no code edit):
OPENROOM_NET_STATS=off -> loopback panicked at e2e.rs:1528 "no real RTT
sample within PATIENCE" NEG_RC=101 (60.72 s); restored PASS rc=0
(MSVC + WSL). Gate run 1 failed only this loopback test's per-sample
asserts under parallel load; test now asserts any real RTT sample under a sub-second bound (tier not asserted; TWCC includes scheduling delay); gate run 2 failed test-accounts on the settled-Good condition and Step-D run 1 failed the <150 ms bound, rerun pending post-QA. Locks: source diff session.rs, publish.rs, net_quality.rs,
media.rs, app.rs, screens/meeting.rs, i18n.rs, e2e.rs; ALL other
locked paths DIFF_LINES=0 vs c61c51b (primary verified; pipeline.rs,
send.rs, codecs, video.rs, camera.rs, reconnect.rs untouched;
media.rs Tier-2 additive handle/reset lines only).

**UNVERIFIED.** Live Windows 11 visual badge + real
degraded-network Relay — checklist row 43 (added by this pass);
thread-level degraded injection NOT done (estimator + feeder-fn +
app-chain piecewise proof; no production injection seam);
subscriber-leg RTT structurally None (documented caveat); loopback asserts a real RTT sample under a sub-second bound within PATIENCE (tier not asserted under parallel load; TWCC includes scheduling delay; transient
early samples tolerated; the real-RTT assert is the load-bearing assert). FnF-5..FnF-7 untouched; DLRR/subscriber-RTT
impossible in str0m 0.15 (dead source, documented); delta loss
counters deliberately not used. Dual QA (zr-qa-code + zr-qa-audit)
runs post-freeze before commit per qa-loop.md and both must PASS
with 0 defects; verdicts are in the turn report, not claimed here.

Operator update: checklist row 43 is now PASS (Operator Verified on
222f518; per brief: rtt_ms=28.45, localized badge, Reconnecting
precedence across Tier-2 Relay, OPENROOM_NET_STATS=off plain-badge control).

FnF-4b (1 Hz raw RTT badge EWMA smoothing) deferred to FnF-7;
net_quality.rs untouched this turn (see the W2-FnF-6 entry).

## W2-FnF-5 - F key fullscreen toggle during WGC share (2026-12-13)

**Gap.** RECORDED-DEFECT honesty: NO FnF-5 requirement existed in docs
before this pass (this ledger carried only "FnF-5..FnF-7 untouched"
notes, and checklist row 35 F/Esc are keys in CHROME on the shared
window, not openroom-desktop); the FnF-5 expectation was brief-supplied.
Audit: .opencode/zr-cua-loop/wave2-fnf5/diag-wave2-fnf5.md. Receipt:
docs/perf/raw/wave2-fnf5-wgc-share-2026-12-13.txt. Root cause (i)
PROVEN: F was unbound (on_key_pressed had no Character arm; fullscreen
toggled only via the Stage-bar button or Esc-exit). (iii) Esc/share
already WORKS via the FnF-1 ladder (picker > ... > fullscreen-exit >
NoOp; restore_windowed touches no share state; windowed Esc NoOp keeps
the share). (v) No WGC stall path statically (capture dims from the
WGC item id, encoder box from the source; the fullscreen arm touches
flag/fit/set_mode only). (iv) External/OS fullscreen desync is latent,
reachability unprovable statically: NO resync code this pass (one-press
lag heals via Esc/button; the row 44 live probe decides any future
unlock).

**Fix.** crates/openroom-desktop/src/app.rs ONLY: pure
fullscreen_toggle_action at crates/openroom-desktop/src/app.rs:2594
(Meeting + live + no settings/devices/picker/panel/remove -> Toggle,
else NoOp; fullscreen is not an input); is_fullscreen_toggle_key at
crates/openroom-desktop/src/app.rs:2437 accepts "f"/"F"; the F arm at
crates/openroom-desktop/src/app.rs:2402 sits before Space and requires NO
ctrl/alt/meta (logo) - Shift is fine, Shift+F arrives as "F";
auto-repeat is ignored in on_key at crates/openroom-desktop/src/app.rs:2355
via the iced repeat flag (no debounce state); dispatch
on_fullscreen_toggle_key at crates/openroom-desktop/src/app.rs:2624 reuses
meeting::on_stage SetFullscreen(!window_fullscreen) at
crates/openroom-desktop/src/app.rs:2641 (live guard + refit + window task),
logging INFO "fullscreen toggled via key on={}" at
crates/openroom-desktop/src/app.rs:2642 only on an actual toggle. Typing
safety is a double layer: a focused text_input consumes the key before
listen() per the subscription comment at
crates/openroom-desktop/src/app.rs:1483, plus the helper panel guard; no
focus-state signal exists in the app.

**Matrix.** Presenting own share, windowed/fullscreen, no overlay:
F toggles in/out, Esc exits fullscreen only or NoOps, share untouched
throughout. Any overlay (picker/settings/devices/panel/remove): F is
NoOp, Esc closes that one tier only (FnF-1). Viewing a remote share,
fullscreen, no overlay: F toggles out, Esc exits fullscreen only,
viewing untouched; windowed Esc is NoOp. No live session or non-Meeting
screen: F NoOp. Ctrl/Alt/Meta+F: NoOp. Held F: first press only.

**Tests.** 6 new fns: precedence table at
crates/openroom-desktop/src/app.rs:4833; f/F cycle sync at
crates/openroom-desktop/src/app.rs:4889; overlay + no-live refusals incl.
panel Chat+People at crates/openroom-desktop/src/app.rs:4926;
presenting+viewing share preservation through F+Esc at
crates/openroom-desktop/src/app.rs:4993; ctrl/alt/logo refusal + x-refusal
+ Shift+F toggles at crates/openroom-desktop/src/app.rs:5085; auto-repeat
via on_key at crates/openroom-desktop/src/app.rs:5130, the sixth new test fn. Evidence
(primary-measured): MSVC targeted 18/18 (6 new + 12 escap-filter incl.
link), WSL 18/18; FnF-1 12 untouched PASS; counts MSVC --list 447
default / 448 full-feature, WSL default 444 (+6 vs FnF-4 441/442/438);
fmt/clippy rc=0; unsafe 462/25 identical. Negative proof (verbatim):
removing ONLY the helper !panel_open tier made
f_key_is_refused_under_overlays_and_without_a_live_session panic at
crates/openroom-desktop/src/app.rs:4961:9 "F toggled under the chat panel"
NEG_RC=101 (final-tree press at crates/openroom-desktop/src/app.rs:4960,
assert at crates/openroom-desktop/src/app.rs:4961); restored PASS rc=0,
fmt --check rc=0. Locks: source diff app.rs ONLY;
meeting.rs/screen.rs/media.rs/screen_wgc.rs/window_list/tile/grid/
e2e.rs/i18n.rs diff 0; all FnF-5 locked paths DIFF_LINES=0 vs 222f518
(primary verified).

**UNVERIFIED.** Live Windows 11 physical WGC monitor/window share with
F/Esc visual test (checklist row 44, added by this pass);
focused-composer key consumption is iced listen() semantics asserted
by in-repo comments, not unit-provable (panel guard is the proven
layer); OS-external fullscreen exit/resync reachability (latent (iv));
hold-F flap on the real host (repeat flag handled in code, live row
checks); far-end frame continuity across toggles (row 35 class, live).
FnF-6/FnF-7 untouched; no resync code (probe-gated); no F hint in the
button label (deferred); meeting.rs/screen.rs/screen_wgc.rs untouched
(no bug proven there). Dual QA (zr-qa-code + zr-qa-audit) runs
post-freeze before commit per qa-loop.md; verdicts are in the turn
report, not claimed here.

Operator update: checklist row 44 is now PASS (Operator Verified on
cd65a0f; brief-supplied operator details K1-K4: F/Esc + repeat guard +
overlay suppression + WGC mf-hw 30fps dropped=0 + clean Alt+Tab probe).

## W2-FnF-6 - NVIDIA MF encoder 0xC00D36B2 isolation, MF decode picturing, decode telemetry (2026-12-13)

**Gap.** The NVIDIA H.264 encoder MFT was rejected at ActivateObject
with 0xC00D36B2 on every attempt (clean fallthrough to Intel QSV, but
the cause was unisolated and the unlock HRESULTs were discarded);
MF decode (opt-in OPENROOM_HW_DECODE=1) never pictured - the sync
ProcessOutput blocked forever with no frame and no logged error; and
the receive side had zero decode telemetry (no backend, no decode ms,
no backlog at INFO). Audit:
.opencode/zr-cua-loop/wave2-fnf6/diag-wave2-fnf6.md. Receipt:
docs/perf/raw/wave2-fnf6-mf-decode-nvidia-mft-2026-12-13.txt.

**Forensics.** Emission is step("ActivateObject") at
crates/openroom-client-media/src/codec_mf.rs:720, printed by the candidate
loop at `crates/openroom-client-media/src/codec_mf.rs:1464`. HARDWARE
enumeration is proven present at
crates/openroom-client-media/src/codec_mf.rs:278 and the COM apartment was
already handled, so flags/COM are disproven. Both unlocks are now
step()-wrapped (activate at crates/openroom-client-media/src/codec_mf.rs:712,
transform at crates/openroom-client-media/src/codec_mf.rs:731) and on this
host they SUCCEED (no failure logs) - yet activation still returns
0xC00D36B2, including with a pre-created NVIDIA-adapter DXGI device
manager tried during diagnosis (per-vendor cache, VendorId 0x10DE,
created before the configure attempt for NVIDIA-named candidates; not
retained in the final tree). Verdict: driver-level activation
rejection in this hybrid process context (adapter probing inside
NVIDIA MFT activation), NOT unlock/flags/COM.

**Fix.** Encoder: step-named rejection with HRESULT, candidate cache
at crates/openroom-client-media/src/codec_mf.rs:568 preventing retry
storms, clean fallthrough to Intel QSV, selected friendly name stored
(crates/openroom-client-media/src/codec_mf.rs:1494) and exposed at
crates/openroom-client-media/src/codec_mf.rs:1503 (decoder twin at
crates/openroom-client-media/src/codec_mf.rs:2153), printed with mft= at
`crates/openroom-desktop/src/screen.rs:421`. Decoder (still opt-in
OPENROOM_HW_DECODE=1 at crates/openroom-client-media/src/hw_codec.rs:137):
unlock + event-generator cast detection
(crates/openroom-client-media/src/codec_mf.rs:1758,
crates/openroom-client-media/src/codec_mf.rs:747), feeds-first sync pump
with first-drain deferral (crates/openroom-client-media/src/codec_mf.rs:2349),
unconditional BEGIN_STREAMING+START_OF_STREAM
(crates/openroom-client-media/src/codec_mf.rs:801), preference-size output
type kept (sizeless refused, crates/openroom-client-media/src/codec_mf.rs:1802)
with post-SPS stream-change adopt
(crates/openroom-client-media/src/codec_mf.rs:2285), display-aperture crop
(crates/openroom-client-media/src/codec_mf.rs:1859, blob + packed-u64
fallback, sane-checks else coded dims), AVLowLatencyMode=true before
the output type (crates/openroom-client-media/src/codec_mf.rs:1810) with
the VT_UI4 retry (crates/openroom-client-media/src/codec_mf.rs:880), and
no SET_D3D_MANAGER attach for the decoder
(crates/openroom-client-media/src/codec_mf.rs:1764). Telemetry: SlotView
decode_ms_avg/max, errors, backlog/backlog_max, backend, mft_name
(crates/openroom-client-media/src/pipeline.rs:466 through
crates/openroom-client-media/src/pipeline.rs:472), Counter accumulation at
the existing measure site (crates/openroom-client-media/src/pipeline.rs:1151),
desktop emission on change at crates/openroom-desktop/src/media.rs:4888
and ~10s at `crates/openroom-desktop/src/media.rs:4918` (exact strings:
`video decode backend selected stream={} slot={} backend={} mft={}`
and `decode receive stream={} slot={} backend={} frames={} dropped={} decode_ms_avg={:.2} decode_ms_max={:.2} errors={} res_changes={} backlog={} w={} h={}`). Pacing NOT changed
(10ms budget at crates/openroom-client-media/src/pipeline.rs:121 + FIFO
backlog 60 unchanged by design). probe.rs deviation disclosed: only
the mechanical SlotView literal fields
(crates/openroom-desktop/src/probe.rs:1234).

**Tests.** 6 new: mf_decode_exact_dims_at_360_720_1080 at
crates/openroom-client-media/src/codec_mf.rs:2897,
mf_decode_dynamic_resolution_same_instance at
crates/openroom-client-media/src/codec_mf.rs:2931,
mf_decode_recovers_after_corrupt_nal at
crates/openroom-client-media/src/codec_mf.rs:2980,
mf_encoder_candidate_selection_on_this_host at
crates/openroom-client-media/src/codec_mf.rs:3014 (asserts a Some
non-empty selected name, Intel on this host per the printed name;
no vendor asserted in code), hw_decode_off_selects_openh264_regardless_of_video_policy
at crates/openroom-client-media/src/hw_codec.rs:1545,
selected_mft_name_is_none_for_non_mf_inners at
`crates/openroom-client-media/src/hw_codec.rs:1556`. Evidence
(primary-measured): MSVC mf_ filter 7/7; desktop
screen/quality_sample spot 27/27; WSL hw_codec+pipeline subset
16/16; counts MSVC --list media ff 420 (414+6), desktop 447/448
unchanged, WSL media default 407 (405+2), desktop WSL 444
unchanged; WSL desktop quality_sample 1/1; fmt/clippy rc=0. Negative proof (verbatim): aperture
early-return None toggle -> mf_decode_exact_dims_at_360_720_1080
panicked at crates/openroom-client-media/src/codec_mf.rs:3024:13
"assertion left == right failed: decoded dims must be exact at
640x360 left: (640, 368) right: (640, 360)" NEG_RC=101; restored PASS
rc=0 (final-tree assert at crates/openroom-client-media/src/codec_mf.rs:2914,
message at crates/openroom-client-media/src/codec_mf.rs:2917). Unsafe
recount measured vs cd65a0f: codec_mf.rs 95 -> 100 words (+5), all
other changed files flat, repo 462/25 -> 467/25; new sites are the
unlock step-wraps, the VT_UI4 tune retry and the aperture read block
(each with SAFETY comment) plus the stream-change adopt re-probe.
Benchmarks are debug-profile test figures only (mf_hw encode_ms_avg
~11.7-13.1ms over 90 calls vs openh264 ~104-111ms over 60; no decode_ms
numbers claimed from tests). Locks: codec_mf.rs, hw_codec.rs,
pipeline.rs (telemetry fields only in effect), desktop media.rs
(additive emission), screen.rs (log line), probe.rs (literal fix);
session/publish untouched; all other locked paths DIFF_LINES=0 vs
cd65a0f (primary verified).

**UNVERIFIED.** Live Chrome share visual smoothness + decode receive
INFO lines on the operator host (checklist row 45, added by this
pass); MF decode DEFAULT remains opt-in OPENROOM_HW_DECODE=1 (picturing
proven in tests, production-default change deliberately deferred);
pacing/budget unchanged pending telemetry data; NVIDIA activation on
other driver versions; reorder-lag tail frames at stream end.
Not-done: FnF-7 scope only - FnF-4b EWMA smoothing of the 1 Hz raw
RTT badge is deferred to FnF-7 (pointer also in the FnF-4 section;
net_quality.rs untouched); NVIDIA activation still rejected by the
driver on this host (documented hardware proof, per-vendor manager
experiment not retained); SPS-prepend NOT needed (encoder AUs carry
SPS/PPS); triple-copy NV12 conversion left as follow-up; report.rs
untouched by design. Dual QA (zr-qa-code + zr-qa-audit) runs
post-freeze before commit per qa-loop.md; verdicts are in the turn
report, none claimed here.

Operator update: checklist row 45 is now PASS (Operator Verified on
94998ae).

## W2-FnF-7 + FnF-4b - OPENROOM_HW_VIDEO=0 beats OPENROOM_HW_DECODE=1 in software fallback; MF logs to tracing; smoothed display RTT (2026-12-14)

**Gap.** Two FnF follow-ups. FnF-7: a software-only run was not
actually guaranteed - `OPENROOM_HW_VIDEO=0` (`SoftwareOnly`) forced OpenH264 on
the *encode* side, but the decoder registered the independent
`OPENROOM_HW_DECODE=1` opt-in, so a software-only run could still spawn the
Media Foundation decode worker (`MFStartup` / `MFTEnumEx` / COM
activation) and probe hardware; and the media crate narrated its
fallbacks through raw `eprintln!` (8 in `hw_codec.rs`, 6 in
`codec_mf.rs`) rather than the structured `tracing` log the desktop shell
installs. FnF-4b: the header network chip displayed each raw 1 Hz TWCC
RTT sample directly, so localhost jitter made the `ms` readout jump
second to second (deferred from the W2-FnF-6 entry, which left
`net_quality.rs` untouched). Receipt:
`docs/perf/raw/wave2-fnf7-sw-fallback-rtt-smooth-2026-12-14.txt`.

**Fix.** FnF-7: new pure gate `decode_mf_allowed(hw_decode, policy)` at
`crates/openroom-client-media/src/hw_codec.rs:159` returns
`hw_decode && policy != HwPolicy::SoftwareOnly`, so `OPENROOM_HW_VIDEO=0`
overrides `OPENROOM_HW_DECODE=1`. `AutoH264Decoder::new_with_policy`
(`crates/openroom-client-media/src/hw_codec.rs:934`) now delegates to the
private `new_with_hw_policy` (`crates/openroom-client-media/src/hw_codec.rs:941`);
its gate `let allowed = decode_mf_allowed(hw_decode, policy)` at
`crates/openroom-client-media/src/hw_codec.rs:945` is false under
`SoftwareOnly`, so the MF worker is never spawned and the slot is
OpenH264, with one structured INFO line carrying `reason = "env_disabled"`
at `crates/openroom-client-media/src/hw_codec.rs:947`. The encoder side
already short-circuited on `SoftwareOnly` in `select_backend`
(`crates/openroom-client-media/src/hw_codec.rs:180`) and now emits its own
`reason = "env_disabled"` INFO at
`crates/openroom-client-media/src/hw_codec.rs:578`; the screen-share planner's
`SoftwareOnly` arm builds `OpenH264Encoder` directly and so never reaches that
branch, so it names the same reason itself at
`crates/openroom-desktop/src/screen.rs:346` (without that line a `OPENROOM_HW_VIDEO=0`
run was silent about encode). All 8 production
`eprintln!` in `hw_codec.rs` became `tracing::info!` (10 INFO sites in the
file: `crates/openroom-client-media/src/hw_codec.rs:562`, `:578`, `:685`,
`:947`, `:959`, `:977`, `:1056`, `:1073`, `:1077`, `:1102` - the 8
converted fallback lines plus the two new `reason = "env_disabled"` lines
at `:578` and `:947`); all 6 production `eprintln!`
in `codec_mf.rs` became `tracing::debug!` (per-candidate rejections at
`crates/openroom-client-media/src/codec_mf.rs:716`, `:735`, `:887`, `:1464`,
`:1521`, `:2094`); the 12 test-only `"codec_mf live:"` `eprintln!` inside
`#[cfg(test)] mod tests` are unchanged. `Cargo.toml` gains
`tracing = { workspace = true }`
(`crates/openroom-client-media/Cargo.toml:64`; already in the workspace lock
via `openroom-desktop`, so no new crate). FnF-4b: `Estimator` gains
`rtt_ewma`/`rtt_shown` (`crates/openroom-desktop/src/net_quality.rs:108`,
`:112`), consts `RTT_EWMA_ALPHA = 0.3` and `RTT_DISPLAY_DEADBAND_MS = 3.0`
(`crates/openroom-desktop/src/net_quality.rs:122`, `:126`), a public getter
`display_rtt_ms()` (`crates/openroom-desktop/src/net_quality.rs:157`) and a
private `smooth_display_rtt()`
(`crates/openroom-desktop/src/net_quality.rs:164`): the first finite positive
sample seeds the EWMA directly (no ramp from zero), later finite samples
fold via EWMA and the displayed value only moves once it drifts at least
the deadband. Tier evaluation still reads the raw sample (`raw_tier`), so
the 3-tick hysteresis and all raw thresholds are unchanged. The single
emission site now feeds the chip the smoothed value at
`crates/openroom-desktop/src/media.rs:4793` (the raw value still drives the
tier and the change log). The changed `hw_codec.rs` lines above are this
tree's lines, not `cd65a0f`'s.

**Tests.** 3 new `hw_codec` units:
`decode_mf_is_gated_by_both_the_optin_and_the_video_policy` at
`crates/openroom-client-media/src/hw_codec.rs:1581`,
`software_only_overrides_the_decode_optin_without_probing_mf` at
`crates/openroom-client-media/src/hw_codec.rs:1593`,
`software_only_screen_encoder_resolves_to_openh264` at
`crates/openroom-client-media/src/hw_codec.rs:1606`; 5 new `net_quality`
units: `display_rtt_seeds_from_the_first_finite_sample` at
`crates/openroom-desktop/src/net_quality.rs:561`,
`display_rtt_smooths_a_jittery_1hz_sequence_and_bounds_the_step` at
`crates/openroom-desktop/src/net_quality.rs:570`,
`display_rtt_follows_a_sustained_degradation_and_tier_still_flips_poor` at
`crates/openroom-desktop/src/net_quality.rs:602`,
`display_rtt_ignores_none_nan_and_nonpositive_samples` at
`crates/openroom-desktop/src/net_quality.rs:620`, and
`display_rtt_holds_a_sub_deadband_drift_until_it_matters` at
`crates/openroom-desktop/src/net_quality.rs:643` (the one that would fail if the
deadband latch were removed - the other four pass with a 0 ms deadband).
Measured test counts, the
two mandatory negative proofs (verbatim FAIL rc=101 -> restore PASS rc=0)
and the Dual-QA verdicts are recorded verbatim in
`docs/perf/raw/wave2-fnf7-sw-fallback-rtt-smooth-2026-12-14.txt` (same
commit) and are not restated here.

**Locks.** Zero new `unsafe`; the repo recount is unchanged at 467/25.
Only these tracked paths changed: `crates/openroom-client-media/src/hw_codec.rs`,
`crates/openroom-client-media/src/codec_mf.rs` (eprintln -> tracing only; the
FnF-6 decode/stream-change/aperture logic untouched),
`crates/openroom-client-media/Cargo.toml`, `crates/openroom-desktop/src/net_quality.rs`,
`crates/openroom-desktop/src/media.rs` (the one emission site),
`crates/openroom-desktop/src/screen.rs` (the `SoftwareOnly` arm's one INFO line),
`Cargo.lock` (one edge: `openroom-client-media -> tracing`, already in the lock via
`openroom-desktop`), plus docs.

**UNVERIFIED.** Live `OPENROOM_HW_VIDEO=0` and `OPENROOM_HW_VIDEO=0 OPENROOM_HW_DECODE=1`
sessions on the operator's Windows 11 host, and the visual badge
stability of the smoothed RTT, remain operator-verification items
(checklist row 46). The two negative proofs and the exact counts live in
`docs/perf/raw/wave2-fnf7-sw-fallback-rtt-smooth-2026-12-14.txt`. The
read-only FnF-8 pre-diagnostic is
`.opencode/zr-cua-loop/wave2-fnf8/diag-camera-outbound.md` (gitignored),
and NO camera/SFU/web/video-send code changed this turn (the camera-capture
layer's own MF session - `camera_mf` device enumeration and opening - is
unrelated to the codec gate and is untouched). `docs/rust-inventory.md` stays
at its W2-FnF-6 numbers and was NOT edited: its unsafe table still reads
462/25 with `codec_mf.rs` at 95 words, while the recount carried since that
turn is 467/25 with `codec_mf.rs` at 100, so that file is stale by this turn
(and by the previous one) and is left for a dedicated inventory pass.
Not-done: the FnF-8 camera-outbound findings are deliberately not fixed
this turn - they are the next turn's scope.

## W2-FnF-7b - Screen-share overhaul: tiered encode ceilings, software-screen encoder configuration, capture-health banner, self-capture exclusion (2026-12-14)

**Gap.** Screen sharing was one fixed 720p box for every encoder, the software screen
encoder ran an untested OpenH264 configuration whose encode spikes (200-343 ms on the
operator host) stalled shares, a monitor share of the display this window sits on
mirrored the Stage into itself, and a shared window covered by this client's own
fullscreen Stage froze on its last frame with no word to the presenter. Receipt:
`docs/perf/raw/wave2-fnf7b-screen-overhaul-2026-12-14.txt`.

**Fix.** The clamp is tiered and has one site: `ScreenCeiling` at
`crates/openroom-desktop/src/screen.rs:60`, `box_max` at
`crates/openroom-desktop/src/screen.rs:68` (Hw1080p -> SCREEN_1080P at `:70`, Sw720p ->
SCREEN_720P at `:71`), consumed only by `encode_box_for` at
`crates/openroom-desktop/src/screen.rs:191` (with `ceiling_box` at `:128`).
`parse_screen_max_height` at `crates/openroom-desktop/src/screen.rs:609` clamps a numeric
`OPENROOM_SCREEN_MAX_HEIGHT` into 360..=2160 (`:614`, env read once per share at `:621`); the
cap can only lower a ceiling. The encoder now brackets only itself
(`crates/openroom-desktop/src/screen.rs:1167`), and two guards ride that timer: the
over-budget guard (`SCREEN_ENCODE_BUDGET_MS = 26.0` at `:1362`, streak 30 at `:1365`,
`over_budget` at `:1370`, `guard_should_step_down` at `:1389`, latch at `:1201`) steps a
share down to the 720p box once, and `governed_interval_secs` at
`crates/openroom-desktop/src/screen.rs:1435` (applied at `:1183`) steps the capture cadence
15/20/30 fps off the encode EMA. Capture health is a probed enum: `CaptureHealth` at
`crates/openroom-desktop/src/screen.rs:237`, `Rect` at `:301`,
`is_rect_fully_covered` at `:318` (exact coordinate-compression coverage),
`classify_capture_health` at `:390`, `probe_capture_health` at `:407` and the Windows
`probe_window_capture_health` at `:420` (bounded z-order walk, fail-open to Active; a
monitor share is never probed). The self-exclusion is env-gated:
`parse_share_exclude_self` at `crates/openroom-desktop/src/affinity.rs:23` (only explicit
`0`/`false`/`off` disables), `apply` at `crates/openroom-desktop/src/affinity.rs:114` with
the `GetWindowDisplayAffinity` readback at `:146`. The app samples the health slot at
`sync_capture_health` (`crates/openroom-desktop/src/app.rs:898`, gate
`capture_health_for` at `:887`), and `start_share` (`crates/openroom-desktop/src/app.rs:2107`)
auto-exits fullscreen via `restore_windowed` (`:824`) when a window share starts under
fullscreen (guard at `:2121`); a monitor share is unaffected. The Stage banner is
`capture_health_banner` at `crates/openroom-desktop/src/screens/meeting.rs:162` (wired at
`:906`), with the Exit Fullscreen button at `:972` for the self-covered fullscreen
case and the picker tip line at `:2432`; keys at
`crates/openroom-desktop/src/i18n.rs:202` (enum) and `:205`-`:208`, EN strings at `:527`,
`:531`, `:535`, `:539`, `:542`. The software screen encoder config arm is
`Content::Screen` at `crates/openroom-client-media/src/encode.rs:322`
(`CameraVideoRealTime` at `:323`, scene-change-detect off at `:325`);
`screen_complexity` at `crates/openroom-client-media/src/encode.rs:361` now returns
`Complexity::Medium` at every size, and `screen_threads` at
`crates/openroom-client-media/src/encode.rs:372` clamps machine parallelism to 2..=4
(`:376`). The BGRA-to-I420 fit is band-parallel in
`crates/openroom-client-media/src/screen.rs` (workers `clamp(1, 4)` at `:286`,
`std::thread::scope` at `:300`, `fill_i420_fit_band` at `:341`; byte-identical to the
single-threaded walk). `crates/openroom-desktop/Cargo.toml:83` adds the
`Win32_Graphics_Dwm` windows-sys feature for the probe's cloaked check. The changed
lines above are this tree's lines.

**Probe numbers.** Worst-case random-block-motion source, verbatim: baseline V1
conv_avg=14.789 conv_max=25.126 enc_avg=11.839 enc_max=170.760 skips=44 idrs=15
avg_bytes=9484; V2 ScreenCR/Medium/sceneON enc_avg=10.645 enc_max=154.589; V3
ScreenCR/Medium/sceneOFF enc_avg=11.528 enc_max=179.014 (the library warns
scene-detect must be ON for ScreenCR); V4 CameraVRT/Low/off enc_avg=13.818
enc_max=39.234 idrs=1 skips=35; V5 CameraVRT/Medium/off at threads clamp(2,6)
enc_avg=13.908 enc_max=42.784 idrs=1 skips=37 bytes=9016; V6 ScreenCR/Low/sceneON
enc_avg=10.036 enc_max=150.279. POST-IMPL (clamp 2..4), three runs:
conv_avg=3.383/3.366/4.736, enc_avg=15.777/14.780/14.872,
enc_max=46.677/46.673/44.664, skips=37, idrs=1. Honest reading: the max straddles the
45 ms target within run noise; avg <= 20 ms is met; the 200-343 ms operator spikes
are eliminated class-wide. The shipped arm is the V5 configuration with the thread
clamp narrowed to 2..4.

**Tests.** Media lib 424/0; desktop 471/0; clippy clean. Checkpoints A 30/30, B
probe+lib, C 471/0. Gate PASS 14/14 rc=0 (1181/1181 both modes; attempt 1 caught a real SCREEN_WIDTH dead-code defect since fixed, attempt 2 the known send_video load flake only). Negative proofs verbatim: NEG1 SW-cap revert (Sw720p box_max ->
SCREEN_1080P) panicked `crates/openroom-desktop/src/screen.rs:2770` rc=101 (final-tree
assert at `crates/openroom-desktop/src/screen.rs:2772`) -> restore PASS; NEG2 any-overlap
coverage panicked `crates/openroom-desktop/src/screen.rs:2901` rc=101 (final-tree assert
at `crates/openroom-desktop/src/screen.rs:2902`) -> restore PASS byte-identical. Full
record in `docs/perf/raw/wave2-fnf7b-screen-overhaul-2026-12-14.txt` (same commit).

**Locks.** unsafe recount 467/25 -> 479/26. Only these 8 tracked source files changed:
`crates/openroom-client-media/src/encode.rs`, `crates/openroom-client-media/src/screen.rs`,
`crates/openroom-desktop/Cargo.toml`, `crates/openroom-desktop/src/affinity.rs`,
`crates/openroom-desktop/src/app.rs`, `crates/openroom-desktop/src/i18n.rs`,
`crates/openroom-desktop/src/screen.rs`, `crates/openroom-desktop/src/screens/meeting.rs`.
Forbidden paths untouched: no camera, SFU, web, session/publish or FnF-8-scoped code
changed; the picker's own-window exclusion (`is_shareable_window`,
`crates/openroom-client-media/src/screen_wgc.rs:275`) and the WDA_EXCLUDEFROMCAPTURE
mechanism pre-existed and are unchanged except the env gate around the latter.

**QA.** zr-qa-code PASS r1; zr-qa-audit FAIL r1 (2 defects: probe-clamp disclosure,
SAFETY comment) -> fixes -> PASS r2; defects=0.

**Honesty.** Verified: the unit/checkpoint/clippy evidence in the receipt section 7
(media lib 424/0, desktop 471/0, checkpoints A 30/30, B probe+lib, C 471/0), the probe
table above, both negative proofs (rc=101 -> restore PASS), and the unsafe recount
467/25 -> 479/26. Unverified: all live checklist row 47 items (a)-(g) - mf-hw 1080p
arrival, OPENROOM_HW_VIDEO=0 software-share encode figures, hall-of-mirrors exclusion and
its OPENROOM_SHARE_EXCLUDE_SELF=0 negative check, the banner cycle with Exit Fullscreen
recovery, window-share-under-fullscreen auto-exit, picker tip + own-window absence,
and the OPENROOM_SCREEN_MAX_HEIGHT=540 cap. Not-done: FnF-8 untouched - camera 10 fps,
loopback loss and the web mirror are explicitly out of scope; no Unmaximize button on
the banner, because no maximize path exists in the app (fullscreen is only
Mode::Fullscreen/Mode::Windowed), so there is no maximized state to undo.

## W2-FnF-7c - Screen picker completion, browser-tab shares, share-start auto-restore, WDA readback, software-skip trial reverted on KPI evidence, dwell-bound governor (2026-12-14)

**Status: PASS (operator live-verified on `af8afdc`, 2026-12-15).** Picker lists all apps/windows incl. minimized; native browser tabs enumerate and activate; share start auto-restores openroom-desktop from OS Maximized/fullscreen and raises the shared window/tab; HW Quick Sync 1080p30 at 2.4-2.95 Mbps / ~8 ms encode / 0 dropped; SW OpenH264 720p30 at 2.34 Mbps / 0 MF / 0 governor demotions; real-HWND WDA readback `actual=0x11`, `OPENROOM_SCREEN_MAX_HEIGHT=540` cap and `OPENROOM_SHARE_EXCLUDE_SELF=0` negative both behave. Row 47 closed PASS; W2-FnF-7d (tab-lock privacy pause + log cleanup) follows below.


**Gap.** Operator ground truth, five defects: (1) the picker's Windows section missed
windows the operator could see - minimized and background windows were absent; (2) there
was no Browser Tabs section and no way to share a specific browser tab (Brave/Chrome/
Edge/Firefox) rather than the whole window; (3) a window share started while this client's
own Stage was OS-maximized or fullscreen froze on the covered window (the OccludedBySelf
freeze; Chromium stopped rendering) - only fullscreen was auto-exited, maximized was never
tracked; (4) the monitor-share self-exclusion (WDA) could fail silently behind an
optimistic log and a latched-off retry, so the hall of mirrors came and went; (5) on
`OPENROOM_HW_VIDEO=0` YouTube shares the software encoder dropped pictures by rate control and
the cadence governor flip-flopped fps. Receipt:
`docs/perf/raw/wave2-fnf7c-screen-picker-tabs-2026-12-14.txt`.

**Root cause.** (a) The `window_list` filter rejected minimized (iconic/zero-area) and
cloaked windows, with zero rejection logging - a missing window could not be attributed
to a rule from the log (the enumeration itself was not truncating the list).
(b) Maximized state was untracked (pre-fix audit: `crates/openroom-desktop/src/app.rs:183`
and `:824`); the start path auto-exited fullscreen only, so an OS-maximized Stage covered
the shared window from its first frame. (c) The WDA exclusion logged optimistically and
carried a silent task-drop latch (pre-fix audit: `crates/openroom-desktop/src/affinity.rs:91`-`:99`,
`crates/openroom-desktop/src/app.rs:877`-`:880`), with no transient reset - a dropped task
left the exclusion off and nothing read it back. (d) `skip_frames(true)` at
`crates/openroom-client-media/src/encode.rs:339` (pre-fix) let rate control drop surplus
pictures as `Ok(None)`. (e) The governor ran alpha 0.2, cold-seeded by the first IDR
(pre-fix audit: `crates/openroom-desktop/src/screen.rs:1178`-`:1181`), with no minimum dwell
(pre-fix `:1435`-`:1445`) - cold-start costs demoted the cadence and changes fired
back-to-back.

**Fix.** Named, counted rejections at one filter
(`rejection_rule` at `crates/openroom-client-media/src/window_list.rs:110`, minimized kept
because the zero-area guard at `:116` requires `!is_minimized`; `RejectionRule` at `:65`,
`is_shareable_window` at `:103`), counted per enumeration in `window_targets`
(`crates/openroom-client-media/src/screen_wgc.rs:192`, `RejectionCounts` at `:156`) with one
INFO line (`:206`: `enumerated share sources windows_kept=... rejected{...}`) and the
row's process name from `process_name_for` (`:323`, called at `:314`). Browser tabs are a
new module, `crates/openroom-client-media/src/window_tabs.rs`: `BrowserTabInfo` at `:39`,
`browser_name_for` at `:71`, `pick_tab` at `:109` (runtime id, then index, then title),
`enumerate_browser_tabs` at `:138`, `activate_browser_tab` at `:169`,
`bring_window_to_front` at `:191`, under budgets `MAX_DEPTH` 14 at `:210`,
`MAX_NODES_PER_WINDOW` 600 at `:212`, 200 ms per window at `:214`, 600 ms total at `:216`
and 1000 ms activation at `:218`. The tab identity rides the capture target end to end:
`CaptureTarget::BrowserTab` at `crates/openroom-client-media/src/screen_source.rs:85` (variant
at `:119`; `tab_title` `:123`, `tab_index` `:124`, `runtime_id` `:125`) and
`TargetLabel::BrowserTab` at `:169`. The picker draws three sections in
`share_picker` (`crates/openroom-desktop/src/screens/meeting.rs:2284`): Screens at `:2320`,
Browser Tabs at `:2344` (note `:2349`, loading line `:2355`, Active pill `:2369`-`:2370`,
tab row builder `share_picker_tab_row` at `:2482`), Windows at `:2383` (Minimized pill at
`:2400`-`:2401`). The share-start chain is `start_share` at
`crates/openroom-desktop/src/app.rs:2208` (window/tab targets record the pending target and
query `self_maximized_task` at `:2381`, the `IsZoomed` probe; stub at `:2406`), then
`on_self_maximized` at `:2304` (`restore_windowed` at `:848` plus un-maximize, chained),
then `foreground_task` at `:2341` (`bring_window_to_front` at `:2359`,
`activate_browser_tab` at `:2362`), then `begin_capture` at `:2233`, which sets the
capture intent (`share_capture_intent` field at `:250`, set true at `:2292`;
`window_maximized` field at `:195`). The WDA task now resolves through
`latest().then(...)` (`crates/openroom-desktop/src/affinity.rs:92`, `:99`) into `apply` at
`:118` (`SetWindowDisplayAffinity` at `:140`, `GetWindowDisplayAffinity` readback at
`:151`) and logs the readback at INFO (`:155`-`:156`:
`window display affinity hwnd=0x{:x} visible={} requested=0x{:x} actual=0x{:x}` - the
real `actual=0x11` line, not an optimistic one). The governor is a pure state machine,
`ScreenGovernor` at `crates/openroom-desktop/src/screen.rs:1465` with `on_encode` at `:1502`:
alpha 0.15 at `:1396`, three warm-up frames excluded at `:1401` (`WARMUP_FRAMES`), and a
2.5 s minimum dwell between changes at `:1406` (gate at `:1539`); seven unit tests at
`:3273`, `:3300`, `:3331`, `:3369`, `:3404`, `:3421`, `:3457`. The software screen encoder
RETURNS to frame skipping on - `Content::Screen` at
`crates/openroom-client-media/src/encode.rs:341`, `.skip_frames(true)` at `:359` (the FnF-7c
skip-off trial is reverted on KPI evidence, Probe numbers below; reversal documented at the
arm `:350`-`:358` and in the `screen_encoder` doc `:245`-`:255`) - at the software 720p
tier `SCREEN_720P_SW_BPS` (2_500_000) at `:149` (fewer RC skips than the 1.75M tier; the
desktop governor paces submission smoothly), with the bitrate test restored to HEAD form
`the_screen_profile_bounds_its_bitrate_on_full_motion` at `:639` (noise content, ≤3× tier
asserts at `:681`); the `never_skips` rewrite is reverted. The lines above are
this tree's lines.

**Probe numbers.** Synthetic worst-case 32px-block source, 90 frames, verbatim:
skip-on t1750 avg14.11 max44.47 skips58 kbps2047; t2500 avg17.38 max45.58 skips44
kbps2585; skip-off (MEASURED HISTORY, superseded-by-KPI - not shipped) avg37.15/36.65
max45.36/44.70 skips0 kbps6169/6205. Honest reading (corrected): skip-off gave 0 skips at
~6.2 Mbps content-driven on these worst-case blocks (~37 ms synthetic encode average) and
skip-on at the SW tier 2.5M gave kbps 2585 with 44/90 RC skips on synthetic blocks (real
content far gentler), but the skip-off figures are superseded as a shipped claim by the KPI
gate: gate attempt 1 on the skip-off build FAILED rc=1, KPI probe
`kpi_screen_720p_bitrate_cap_ratio` ratio 63.6373 (111365.4 kbps vs 1750 kbps tier) at
`kpi_gate.rs:291` (the KPI test's own FIX-L8 comment already documented "skip-off ran at
tens of megabits, so <=3x is the hard ceiling"). Skip-OFF `RC_BITRATE_MODE` does not bound
spend; the standing KPI contract forbids it. Shipped resolution: `.skip_frames(true)`
restored, SW tier stays 2_500_000, governor paces smoothly; KPI re-measured PASS ratio
2.2872 (4002.6 kbps vs 1750 tier).

**Tests.** Gate PASS 14/14 rc=0 (1192/1192 both modes, kpi rc=0; attempt 1 caught the skip-off KPI ratio and stub dead-code, attempt 2 the send_video load flake). Desktop 474/0 unchanged; the media bitrate test restored to HEAD form
(`the_screen_profile_bounds_its_bitrate_on_full_motion`, noise content, ≤3× tier asserts)
PASS targeted - counts as before (full media suite runs at the gate); `window_tabs` 3/0;
governor 7 tests. NEG1 verbatim: dwell=0 made
`governor_demotes_one_rung_at_a_time_on_sustained_overload_and_dwell` FAIL at
`crates/openroom-desktop/src/screen.rs:3324` rc=101 (`[(2.25,20),(4.0,15)]` against the
expected `[(2.25,20),(4.75,15)]`), restored identical -> PASS. NEG2 is SUPERSEDED: the
former record (skip=true breaks the never_skips test at `encode.rs:681`, rc=101) is
replaced by the KPI-gate evidence - gate attempt 1 on the skip-off build FAILED rc=1 at
ratio 63.6373 (`kpi_gate.rs:291`) -> `.skip_frames(true)` restored, never_skips rewrite
reverted -> KPI re-measured PASS ratio 2.2872. No full-gate result is claimed in this entry
- the gate runs after these docs and the primary appends its line. Full record in
`docs/perf/raw/wave2-fnf7c-screen-picker-tabs-2026-12-14.txt`.

**Locks.** unsafe recount 479/26 -> 514/27 (+35 words / +1 file net; the new file is
`window_tabs.rs`; `screen_wgc.rs` +4, `affinity.rs` +1, `app.rs` +1). 15 files changed:
`crates/openroom-client-media/Cargo.toml`,
`crates/openroom-client-media/examples/screen_probe.rs`,
`crates/openroom-client-media/src/encode.rs`, `crates/openroom-client-media/src/lib.rs`,
`crates/openroom-client-media/src/screen_source.rs`,
`crates/openroom-client-media/src/screen_wgc.rs`,
`crates/openroom-client-media/src/window_list.rs`,
`crates/openroom-client-media/src/window_tabs.rs` (new),
`crates/openroom-desktop/src/affinity.rs`, `crates/openroom-desktop/src/app.rs`,
`crates/openroom-desktop/src/i18n.rs`, `crates/openroom-desktop/src/media.rs`,
`crates/openroom-desktop/src/screen.rs`, `crates/openroom-desktop/src/screens/meeting.rs`,
`crates/openroom-desktop/src/uitest.rs`. Disclosed deviation: `media.rs` carries exactly 2
mechanical `.clone()` lines (the two `last_share_target` clones the new `BrowserTab`
target shape forced) and nothing else. Correction (skip-off reversal) is within the
already-counted `encode.rs` (no new file); unsafe counts unchanged by this correction
(514/27). Forbidden paths DIFF_LINES=0;
`crates/openroom-client-media/src/hw_codec.rs` untouched; no camera, SFU, web, session/publish
or FnF-8-scoped code changed.

**QA.** zr-qa-code FAIL r1 (3 defects) -> fixes -> PASS r2; zr-qa-audit FAIL r1 (1 minor
SAFETY defect) -> fixes -> PASS r2; defects=0.

**Honesty.** Verified: the probe table above (skip-on as shipped; skip-off kept only as
MEASURED HISTORY superseded-by-KPI), the KPI-gate evidence (gate attempt 1 FAILED rc=1
ratio 63.6373 at `kpi_gate.rs:291` -> revert -> KPI PASS 2.2872), the test counts (desktop
474/0 unchanged, media bitrate test restored to HEAD form PASS targeted, `window_tabs` 3/0,
governor 7 tests), NEG1 (rc=101 -> restore PASS, restored identical) with NEG2 superseded
by the KPI evidence, the unsafe recount 479/26 -> 514/27 (unchanged by this correction),
and every final-tree file:line in the Fix paragraph. Unverified: all live checklist row 47
items (a)-(f) - the full Windows list at 5+ apps including minimized/background windows,
the UIA tab walk on real Brave/Chrome/Edge/Firefox browsers (every tab listed, Active
pill, duplicate-title activation), share-start auto-restore from OS Maximized and from
fullscreen with the shared window brought to front, live WDA invisibility of this window
in a monitor capture (`actual=0x11` readback), live `OPENROOM_HW_VIDEO=0` YouTube smoothness
with smooth playback, dropped near-0 on real motion at the 2.5M SW tier (RC skips may
still occur on extreme synthetic motion; governor transitions rare/slow, no flip-flops),
and the `OPENROOM_SCREEN_MAX_HEIGHT` /
`OPENROOM_SHARE_EXCLUDE_SELF=0` negative checks. The FnF-7b occlusion-banner check is gone from
row 47 by operator ruling (banner clutter), replaced by the auto-restore +
bring-to-front chain. Not-done: FnF-8 untouched - camera fps, loopback loss and the web
mirror are explicitly out of scope. Deviation: skip-off reverted on the KPI contract
(gate ratio 63.6373 rc=1 -> `.skip_frames(true)` restored, SW tier 2.5M + governor; KPI
re-measured PASS 2.2872) - skip-off is not shipped.

## W2-FnF-7d - Zero-leak browser tab-lock / privacy pause + log cleanup (2026-12-15)

**Status: complete on working tree over `af8afdc` (gate line appended by primary after gate run).** BrowserTab shares are held to their picked tab: a same-window tab switch pauses the share on the last verified frame and never leaks the new tab; Return-to-shared-tab reactivates; closing the shared tab ends the share cleanly (TabClosed). Window/Monitor shares unchanged. Row 48 UNVERIFIED (operator live).

**Gap.** A browser-tab share captures the browser HWND (WGC captures a window, not a tab), so switching tabs inside the same window leaked the new tab into the established share; there was no durable tab identity lock to hold the share to the picked tab. Two log defects rode along: the affinity field `wda_exclude` meant OS-support, not active exclusion, and the share-start `auto-restored` INFO fired even when this window was already normal. Receipt: `docs/perf/raw/wave2-fnf7d-tab-lock-2026-12-15.txt`.

**Root cause.** WGC captures the HWND, so a same-window tab switch swaps the pixels under an established BrowserTab share; no durable tab identity lock existed to say which tab the window is showing (identity previously rode the capture target only to activation at `foreground_task`); the `wda_exclude` log name described OS support rather than the readback value; and the auto-restore INFO was unconditional instead of gated on an actual restore.

**Fix.** The lock is a new module, `crates/openroom-client-media/src/tab_lock.rs`: pure `TabLockStateMachine` at :116 (`on_probe` matrix at :171-:185 - WindowGone closes terminally, TargetUnselected pauses, third consecutive TargetMissing at least 400 ms after the first closes, TabStripHidden resumes any state but PausedWrongTab), lock-free `TabLockShared` at :341, and `start_tab_lock` at :559 (INFO `tab-lock initialized` at :567). The guard thread runs COM MTA (`CoInitializeEx` at :677), pid-scoped `SetWinEventHook` (:1126 selection, :1145 namechange, out-of-context + skip-own-process) and a `MsgWaitForMultipleObjectsEx` pump (:778) in `run_guard` at :1086; the probe builds one cache request (Name + SelectionItemIsSelected + RuntimeId + ControlType properties and the SelectionItem pattern at :927-:946) and reads the strip via `FindAllBuildCache(Children, true-condition, cache)` at :1009 after a bounded-BFS TabControl locate (:947-:955), matching by cached RuntimeId (live SAFEARRAY copy+destroy reader at :810) or normalized cached Name (:1055-:1065). Identity and env live in `crates/openroom-client-media/src/window_tabs.rs`: `TabLockMode` at :193, `TabLockIdentity` at :209, `normalize_tab_name` at :258 (Chromium annotation suffixes, EN/VI; Kelvin regression at :1035), `parse_tab_lock_enabled` at :336 (off only on `0`/`false`/`no`/`off`, any case padded) with `tab_lock_enabled_from_env` at :348, `settle_verified_title` at :372 and `reactivate_locked_tab` at :392. The hot path is a pure fail-closed gate: `tab_gate_decision` at `crates/openroom-desktop/src/screen.rs:880` encodes only Active-with-both-witnesses-clean, armed only for BrowserTab targets with the env on at :1008 (`start_tab_lock` at :1018) and consulted before any encode at :1265; paused keepalive re-encodes the last verified frame every `TAB_LOCK_KEEPALIVE` 850 ms at :1713 with PLI through the live debounce (:1312-:1411), telemetry gaining trailing `tab_lock_drops` at :1594. Health priority puts the paused branch at `crates/openroom-desktop/src/screen.rs:385` (paused outranks covered-by-others); `tab_pause_notice` edges at :2000 drive `ShareNotice::TabPaused` / TabResumed through `report_screen` (`crates/openroom-desktop/src/media.rs:1977`, `ScreenReply.tab_paused` at :687, `.tab_closed` at :691). The dock names the pause at `crates/openroom-desktop/src/screens/meeting.rs:1703` and `share_status_action` at :2222 offers Return to shared tab while paused (:2226) and Dismiss on tab_closed (:2233); identity comes only from a BrowserTab target via `tab_lock_identity_for` (`crates/openroom-desktop/src/app.rs:2408`). Log cleanup: `exclude_active_for` at `crates/openroom-desktop/src/affinity.rs:56` (0x11 equality, imp const at :47) and the INFO readback at :187 now logs `exclude_active={} wda_supported={}`; `auto_restore_logged_at_info` at `crates/openroom-desktop/src/app.rs:2309` gates the `auto-restored` INFO at :2338 on an actual fullscreen/maximized restore (debug otherwise). The lines above are this tree's lines.

**Tests.** Media lib (features audio-device,camera-mf,screen-wgc, MSVC) 454 passed 0 failed; desktop (--test-threads=1) 480/0; stub builds media tab_lock 22/0 + window_tabs 7/0 default-features, desktop no-feature check rc=0; fmt rc=0; clippy --all-targets both crates rc=0. NEG1 verbatim: paused branch disabled (`false && facts.tab_paused` at `classify_capture_health`) -> classifier test rc=101 (`paused outranks covered by others` left OccludedByOther vs right PausedWrongTab) -> restored byte-identical (hash match) -> PASS. NEG2 verbatim: `"0"` spelling removed from `parse_tab_lock_enabled` -> parse test rc=101 -> restored byte-identical (hash match) -> PASS (first restore re-run hit a stale test binary via preserved mtime; after touch PASS 6/0). Gate PASS 14/14 rc=0 (1222/1222 both modes, kpi rc=0; attempt 1 caught stub dead-code in `bump_selection_epoch`, attempt 2 the affinity fmt reflow, attempt 3 PASS). QA: code r1 FAIL (6 defects: wake-handle ownership major + paused-PLI pending, probe rect-fail pause loss, picker-close tab_closed omission, normalize lowercase-offset, missing auto-restore predicate test) -> fixes -> code r2 PASS; audit r1 PASS, audit r2 PASS (unsafe recount reproduced); defects=0 both.

**Locks.** unsafe recount 514/27 (FnF-7c close, `af8afdc`) -> 569/28 (FnF-7d); the new file is `crates/openroom-client-media/src/tab_lock.rs`. Forbidden paths (camera_mf.rs, simulcast.rs, openroom-media/, session.rs, pipeline.rs, hw_codec.rs, net_quality.rs, web/) DIFF_LINES=0 vs `af8afdc`.

**Honesty.** Verified (headless): machine matrix + shared atomics, normalize EN/VI + Kelvin regression, env parse table, gate decision matrix, classify priority incl rect-fail pause retention, tab_pause_notice edges, report_screen mapping 7 replies, dock actions (paused -> Return, tab_closed -> Dismiss), identity-for-target, affinity exclude_active_for + imp 0x11 equality, auto-restore predicate truth table, NEG1/NEG2; the measured runs above (media 454/0, desktop 480/0, stub builds, fmt rc=0, clippy rc=0) and every final-tree file:line in the Fix paragraph. Unverified (operator live, checklist row 48): TH1 sequence on real Chrome/Brave (switch tab in same window -> remote freezes on last verified frame, never shows new tab; paused dock notice + Return-to-shared-tab reactivates; in-tab navigation keeps streaming; YouTube F fullscreen and Chrome F11 keep streaming; closing shared tab ends share cleanly TabClosed + WDA restored), TH2 Window-share tab-switch follows + app-switch stays window-locked, TH3 Monitor unchanged, log lines at INFO (exclude_active/wda_supported fields; no auto-restored INFO when window was normal), tab-lock init log line, 1080p HW / 720p SW visual check in isolated no-occlusion Chrome. Not-done: FnF-8 untouched (camera fps, loopback loss/PLI, web mirror); no SendInput tear-off, no CDP/extension (explicit non-goals); Tab-Lock never engages for Window/Monitor. Deviation (i): CreateEventW via a direct kernel32 extern declaration (crates/openroom-client-media/src/tab_lock.rs:643; the windows crate gates it behind Win32_Security, not enabled for openroom-client-media - a Cargo feature swap is left to primary discretion, as shipped it is the extern). Deviation (ii): the probe cache request also caches ControlType, the TabControl is located by bounded BFS then FindAllBuildCache(Children, true-condition, cache) on it, cached Name + cached SelectionItem pattern, RuntimeId read live per TabItem via the existing SAFEARRAY copy+destroy reader. Deviation (iii): note_active mirrors to shared on transitions/TargetSelected/TabStripHidden verdicts only. Deviation (iv): paused-branch keepalive/PLI encodes do not fold the governor EMA or encode_ms counters (telemetry gains trailing tab_lock_drops). Deviation (v): examples/screen_probe.rs pre-existing borrow-of-moved-target compile bug (present at af8afdc, untouched by FnF-7d feature work) fixed with one .clone() drive-by so --all-targets clippy is clean. Deviation (vi): uitest.rs 16 ScreenReply literals gained tab_paused/tab_closed false fields (primary mechanical).
## W2-FnF-7e - ALT+TAB transitions never drop the share + tab-close ends cleanly (2026-12-15)

**Status: complete on working tree over `163c543` (gate line appended by primary after gate run).** An ALT+TAB fullscreen toggle no longer ends a live WGC share: a spurious Item.Closed, three failed pool recreates, five failed readbacks and odd-height frames all recover in place through a budgeted re-attach instead of latching the share closed. A Ctrl+W tab close now ends the share cleanly (TabClosed) within ~0.5-0.8 s with 0 leaked frames, and a first TargetMissing holds fail-closed instead of leaking. Row 49 UNVERIFIED (operator live).

**Gap.** Two live failures rode the FnF-7d machinery: ALT+TAB fullscreen transitions (YouTube F in, F out, Zoom Web F) dropped established shares, and closing the shared tab leaked frames and then never ended the share at all. Receipt: `docs/perf/raw/wave2-fnf7e-alt-tab-tabclose-fixes-2026-12-15.txt`.

**Root cause.** WGC side: a pool recreate cleared the caller's target, so the next frame converted at native size with the plain converter - an odd axis (1920x1079) returned None, readback returned Err, and the share latched open=false; a single readback Err killed the share the same way; a spurious Item.Closed or three failed recreates killed live windows outright; and none of it was logged. Tab-lock side: TargetMissing #1/#2 left the lock Active (the leak) while the periodic probe gate required state != Active, so the third miss that closes the lock was never probed (deadlock by gating); a stale TargetSelected raced a concurrent selection change and confirmed Active with the post-probe title, poisoning verified_title; BFS budget exhaustion and a non-fullscreen missing strip both returned TabStripHidden (fail-open).

**Fix.** WGC recovery lives in `crates/openroom-client-media/src/screen_wgc.rs` plus the new pure policy module `crates/openroom-client-media/src/wgc_reattach.rs` (registered at `crates/openroom-client-media/src/lib.rs:307`): `ActiveCapture` at `crates/openroom-client-media/src/screen_wgc.rs:563` (`Drop` at :581) is the rebuildable bundle; `build_capture` at :740 installs the Closed handler that logs WARN `wgc capture item closed` at :810-:813 and sets the flag :574 reads; `try_reattach` at :842 probes `GetDeviceRemovedReason` at :849 and recreates the device stack when removed (SAFETY on `CreateDirect3D11DeviceFromDXGIDevice` at :854-:856), rebuilds at :864 and logs `wgc capture recovered via re-attach` at :878-:882. `frame` at :1071 latches genuine window death at entry before the is_open early return (:1077-:1091, `reason="hwnd_destroyed"` at :1084), then runs the re-attach gate (:1102-:1106) - destroyed ends, iconic burns no budget (:1123-:1142), backoff answers None with no sleep (:1144-:1149), exhaustion closes (:1164-:1171) - with recreate>=3 (:1259-:1266) and readback>=5 (:1298-:1304) both scheduling the gate instead of ending, the <2 size guard (:1202) keeping the share open, and readback converting floored through `bgra_to_i420_fit` (:1040-:1047, defined at `crates/openroom-client-media/src/screen.rs:195`). `is_open` at :1321 reads a destroyed window closed at zero delay (:1331-:1333) and deliberately excludes the Closed flag (:1335-:1340). The pure policy is `reattach_backoff` at `crates/openroom-client-media/src/wgc_reattach.rs:26` (50/100/200/300 ms, cap 500 ms) and `reattach_exhausted` at :40 (attempts >= 12 AND elapsed >= 4 s, :41), with the odd-dimension pin at :70 (1920x1079 None -> 1920x1078 fit). Tab-lock fail-closed lives in `crates/openroom-client-media/src/tab_lock.rs`: the miss arm at :272 drops Active to PendingVerify on miss #1 (:284-:286) and closes on the third miss at least 400 ms after the first (:277-:283); cadence helpers `needs_fast_periodic_probe` at :173 and `periodic_probe_interval` at :184 (150/500/2000 ms) drive the periodic gate (:1400-:1402) and the 150/175 ms wait clamp (:1482-:1487); `is_probe_needed` at :488 and the CAS `note_pending` at :543 mirror the pending word without signalling; `run_guard` at :1309 eliminates the race by reading epoch/title before the probe (:1413-:1415), re-signalling and continuing on a raced positive verdict (:1425-:1443) and confirming with `note_active(title_before)` at :1452; `ProbeDiag` at :988 carries the BFS `budget_exhausted` flag (:1079, transient return at :1128-:1139) and the TargetMissing INFO log at :1468-:1479 names the count; `TabStripHidden` is fullscreen-gated through `is_window_fullscreen` at :998 over `rect_covers_monitor` at :117 (:1141-:1148, :1209-:1213, :1294-:1298), non-fullscreen staying TransientError (:1150-:1160). Caller compatibility is read-only verified: `frame` None with `is_open` true keeps the share alive (`crates/openroom-desktop/src/screen.rs:1096`, end check at :1540), PendingVerify drops silently (`tab_gate_decision` at :880, arm :888, drop :1289-:1302), TabClosed ends cleanly (:886, :1285-:1287) - desktop untouched. The lines above are this tree's lines.

**Tests.** Media lib (features audio-device,camera-mf,screen-wgc, MSVC) 461 passed 0 failed; stub builds tab_lock 26/0 + wgc_reattach 3/0 (default-features); fmt rc=0; clippy --all-targets -D warnings rc=0 both feature sets. NEG1 verbatim: fail-closed arm disabled (`false && state==Active` at `crates/openroom-client-media/src/tab_lock.rs:284`) -> target_missing_fails_closed rc=101 -> restored byte-identical (hash match) -> PASS. NEG2 verbatim: `reattach_exhausted` attempt threshold 12 -> 99 (`crates/openroom-client-media/src/wgc_reattach.rs:41`) -> wgc_reattach tests rc=101 -> restored byte-identical (hash match) -> PASS. QA: code r1 FAIL (2 defects: destroyed-latch unreachable because the is_open early-return pre-empted it - HWND-recycle risk, major; missing SAFETY comment on CreateDirect3D11DeviceFromDXGIDevice in try_reattach, minor) -> entry-latch fix before is_open + SAFETY -> code r2 PASS; audit r1 PASS (unsafe recount reproduced); defects=0. Gate PASS 14/14 rc=0 (1229/1229 both modes, kpi rc=0; attempt 1 failed only on an unrelated receive-path load flake in the audio-device step, attempt 2 PASS).

**Locks.** unsafe recount 569/28 (FnF-7d close, `163c543`) -> 578/28 (FnF-7e); the new file is `crates/openroom-client-media/src/wgc_reattach.rs`. The whole diff is 4 files: `crates/openroom-client-media/src/lib.rs` (+1 mod line at :307), `crates/openroom-client-media/src/screen_wgc.rs`, `crates/openroom-client-media/src/tab_lock.rs`, `crates/openroom-client-media/src/wgc_reattach.rs` (new). Forbidden paths DIFF_LINES=0 vs `163c543`: hw_codec.rs, desktop files, camera_mf, simulcast, openroom-media, session, pipeline, net_quality, web, Cargo.toml all untouched. Clippy note: features clippy initially failed large_enum_variant (ScreenSource::Wgc variant >=320B after the refactor); capture AND capture_target are boxed inside WgcScreen (`crates/openroom-client-media/src/screen_wgc.rs:602`, :608), ScreenSource untouched.

**Honesty.** Verified (headless): machine fail-closed matrix + cadence helpers, note_pending CAS, rect_covers_monitor cases, reattach backoff/exhausted boundaries, odd-dim fit 1920x1079 -> 1920x1078 (bgra_to_i420 None), NEG1/NEG2, caller invariants by code inspection; the measured runs above (media 461/0, stub builds tab_lock 26/0 + wgc_reattach 3/0, fmt rc=0, clippy rc=0 both feature sets) and every final-tree file:line in the Fix paragraph. Unverified (operator live, checklist row 49): ALT+TAB fullscreen transitions HW+SW x10 never drop; spurious-close recovery logs; odd-height frames stream; Ctrl+W tab-close ends within ~0.5-0.8 s with 0 leaked frames (second-client view); immediate Ctrl+W without fullscreen; genuine Alt+F4/X close stops promptly with reason=hwnd_destroyed. Not-done: FnF-8 untouched (camera fps, loopback loss, web mirror); desktop/hw_codec untouched per spec guardrails. Deviation (i): GetDeviceRemovedReason in windows 0.62 returns Result<()> (Err is a reason other than S_OK), not HRESULT (`crates/openroom-client-media/src/screen_wgc.rs:849`). Deviation (ii): frame() entry destroyed-latch plus the retained gate destroyed branch as defense-in-depth, reachable if the window dies mid-pull between the two queries (`crates/openroom-client-media/src/screen_wgc.rs:1077`, :1112). Deviation (iii): periodic_probe_interval checks TabClosed first (2000 ms; the guard never polls when Closed, though a signalled probe on a closed lock still runs one no-op roundtrip) (`crates/openroom-client-media/src/tab_lock.rs:184`, :1400). Deviation (iv): ProbeDiag.budget_exhausted carries construction-side only (allow(dead_code) on the struct) (`crates/openroom-client-media/src/tab_lock.rs:987`).
## W2 master audit remediation - audio, camera, MF codec and desktop state machines (2026-12-15)

**Status: complete on working tree over `b205a8b` (gate line appended by primary after gate run).** The master-audit remediation across audio (AEC/AEC3 hardening, opus-pure FEC root cause, Linux device-name rules), camera (strided YUYV, PipeWire multi-plane, V4L2 fd/buffer ownership, supervisor wake edge-detection) and the MF HW codec + desktop state machines (pump tokens, stream-change retry, arm_lock/flush teardown, join/share-start sequences, conditional grid-close teardown, session env overrides). 19 files, hw_codec.rs DIFF_LINES=0. Row 50 UNVERIFIED (operator live).

**Gap.** A cluster of measured audit defects: the NLMS warm-up could be burned by silence and a large realign cancelled the wrong samples; opus-pure coded no in-band FEC despite the flag being set; monitor/playback-only Linux names were offered as microphones; packed-YUYV/PipeWire/V4L2 strides were mishandled (padded rows, zero bytesperline, bogus bytesused/sequence); supervisor backoff sleeps could fold a pending wake into their baseline (full-backoff delay) and retain stale frames into Off/Lost/Paused; MF async pumps could starve the drain behind a refused feed, underflow event tokens, spin on a failed stream-change retry and re-arm a severed sink; desktop join/share-start replies had no staleness identity, a start whose exclusion was already applied hung waiting for a reply that never comes, teardown closed the synthetic grid on failure paths its ticker still needs, and lobby toggles snapped back under env overrides. Receipt: `docs/perf/raw/wave2-master-remediation-2026-12-15.txt`.

**Root cause.** Opus FEC: opus-pure's decide_fec returns false when packet_loss_perc == 0 regardless of use_inband_fec/Application and the encoder defaults it to 0, so the flag alone coded no LBRR (the Voip Application switch is secondary - Audio does not gate decide_fec). AEC: warm-up counted silent samples and the estimator peak search ran per decimated sample. Camera: converters assumed packed rows, bytesperline was trusted, the fd/buffers had manual close/unmap paths, and supervisor wake was level-based (steady enabled=true reads as a wake) with no pending-at-entry recheck. MF codec: token counters could wrap below zero, a refused optimistic feed blocked the drain, a failed stream-change retry looped to the deadline, and the sink could re-arm after sever. Desktop: net replies carried no sequence, share-start chain replies carried no id, the exclusion gate conflated "already applied" with "reply pending", and teardown always closed the grid. Two premises did not survive checking: the decoder needs no attach_dxgi_manager (left unchanged) and gpu/main was already single-threaded at the env write (no move).

**Fix.** Audio: NLMS warm-up spent only on live far-end samples with a floor-settle early arm (`SETTLE_SAMPLES` at `crates/openroom-client-media/src/aec.rs:191`), large-realign reset in `realign` at :262, non-finite sanitization in `process` at :305 and estimator `push` at :542, per-block `refresh_peak` at :603 with magnitude compare; AEC3 delay re-asserted per capture block (`set_delay` at `crates/openroom-client-media/src/aec3.rs:114`, pinned at :368). Opus: `apply` at `crates/openroom-client-media/src/audio.rs:378` sets `packet_loss_perc = 10` when FEC is on at :397 alongside `use_inband_fec` at :381, Voip in `new` at :365/`reset` at :440, PLC sized from the last packet (`last_frame_size` at :193), impossible frame sizes refused at construction (:361). Linux names: `contains_ascii_ci` at `crates/openroom-client-media/src/audio_linux.rs:65` / `is_monitor` at :79 reject monitors and playback-only tokens as inputs. Camera: `packed_yuyv_to_i420` at `crates/openroom-client-media/src/camera.rs:71` honours caller stride and refuses sub-packed strides; `combine_open_errors` at `crates/openroom-client-media/src/camera_backend.rs:185` keeps both backend reasons; MF negative stride rejected at open (`crates/openroom-client-media/src/camera_mf.rs:677`, no row-flip - such cameras fail open cleanly); PipeWire per-plane conversion (`plane_slice` at `crates/openroom-client-media/src/camera_pipewire.rs:808`, `i420_from_planes` at :742, `nv12_from_planes` at :766) with stream properties kept alive and deliberately never freed (`make_stream_properties` at :681 - copied-vs-transferred ownership is unproven from the headers; leak-safe over double-free) and `reclaim_shared` at :663; V4L2 single-owner `OwnedFd` (field at `crates/openroom-client-media/src/camera_v4l.rs:519`), RAII `BufferGuard` at :492 in `prepare` at :584, `fallback_stride` at :471 packs YUYV at width*2 for zero bytesperline (QA r1 major); supervisor edge-detected wake (`wake_requested` at `crates/openroom-client-media/src/camera_supervisor.rs:281`, `notify_wake` at :316) with pending-at-entry recheck in `sleep_sliced` at :355 (enabled-level exception documented), `clear_frame` at :248 before Off/Lost/Paused, `FinishedGuard` panic backstop at :615. MF codec: saturating tokens (`saturating_dec_token` at `crates/openroom-client-media/src/codec_mf.rs:419`, `restore_token` at :439), feed-then-drain pump ordering (encoder `pump_async` at :1766), one-shot stream-change retry in `drain_one` (encoder :1720, decoder :2473) with `stream_change_exhausted` (:1522, decoder :2257) exiting the pump at once, `arm_lock`-ordered `sever_sink` at :486 and `flush_and_shutdown` at :446 before sever; decoder `attach_dxgi_manager` absence verified and left unchanged (comment at :1982; encoder call at :1370, definition at :804). Desktop: join sequence (`bump_join_seq` at `crates/openroom-desktop/src/app.rs:900`, echoed by `Command::Create(u64, ..)` at `crates/openroom-desktop/src/net.rs:36`), share-start ids (`allocate_share_start` at app :911, `share_start_is_current` at :932) with sync-None dispatching SetScreen at once (`sync_capture_exclusion_gate_inner` at :1020), conditional grid-close teardown (`teardown_meeting_state` at :944 - close_grid only where the meeting is dropped; `Grid::tick` at `crates/openroom-desktop/src/grid.rs:359` indexes frames), session env overrides resolving before file/env (`aec_session_override` at app :312, `aec_enabled` at :564; settings.rs env-note wording flagged follow-up, not changed). gpu/main checked already safe and unmoved (`apply_default_backend` at `crates/openroom-desktop/src/gpu.rs:52` after synchronous `logging::init()` at `crates/openroom-desktop/src/main.rs:150`). e2e stderr drain joined only after child exit (`join_stderr_drain` at `crates/openroom-desktop/src/e2e.rs:155`); free-port TOCTOU documented, retry-launch not implemented (`free_tcp_port` at :267, residual race doc at :260). The lines above are this tree's lines.

**Tests.** WSL media lib: full lib run pre-fix 499 passed / 1 failed (send loopback DC seed - the VoIP SILK high-pass legitimately removes DC; seed changed to a 440 Hz tone, standalone PASS); targeted post-fix camera_v4l+camera_supervisor+a_muted_mic 37/37 PASS. Desktop WSL 481 passed pre-fix (join_card test at `crates/openroom-desktop/src/app.rs:4151` updated to the filled-heading contract); e2e 10/10 PASS with openroomd built. MSVC check media PASS, desktop --tests PASS, clippy --tests -D warnings PASS, cargo check --workspace --all-targets (WSL) PASS, fmt --check PASS. 44 new tests: aec 4, aec3 1, audio 4, audio_linux 3, camera 3, backend 1, pipewire 2 (+ updated SPA pod choice tests), supervisor 5, v4l 4, codec 1, desktop app 15, desktop camera 1. Gate PASS 14/14 rc=0 (1265/1265 both modes, kpi rc=0; attempt 1 failed only on 11 camera_pipewire clippy lints in Linux-cfg code, fixed; attempt 2 only on a send_video timing flake under load, passes standalone; attempt 3 PASS).

**Locks.** unsafe recount 578/28 (`b205a8b`) -> 598/28 (+20 words / 0 files net; camera_pipewire +16, codec_mf +4, camera_mf +1, camera_v4l -1 - reproduced by whole-word diff recount). The whole diff is the 19 files listed in the receipt section 1 (`crates/openroom-client-media/Cargo.toml` + 12 media src files + 6 desktop files). Forbidden paths DIFF_LINES=0 vs `b205a8b`: hw_codec.rs verified; no web/, server/SFU, session/publish or FnF-8-scoped file in the diff.

**QA.** zr-qa-code r1 FAIL (1 major: v4l YUYV zero-bytesperline stride fallback + 2 minor: encoder pump ordering, e2e stderr join) -> fixes -> zr-qa-code r2 PASS; zr-qa-audit r1 FAIL (2 minor supervisor doc/wake) -> fixes -> zr-qa-audit r2 PASS; defects=0 both.

**Honesty.** Verified (headless): the measured runs above (WSL media pre-fix 499/1 with DC-seed diagnosis -> 440 Hz standalone PASS, targeted post-fix 37/37, desktop WSL 481 pre-fix, e2e 10/10 with openroomd built, MSVC/clippy/workspace-check/fmt PASS), the 44 new tests, the unsafe recount delta, hw_codec.rs DIFF_LINES=0, and every final-tree file:line in the Fix paragraph. Unverified (operator live, checklist row 50): real MF camera (stride incl. padded/negative-stride drivers, OnReadSample race under hardware), HW encoder/decoder pump token behaviour on QSV/NVENC/AMF (STREAM_CHANGE retry, arm_lock, flush/shutdown), PipeWire camera auto-connect properties + multi-plane delivery on real WirePlumber, V4L2 real-device streaming (OwnedFd/BufferGuard/re-queue ioctl paths untested without hardware), AEC/AEC3 on real acoustic paths (headless synthetic only), desktop share-start/join-seq/chat state machines under live server timing. Not-done: FnF-8 untouched; screens/settings.rs env-note wording follow-up; e2e port retry-launch (TOCTOU documented, not fixed); decoder attach_dxgi_manager left unchanged (premise correction).

## W2 dot3 Row50 fixes - silent-exit trace, MF first-frame transient, str0m clock prime (2026-12-15)

**Status: complete on working tree over `5e85539` (gate line appended by primary after gate run).** Three Row50 leftovers closed headless: the s5-opus20 silent exit is now attributable (panic hook + close-arm INFO + post-`run()` line; the Row50 exit itself stays recorded unexplained - graceful close vs abrupt end are indistinguishable on that evidence), the MF first-frame `E_UNEXPECTED` is a bounded startup transient whose strike limit escalates to `Err` so the AutoH264Encoder software fallback engages (NVIDIA `0xC00D36B2` rejection unchanged, clean fallthrough to Intel QSV by design), and a fresh str0m `Rtc` is clock-primed on the SFU and both client paths so joins stop warning `Time went backwards`. 7 files, hw_codec.rs DIFF_LINES=0. Row 51 UNVERIFIED (operator live).

**Gap.** (1) Row50 s5-opus20 ended silently: server-s5.log shows a clean signalling drop at 13:43:12.6Z ("dropping on request" Pub+Sub) 0.7 s after the last desktop log line, healthy frames, 0 panics - no shutdown or panic trace, so graceful close vs abrupt end cannot be told apart (the Row50 report records the exit as unexplained; this pass does not assert the close arm ran). (2) An async MFT's first feed answered `E_UNEXPECTED` (0x8000FFFF) and dropped the frame, the NVIDIA candidate's `MF_E_INVALIDREQUEST` (0xC00D36B2) at ActivateObject surfacing as cosmetic hex-dedupe noise. (3) Per-join `Time went backwards` warns (94x across the row50 server logs, clustered at joins, no panic - the counter saturates at zero on this std). Receipt: `docs/perf/raw/wave2-dot3-row50-fixes-2026-12-15.txt`.

**Root cause.** Track A is unknown by evidence (that is the defect: no trace either way). Track B: the async startup race refuses the first feed with `E_UNEXPECTED` before any NeedInput token exists, and the shipped code had no bounded retry - unbounded, a wedged MFT would drop `Ok(None)` forever and never trip the Auto software fallback. Track C: `Rtc::new` leaves str0m's `last_now` at `already_happened()` (BEGINNING prime, now minus 3600 s); that origin reaches dimpl's `sctp.init`/`Random::new` at accept/connect while dimpl's own BEGINNING was primed later, so every join steps backwards once. No cascade: the server clock warns did not cause the client exit (graceful signalling drop proven), the MF first-frame drop self-recovered in the same instance, and the client exit is unrelated to either.

**Fix.** Track A: panic hook installed by `logging::init` at `crates/openroom-desktop/src/logging.rs:52` via `install_panic_hook` at :105 (exactly once, previous hook taken at :107 and chained; body is only the pure `panic_payload` at :125 / `format_panic` at :137 formatters), `Message::CloseRequested` INFO at entry at `crates/openroom-desktop/src/app.rs:1559` before any teardown, and a post-`run()` match in main at `crates/openroom-desktop/src/main.rs:202` (INFO at :203, ERROR at :204; accepted gap: hook install wiring not unit-tested - global `Once`, helpers pinned, close-arm capture test proves the subscriber path - comment at `crates/openroom-desktop/src/logging.rs:580`). Track B: `is_transient_feed_refusal` at `crates/openroom-client-media/src/codec_mf.rs:148` classifies `MF_E_NOTACCEPTING` (0xC00D36B5) || `E_UNEXPECTED` (0x8000FFFF, const at :140) as a startup transient with token-free optimistic retry within `ASYNC_DEADLINE` at :117, decoder mirrored via `try_feed_head` `allow_startup_transient` at :2744 (arm at :2755); `TRANSIENT_EXPIRY_LIMIT` 3 at :159 via `next_transient_strikes` at :166 escalates consecutive no-progress `E_UNEXPECTED` pumps to `Err` at :2010 so the AutoH264Encoder software fallback engages at `crates/openroom-client-media/src/hw_codec.rs:680` (NOTACCEPTING-only expiries never strike; decoder bound is the 90-sample queue `Err` at `crates/openroom-client-media/src/codec_mf.rs:2851`); `pump_sync` unchanged at :1809 (no async startup race on sync MFTs, rationale at :1805); NVIDIA `step()` hex-dedupe via `e.message()` at :282 (fn at :276) - the `0xC00D36B2` rejection itself is FnF-6-proven shipped behaviour (unlock succeeds, NVIDIA-adapter device proven insufficient/removed, clean fallthrough to Intel QSV + candidate cache, one rejection per HW encoder selection in row50 (two in the long-lived s6 process after an OpenH264 fallback)). Track C: prime `Input::Timeout(Instant::now())` right after build in the SFU `build_rtc` at `crates/openroom-media/src/sfu.rs:990` (fed at :1031, warn+continue), in `crates/openroom-client-media/src/session.rs:335` and `crates/openroom-client-media/src/publish.rs:230` (both propagate `SessionError::Clock`, variant at `crates/openroom-client-media/src/session.rs:101`); defensive `monotonic_next` clamp at `crates/openroom-media/src/sfu.rs:651` applied in `poll_all` at :1654 (clamp at :1663) - accepted wiring gap recorded at `crates/openroom-media/src/sfu.rs:3894`: the anchor test pins the prime via `poll_output`, never `poll_all`. The lines above are this tree's lines.

**Tests.** Layering 4/4 PASS; WSL openroom-media monotonic + anchor 2/2 PASS; desktop logging panic x3 + close-arm capture 1/1 PASS (negative proof: INFO line disabled -> close-arm test FAIL -> restored SHA-256 identical -> PASS, primary executed); client-media session 6/6 PASS; MSVC transient classification + strikes PASS; MSVC desktop --tests check PASS; clippy -D warnings PASS (pre-round-2-fix gate run, superseded). 8 new/extended tests: logging 3 (`a_panic_with_a_location_names_payload_thread_and_place` at `crates/openroom-desktop/src/logging.rs:591`, `a_panic_without_a_location_still_names_payload_and_thread` at :604, `a_non_string_panic_payload_reads_as_the_sentinel` at :610), app close-arm 1 extended (`a_window_close_request_leaves_the_meeting_and_returns_to_welcome` at `crates/openroom-desktop/src/app.rs:7365`), sfu 2 (`monotonic_next_passes_in_order_stamps_and_clamps_regressions` at `crates/openroom-media/src/sfu.rs:3902`, `an_accepted_session_timeout_is_anchored_at_a_real_now` at :3929), codec transient classification 1 extended w/ the 0xC00D36B2 negative at `crates/openroom-client-media/src/codec_mf.rs:3114` (`transient_feed_refusal_classifies_startup_codes_only` at :3102) + strikes 1 (`transient_strikes_reset_increment_and_preserve` at :3120). Gate PASS 14/14 rc=0 on the final tree (1271/1271 both modes, kpi rc=0, attempt 1; the earlier pre-round-2 gate run was superseded by the QA strike-counter fix).

**Locks.** unsafe recount 598/28 (`5e85539`) -> 599/28 (+1 word / 0 files net; the new unsafe is the codec_mf optimistic-retry block). The whole diff is 7 files: `crates/openroom-client-media/src/codec_mf.rs`, `crates/openroom-client-media/src/session.rs`, `crates/openroom-client-media/src/publish.rs`, `crates/openroom-media/src/sfu.rs`, `crates/openroom-desktop/src/app.rs`, `crates/openroom-desktop/src/logging.rs`, `crates/openroom-desktop/src/main.rs`. Forbidden paths DIFF_LINES=0 vs `5e85539`; `crates/openroom-client-media/src/hw_codec.rs` untouched (DIFF_LINES=0).

**QA.** zr-qa-code r1 FAIL (1 major: unbounded-transient fallback defeat + 1 minor: close-arm test pin) -> fixes -> zr-qa-code r2 PASS; zr-qa-audit r1 FAIL (6 minor: Row50 wording x4, monotonic rationale, stale SessionError clause, main panic scope, 36B2 pin, pin gaps) -> fixes -> zr-qa-audit r2 FAIL (1 minor: sfu note overclaim) -> fix -> zr-qa-audit r3 PASS; defects=0 final.

**Honesty.** Verified (headless): layering 4/4; WSL openroom-media monotonic + anchor 2/2; desktop logging panic x3 + close-arm capture 1/1 (+ negative proof FAIL -> restored SHA-256 identical); client-media session 6/6; MSVC transient classification + strikes PASS; MSVC desktop --tests check PASS; clippy -D warnings PASS (pre-round-2-fix gate run, superseded); unsafe recount 598/28 -> 599/28; hw_codec.rs DIFF_LINES=0; every final-tree file:line in the Fix paragraph. Unverified (operator live, checklist row 51): (a) live server no-warn confirmation over a full join cycle (openroomd + desktop session); (b) MF camera/screen first-frame on QSV without the E_UNEXPECTED warn (needs a live share start); (c) NVIDIA candidate still rejects cleanly to QSV (expected, by design); (d) a clean window close now produces the INFO entry + exit lines live; (e) the media-worker panic hook line live - owner-verifiable only via a deliberate fault-injection build (do not induce a panic in the prod path). Not-done: FnF-8 untouched; the live Row50 re-run (row50-run-2) as a regression soak; hook-install and `poll_all` clamp wiring unit tests (accepted gaps). The `_audit_dot3` bundle in the worktree root is the user's untracked snapshot (sensitive-scan sole hit; must leave the worktree before any push - NOT deleted by us).

## W2 dot3 Row50 fixes - Row 51 live verification addendum (row51-run-1, 2026-12-16)

**Status: PARTIAL - Gate B2 FAIL (row51-run-1, frozen `283ec0c` binaries).** Live verification of checklist row 51: Gate A PASS (s5 sustained 126.3s, liveness 16/16, opus20 frame_samples=960 encode_errors=0; close chain `window close requested` at `crates/openroom-desktop/src/app.rs:1559` -> server `dropping on request` -> `iced application exited (normal termination)` at `crates/openroom-desktop/src/main.rs:203` in all four desktop logs, exit codes 0/0/0/0, zero premature exits/panics); Gate B1 PASS (NVIDIA rejection single-hex, duplicate-hex lines 0, 2 rejections per s2 log = 2 encoder selections, QSV selected once per log); Gate C PASS (`Time went backwards` 0 in server-s2.log + server-s5-opus20.log, panics/SessionError/Clock/ERROR-level all 0; Pub Completed s2=3/s5=2); Gate B2 FAIL (`0x8000FFFF` INFO fallback x6 total, 2 per s2 log vs required 0, zero steady `backend=mf-hw` sends - all steady sends `backend=openh264` with encode_errors=0; QSV decode selected 0 with OPENROOM_HW_DECODE unset, decode not claimed either way). Sweep: WARN 10 across 6 logs, ERROR 0, panic 0. Row 51 remains UNVERIFIED. Full counts, mechanism analysis (not a proven trigger), boundaries and teardown record: section 7 of `docs/perf/raw/wave2-dot3-row50-fixes-2026-12-15.txt`; evidence under `.opencode/zr-cua-loop/row51-run-1`. gate.ps1 was run at the `283ec0c` code state in the prior mission; this addendum is a live-verification record, not a gate claim. The follow-up B2 fix needs a separate diagnosed mission + live re-verification; this docs commit contains ONLY docs (zero .rs).

## W2 dot3 Row50 fixes - Row 51 run-2 live verification addendum (row51-run-2, 2026-12-16)

**Status: PARTIAL - B1/B2/C PASS, Gate A FAIL (row51-run-2, `d0dd6fb` binaries).** Run-2 of checklist row 51 against the B2 drain-transient fix commit `d0dd6fb2cd9a73ed7b78ae0929520661442c2239` (gate PASS 14/14, 1271/1271, attempt 1 on that code commit; QA for the fix delta single-round code PASS + audit PASS - the code r1 FAIL -> r2 PASS / audit r1 6 minor -> r2 1 minor -> r3 PASS history in the entries above belongs to the `283ec0c` wave). Row 51 remains UNVERIFIED. Full counts: section 8 of `docs/perf/raw/wave2-dot3-row50-fixes-2026-12-15.txt`; evidence under `.opencode/zr-cua-loop/row51-run-2`. This docs commit is to be created by the primary (no docs commit hash is claimed here); this addendum is a live-verification record.

**Gate B2.** PASS live: `0x8000FFFF` total 0 including DEBUG in A/B/B-rejoin, `falling back to OpenH264` 0, steady `backend=mf-hw` screen sends A=26/B=7/B-rejoin=6 all encode_errors=0 at 1920x1080; decode with `OPENROOM_HW_DECODE=1`: B mf-hw decoder selected x2, decode-receive screen mf-hw x18 errors=0 (A decode 0 lines presenter, B-rejoin decode 0 alone). Proven root cause: encoder `drain_one` STREAM_CHANGE-retry `E_UNEXPECTED` propagated `Err` past the feed transient classification (71-89ms timing excludes 3-strike expiry); fix in `d0dd6fb` - raw-Error drain at `crates/openroom-client-media/src/codec_mf.rs:1799`, `is_transient_drain_unexpected` catch at :160 (arm :2027), `pump_progressed` strike accounting at :197 (wedged-after-feed still escalates at limit 3), decoder mirror via `drain_unexpected` (field :2501, catch :2915), sync unchanged, zero new log lines; negative proof rc101 -> hash-identical restore.

**Gate B1.** PASS: single-hex NVIDIA rejections A=1/B=1/B-rejoin=1 (run-2 log lines cited in receipt section 8), duplicate-hex lines 0, QSV selected latencies 361.524/190.447/220.418ms.

**Gate C.** PASS: `Time went backwards` 0 in both server logs; Pub Completed s2=3 media added 9, s5=2 media added 5; panics 0, ERROR 0, SessionError 0.

**Gate A.** FAIL: B/B-rejoin/S5 close chains intact in order (`window close requested` at `crates/openroom-desktop/src/app.rs:1559` -> server `dropping on request` -> `iced application exited (normal termination)` at `crates/openroom-desktop/src/main.rs:203`), exits 0/0/0; S5 sustained 96.8s, liveness 16/16, opus20 frame_samples=960 encode_errors=0. Desktop A abrupt exit -1073740940 (0xC0000374 STATUS_HEAP_CORRUPTION) at 00:37:18Z with NO close chain, NO panic/ERROR, anomalous last audio line (period_frames=96 period_ms=2.0 dev_delay_measured=true vs 480/10.0/false elsewhere); root cause NOT proven from logs (no dump captured, causation unestablished, WDA-excluded driver-click confound recorded honestly); NO fix attempted per binary-freeze + at-most-one-iteration rule; next step would be a diagnosed mission with WER dump capture (row51-run-3). Sweep: WARN 10, ERROR 0, panic 0, timeout 0. Row 51 remains UNVERIFIED.

## W2 dot3 Row50 fixes - Row 51 closure addendum (row51-run-3 + supplement-b, 2026-12-16)

**Status: VERIFIED - all 5 gates PASS on run-3 + supplement (same frozen `d0dd6fb` binaries, hashes start+end unchanged).** Row 51 is closed behaviorally: Gate A, Gate A-Stress, Gate B1, Gate B2 and Gate C all PASS live, with the run-2 Desktop A heap-corruption mechanism explicitly UNPROVEN (see boundary below). Full counts: section 9 of `docs/perf/raw/wave2-dot3-row50-fixes-2026-12-15.txt`; evidence under `.opencode/zr-cua-loop/row51-run-3` (supplement-b inside it). No docs commit hash is claimed here (the primary creates it after audit).

**Gate A.** PASS: exits A/B/B-rejoin/S5 all 0; close chains verbatim order x4 (`window close requested` at `crates/openroom-desktop/src/app.rs:1559` -> `dropping on request` at `crates/openroom-http/src/ws.rs:347` break -> drop at :392 -> `iced application exited (normal termination)` at `crates/openroom-desktop/src/main.rs:203`); S5 publishing 02:43:04.847166Z -> close 02:44:30.663432Z with liveness 13/13 (run-2 opus times not reused for run-3).

**Gate A-Stress.** PASS: exact run-2 trigger recipe fired on sharing A (clicks (748,958)/(708,958)/(222,960), verified Alt->Default mic switch, Stop/Start x2) - A survived, heartbeats pf480 continuing, >12s audio gaps only at intentional stops, dumps 0 throughout; two repro attempts NOT-REPRODUCED before that.

**Gate B2.** PASS (Auto: OPENROOM_HW_VIDEO unset, OPENROOM_HW_DECODE=1): `0x8000FFFF` total 0 all logs, fallback 0; steady mf-hw sends A=62, B-rejoin=9, supp-B=8 (B=0 sends, never presented; B decode x98, supp A2 decode x9, errors=0).

**Gate B1.** PASS: single-hex rejections A/B-rejoin/supp-B (<=1 per selection, duplicate-hex 0), QSV latencies 269.808/263.457/281.88ms.

**Gate C.** PASS: `Time went backwards` 0 both server logs; Pub Completed s2 x3 media x9, s5 x2 media x5; panics/ERROR/SessionError 0. Sweep WARN 10, ERROR 0, panic 0.

**Boundary.** The run-2 Desktop A `0xC0000374` mechanism remains UNPROVEN (no dump retained either repro attempt; audio trace at `crates/openroom-client-media/src/device.rs:1571`/`:1581` shows a backend-reported flip with no app-level reopen/error, causation not established; static audit found no proven culprit in our unsafe code - Ring :456, callback :1554, MF guard `crates/openroom-client-media/src/codec_mf.rs:1112`). No Track A code fix was made (binary freeze, no proven cause). VERIFIED here is behavioral closure on run-3 evidence, not a root-cause claim for the run-2 abort.

## OpenRoom Phase 2 - product-spec hardening (50 participants / 30h / 1080p / clean voice, 2026-12-16)

**Status: IMPLEMENTED + gate PASS (Commit 2 pending QA).** On top of the pure-rename commit, the four OpenRoom product requirements are hardened and test-proven; live objective proof rides Phase 3/4 (openroom-verify-1), subjective room confirmation stays optional for the user.

**50 participants.** Shipped default plan in openroomd.toml.example is now 50 seats / 108000 s (was 20 / unlimited); the 100-seat add-on keeps 108000 s. Cap enforcement is the existing plan mechanism (creator plan frozen at room creation, join beyond cap refused as RoomFull). Deterministic proof: a_fifty_seat_room_admits_fifty_and_refuses_the_fifty_first joins host+49 (measured 2.04 ms total in the MSVC run), roster 50 Active, 51st refused RoomFull { cap: 50 } with the 50 unaffected. SFU scale proof at the offer layer: a_fifty_seat_subscriber_offer_fits_the_media_section_cap submits the real 49x(camera+screen)+49 audio = 147-section subscriber offer through the live SFU accept path (cap 2048) and pins the no-budget policy arithmetic (top_h 6). A live 50-peer media run rides the Phase-3 s6-load verification, not a unit gate (49 real str0m endpoints are neither cheap nor deterministic as a unit test).

**30-hour limit.** Default plan duration 108000 s and accounts session_ttl_secs 86400 -> 108000, so no auth artifact expires before the hard meeting cap (cookie Max-Age follows the session TTL; anonymous credentials carry no TTL). Boundary proof: a_thirty_hour_room_is_alive_one_second_before_and_expired_at_the_deadline (warn once at 29h50m, Active at 29h59m59s, Ended{Expired} at exactly 30h00m00s). RTP wrap: local senders already run u64 ms clocks into str0m (wire u32 wraps at ~13.25h video / ~24.85h audio are str0m's extension domain); the one wrap-naive local spot, SenderRef skew in crates/openroom-client-media/src/jitter.rs, now extends via signed wrapping steps with a crossing unit test, and publish.rs pins media-clock monotonicity past both wrap periods and at 30h. No local Time went backwards source was found (SFU monotonic clamp + client clock primes unchanged).

**1080p screen share.** HW tier bitrate at a true 1920x1080 box is now 4_000_000 bps (was 3_000_000; the named 1080p cap constant is the tier, SFU screen budget default 6 Mbps leaves headroom). MF encoder preference is High -> Main -> Baseline (was Main -> Baseline) at both negotiation sites, and an explicit keyframe distance (fps*2) is set through the existing probed codec-API loop as VT_UI4 (the documented type for CODECAPI_AVEncVideoMaxKeyframeDistance; best-effort, live honoring unverified); the pinned windows crate exposes no AVEncVideoIntraFramePeriod GUID, so CODECAPI_AVEncVideoMaxKeyframeDistance is set best-effort instead of inventing a GUID. Software fallback stays at the proven 1280x720 ceiling. Unit pins: the_1080p_screen_tier_targets_4mbps, the_hw_1080p_tier_is_pinned_at_4mbps, mf_profile_order_prefers_high_then_main_then_baseline, mf_intra_frame_period_is_twice_the_fps.

**Clean voice.** Opus default bitrate 32_000 -> 64_000 bps, with the encoder now explicitly pinned (Voice signal, complexity 9, constrained VBR, fullband max) instead of inheriting opus-pure defaults; FEC assumption 10% -> 3% and receiver recovery is actually wired (decode_fec on single-packet holes in the pipeline loss path, bounded PLC unchanged beyond that). AEC3 internal pipeline runs at 48 kHz (was sonora 32 kHz default). An always-on 1-pole DC blocker (~80 Hz at 48 kHz) runs in the capture drain regardless of canceller state, and a post-NS soft limiter (knee 0.9, capped 0.989) sits before encode. RNNoise suppression is now a gain-domain blend (wet 0.8): the model output is delayed exactly one 480-sample frame against its input (measured corr 0.98 at lag 480), so a samplewise blend comb-cancels voiced fundamentals; the per-block wet/dry RMS gain applied to the dry signal keeps the suppression decision with no comb and no added latency. Objective bars in tests: AEC ERLE > 10 dB after convergence on a harmonic-speech far end at 25 ms / -6 dB with double-talk level preserved within 3 dB (static sine stacks alias AEC3's delay estimator and are not representative of voiced speech; retained probe numbers live in the Phase-4 objective receipt); NS gaps suppressed beyond -8 dB with speech level within 3 dB of dry; DC removed with 1 kHz tone preserved; hot signals limited below 0.99 with speech-level signals untouched; 64 kbps multitone round-trip exact 960-frame, peak < 0.99, lag-SNR > 15 dB.

**Gate.** scripts/gate.ps1 PASS 14/14 rc=0 on this tree (1290/1290 both auth modes; receipt docs/perf/gate-latest.txt). Targeted MSVC runs: openroom-client-media lib 484/484, MF/profile/GOP tests, desktop screen-tier tests, openroom-app 50-seat + 30h tests, openroom-media enforcement offer test -- all rc=0.

## OpenRoom Phase 3/4/5 - automated regression, autonomous objective proof, push readiness (2026-12-16)

**Status: COMPLETE (push-ready; no push performed).** Evidence under .opencode/zr-cua-loop/openroom-verify-1/ (s2-2, s5-opus20, s6-50, phase4-objective). Binaries at HEAD 5294628: openroomd.exe 10636288 B sha256 2938266F4E21497158A4EA45B7702547595A9B7365322A7B616F698D6DB75F38; openroom-desktop.exe 22221312 B sha256 11B00B311586E9A198FA797A99DB1B78C76DFCA926ED170789C2CC44494C2F7A (audio-device + camera-mf + screen-wgc). CrashDumps zoom/openroom count 0 before and after every run (nothing deleted).

**Phase 3 (CUA driver, renamed binaries, Auto mode).** All gates PASS: Desktop A sustained mf-hw screen sends at 1920x1080 encode_errors=0 (incl. Stop/Start restart), B mf-hw decode errors=0, NVIDIA single-hex dedupe (at most 1 rejection per selection, 198-320 ms to QSV), 0x8000FFFF total 0, falling-back 0, server Time went backwards 0, audio period_frames=480 throughout, every close full 3-part chain with exit 0; s5-opus20 sustained 103 s (frame_samples=960, encode_errors=0) with clean close. B-presenter proof via rejoin segment after presenter-policy rejection (stated deviation). 50-participant live proof (primary-run s6-load in WSL against native server, shipped 50-seat config): host + 49 load peers seated, video_writes_ok=124090 fail=0 over 42.9 s, mid-run 51st seat attempt refused HTTP 403 "join refused: room is full (cap 50)", server panicked/Time-went-backwards/ERROR counts all 0.

**Phase 4A (objective 1080p sharpness, CDP Chrome receiver).** Desktop A shared the primary display (sharpness target page, kiosk Chrome, desktop minimized) in default Auto mode; headless Chrome receiver joined the same room. Decoded videoWidth/videoHeight = 1920x1080; RTCStats inbound-rtp over a settled 5 s window: framesReceived +147 (29.4 fps), bytesReceived +2,520,578 (4.03 Mbps, matching the new 4 Mbps tier; desktop screen-send kbps_avg lines read 3721-4134 in the Phase-4A log and 4000 in the Phase-3 s2 log), framesDropped delta 0, packetsLost 0, pli/nack/fir 0, keyFramesDecoded growing. Canvas-extracted received_1080p.png vs source_target_1080p.png (same page, 1920x1080 viewport): alignment offset (0,0); PSNR full frame 33.5 dB (moving marker/cursor between the two instants accounts for most of it), text panel 47.3 dB, 1px-grid 55.6 dB, code panel 48.4 dB; SSIM full 0.993, text 0.9991, grid 1.0000, code 0.9994; Laplacian sharpness ratios 0.98-1.00 (edge retention at native resolution). Artifacts: phase4-objective/visual-proof/ (source_target_1080p.png, received_1080p.png, received_text_crop_1to1.png, receiver_stats.json, visual_metrics.json). Even the 10 px text line is legible in the 1:1 crop; 12 px and up is crisp.

**Phase 4B (objective clean voice).** Layer 1, production chain pieces (DC blocker -> AEC3 -> RNNoise -> limiter -> Opus 64 kbps encode/decode) on synthetic harmonic speech + 25 ms/-6 dB echo + stationary noise (phase4-objective/audio-proof/, probe source archived there): AEC ERLE 23.9 dB (sec 1) / 24.9 dB (echo-only gap); NS noise-gap attenuation -13.6 dB with speech level -0.4 dB; full-chain band preservation 150-300 Hz -0.8 dB, 300-1k -1.2 dB, 1k-3k -1.4 dB, 3k-7.5k -1.6 dB; decoded peak 0.159, NaN 0, clip(>=0.99) 0, encode_errors 0 at 64000 bps / 960 samples. Boundary, stated honestly: sample-exact waveform correlation through the chain is low (best-lag corr 0.44 full chain, 0.61 without AEC, 0.43 without NS) because AEC3/RNNoise are STFT-domain processors that rotate sample phase while preserving magnitude spectrum (bands above) - waveform SNR is therefore not used as a fidelity bar; before_noisy_echo.wav and after_openroom_dsp_opus.wav are saved for optional human spot-listening. Layer 2, live telemetry: audio send lines in s2/s5/Phase-4A desktop logs show capture_hz=48000, frame_samples=960, frame_ms=20.0, canceller=aec3, ns=rnnoise, encode_errors=0 sustained; the 64 kbps Opus configuration is the same EncodeConfig::default the desktop media path uses (probe METRIC opus_bitrate_bps=64000).

**Phase 5.** README updated (50 seats / 30 h / 1080p HW / clean voice, desktop build line). Final gates on this tree: scripts/gate.ps1 PASS 14/14 (1290/1290) at 5294628, sensitive-scan clean rc=0 (post-Commit-2 range scan), claims-check rc=0 both modes. origin repointed to https://github.com/datnguyentien2006/OpenRoom.git WITHOUT pushing (local config only). spikes/s6-load/Cargo.lock carries a hand-edited 2-line rename only; its pins were already stale pre-rename and the next s6 build regenerates it locally. Outer folder C:\Zoom-Rust -> C:\OpenRoom rename remains the user's post-exit handoff step (scripts derive the checkout root dynamically; docs/project-memory.md interim note). Verification boundary: sharpness and voice cleanliness above are objective pixel/signal measurements plus live telemetry; subjective confirmation in the user's physical room (their mic/speaker/headset acoustics) remains optionally available via the saved PNG/WAV artifacts or a quick live call.

## Wave 4 Turn 1 - 3-tier DataChannels (or-rt/or-rel/or-files) + live reactions (2026-12-16)

**Status: PASS with recorded deviations (code commit 69732f5, docs commit pending QA).** Wire protocol, limiter and overlay state machine in openroom-proto/openroom-client-core (no layering change); SFU relay with authenticated sender stamping, room-scoped fan-out, 2 MiB backpressure and needs_resync; the same 3 channels on both client legs (Pub and Sub); desktop picker with canvas-drawn vector icons, tile badges + overflow lane, gated ticker; web parity with BigInt FNV-1a64; reactions.spec.ts e2e. scripts/gate.ps1 PASS 14/14 (1323/1323 both modes) on the tree committed as 69732f5 (receipt docs/perf/gate-latest.txt records head 505f21d with a 30-path dirty tree equal to 69732f5's changed files); clippy -D warnings clean; layering 4/4; sensitive-scan clean.

**Binaries (69732f5).** openroomd.exe 10673152 B sha256 6254B34BFFA40D337AD593DAD2D4CBAFBF80DB5B1D08462F9EF1ECBDB02F3906; openroom-desktop.exe 22464512 B sha256 FD41093910DFE3BEFE6400CA344DB26AE1648B7C529A18F866C9213A6B46BD3F (audio-device + camera-mf + screen-wgc).

**Live verification (openroom-verify-1 style artifacts under .opencode/zr-cua-loop/wave4-turn1-verify-1/, default Auto mode, OPENROOM_HW_VIDEO unset).** DataChannels: server log records ChannelOpen for or-rt/or-rel/or-files on every Pub and Sub leg of all participants (DeskA af400f82..., DeskB d00775b3..., WebPeer 1837a88b...), and again after DeskB's rejoin (198ab28c...). 1080p regression concurrent with DC traffic: Desktop A screen sends 16:29-16:33 UTC sustained backend=mf-hw w=1920 h=1080 encode_errors=0 dropped=0 kbps 3589-4182; across all logs 0x8000FFFF=0, falling back=0, panicked=0, Time went backwards=0. Desktop B decoded A's screen at 1920x1080 continuously with errors=0 (36 report lines) - but backend=openh264, not mf-hw (OPENROOM_HW_DECODE was not set on B in this run; recorded deviation; the decode reports 0 errors / 0 dropped). Rate limit: the web peer's rapid burst produced 3 server "reaction rate limited, dropping" lines with the participant still seated and channels open (no disconnect). Reaction receive path: proven objectively by the browser e2e reactions.spec.ts 3/3 PASS (channels open on both legs; a heart crosses the room, is attributed to the sender, renders on the receiver tile, expires; a rapid burst is bounded by the server limiter) - desktop per-receiver reaction lines are debug-level and were not retained in the live logs (deviation). Close chains: DeskB and DeskB-rejoin show the full 3-part chain (window close requested -> server dropping on request -> iced application exited) with the server's drop lines; DeskA's log shows the orderly media stop (screen share stopped, audio send final line encode_errors=0) and the server's dropping on request, but its "iced application exited" line and process exit codes were not captured by the driver (deviation). 50-participant proof from the prior maintenance-era run stands separately (s6-load, 51st seat refused with cap 50). CrashDumps 0 before and after (nothing deleted); 0 lingering processes; ports 8080/8443/7000/18080 free Win+WSL.

**Deviations recorded, not hidden:** B software decode in this run; desktop reaction-received log lines not retained; DeskA close-chain tail and exit codes not captured; reaction storm/burst bounds are server-side limiter evidence rather than per-receiver counts. No git push was run.


## Wave 4 Turn 1.5 - Pub-only SCTP consolidation, 3-tier SFU backpressure, clean observability (2026-12-17)

**Status: PASS (code commits 2385529 + 4de8760 + 50e50b8 + bd68d56, docs commit pending QA).** DataChannels (or-rt/or-rel/or-files) now ride only the always-up publisher leg on every client: the desktop subscriber offers no application m-line (openroom-client-media session module docs; a_subscriber_offer_carries_no_data_channels), the desktop always opens a publisher (Publish::DataOnly via Sender::connect_data_only when there is nothing to send; a_data_only_offer_carries_only_the_application_section), web creates channels only on the publisher connection (`pubChannels` in web/src/media.ts) and its subscriber reports zero channels (`subChannelCount()` = 0, raised by any client-side wiring or server-opened channel), and the SFU registers SfuChannels only for Role::Pub, fans out via pub_leg only, and ignores a channel opened on a Sub leg (bounded DEBUG: once per kind for an ignored Sub open, once per session for data on an unregistered id or an unknown label, silent close; nothing stored). SFU backpressure is 3-tier: sfu_high_water (Realtime 128 KiB / Reliable 2 MiB / Files 512 KiB) with per-tier dc_rt/dc_rel/dc_files_dropped_backpressure counters in Stats; only a Reliable drop sets needs_resync. Desktop reaction send, receive (sender_id/kind/seq/active_count/placement) and ticker start/stop gained structured DEBUG logs. This supersedes Turn 1's both-legs routing (100 SCTP associations for 50 peers becomes 50, and roster rebuilds can no longer interrupt SCTP). scripts/gate.ps1 PASS 14/14 rc=0 (1330/1330 both modes) at bd68d56 (receipt docs/perf/gate-latest.txt: head bd68d565820069737ba4b8bf8d7f73795324ec3e, single dirty path = this ledger entry); clippy -D warnings clean; layering 4/4; sensitive-scan clean rc=0; claims-check rc=0.

**Tests.** openroom-media enforcement: pub_only_datachannels_and_sub_channels_unrouted (the requested sub-has-zero-SFU-channels check: the subscriber opens one locally and the SFU still registers, routes and fans out nothing for it), roster_change_sub_rebuild_preserves_pub_datachannels, unexpected_sub_channel_is_ignored_safely, fifty_peer_reaction_storm_rate_limited_over_pub_only (50 Pub seats x 10 sends: at least 150 admitted (the 50 x 3 burst), conservation received+dropped=500, dropped at least 350 minus the refill allowance; the exact 150/350 split is asserted only on the under-500 ms branch; refill admitted after 600 ms; the suite is serialized (one heavy socket test at a time) and every connect retries on a fresh session, dropping a stalled attempt from the SFU first, because the documented DTLS handshake flake starves under parallel load); sfu unit: sfu_high_water_thresholds_are_the_documented_tiers, fanout_targets_only_the_first_publisher_leg. Web reactions.spec.ts 3/3 PASS asserting Pub 3 open + Sub 0 on both pages.

**Binaries (2385529).** openroomd.exe 10674176 B sha256 9D6D25418DB2908D686B58E4BB13D00D351486B91EC7A6B65ECB3F0AA6252F06; openroom-desktop.exe 20380672 B sha256 8E00CC09225FF5FA7FD8A588CB1360C71D2E0776813BBB2D4418DE8FFFD89FBA (audio-device + camera-mf + screen-wgc), both --version git 23855294dea1856cc5831d1fa7537fe7c3db71b6. The live run below used these binaries; the later 4de8760, 50e50b8 and bd68d56 changes only debug-log bounding, the web E2E hook, test stability, comments and tests (no shipped media/UI behavior).

**Live verification (artifacts .opencode/zr-cua-loop/wave4-turn1_5-verify-1/, OPENROOM_HW_VIDEO unset, OPENROOM_HW_DECODE=1, RUST_LOG=info,openroom_client_media=debug,openroom_desktop=debug).** Pub-only proof: server log records 12 ChannelOpen (or-rt/or-rel/or-files on the Pub leg of Web, DeskA, DeskB and DeskB-rejoin) and 0 ChannelOpen on any Sub leg. Reactions: DeskA picker Heart sent (DEBUG reaction send kind=Heart), self-received and received by DeskB and Web with matching FNV sender_id and seq; Web picker Heart received by DeskA and DeskB (placement overflow, no picture tile); ticker stopped (idle) DEBUG on A and B exactly 2.5 s after start; a 6-instant burst gained 3 admissions and 3 server reaction rate limited drops with channels staying open. 1080p regression concurrent: DeskA screen sends backend=mf-hw w=1920 h=1080 kbps_avg 3593-4089 encode_errors=0 sustained 160 s with a reaction sent mid-share; DeskB decoded backend=mf-hw 1920x1080 errors=0 dropped=0; zero ChannelClose on any Pub leg across share start/stop and DeskB leave/rejoin. Close chains: full 3-part chain for A, B and B-rejoin, exit code 0 for DeskA in the main run (kernel watcher); the main run's two DeskB integers were lost to a PowerShell launcher defect and are recorded UNKNOWN there, and a supplement run in wave4-turn1_5-verify-1/exitcode-supplement/ (same binaries, kernel watchers on both desktops) captured exit code 0 for a DeskB-class WM_CLOSE and for DeskA, each with the full 3-part chain (supplement desktop-b.log:181 -> supplement-server.log:383/385 -> desktop-b.log:188; desktop-a.log:294 -> server:404/406 -> desktop-a.log:300). Across all canonical logs 0x8000FFFF=0, falling back=0, panicked=0, Time went backwards=0; CrashDumps 0 before and after, no lingering processes, ports free. Recorded deviations: the mid-share reaction went via Alt+3 because the picker was occluded while presenting; Web joined DataOnly (camera held by DeskA); the B-rejoin retained log carries one harness-induced ERROR line (audio-rt-report thread printing to a broken stderr pipe from the v2 launcher, meeting unaffected); DeskA's first join attempt preceded room creation and failed cleanly, Web created the room.

## Wave 4 Turn 2 - Shared vector canvas engine + interactive whiteboard, desktop + web + SFU (2026-12-17)

**Status: PASS with recorded deviations (code commit ad35df7, docs commit pending QA).** `openroom-proto::canvas`: scope-tagged little-endian codec for 0x01/0x20..0x2E (CanvasScope::Whiteboard now, ScreenAnnotation reserved), hard caps 512 stroke points / 500 B text / 64 delta points / 32 KiB snapshot chunk / 64 chunks / 10 pages, strict channel pairing, zero panics on malformed input. `openroom-client-core::canvas`: streaming sample filter + RDP with geometric backoff, 16:9 ContentRect, aspect-corrected object-eraser hit testing (rect edges only, arrowhead wings, text bbox), per-scope scene with per-author undo/redo, 5 s orphan live strokes and 700 ms lasers, snapshot assembler, PNG export through flate2 only (hand-written PNG chunks and a built-in bitmap font). SFU: authoritative per-room board (pages, 2000 objects/page, owner/allow flags, monotonic revision and z order), SFU-stamped authors, per-peer rate limits, stage arbiter against the screen gate, chunked late-joiner snapshots, 3-tier backpressure, wb_* counters. Desktop: iced canvas Stage + floating toolbar (7 tools, colors, widths, pages, allow-draw, Export PNG), IME-safe inline text input, two-layer caches, idle-gated ticker, and one overlay layer above the Stage in both fullscreen and windowed layouts (the Turn 1.5 picker occlusion). Web: canvas parity with byte-identical codec, snapshot replacement, __or.wb hooks and web/e2e/whiteboard.spec.ts. QA loop: 5 rounds, final ZR-QA-CODE PASS (0 defects) after 15 + 9 + 3 + 1 findings were fixed; the enforcement suite was stabilized (serialized on a tokio Mutex, 2-worker runtimes, retrying connects, polling assertions) because the documented DTLS handshake flake starved under parallel load.

**Tests.** proto 37 (24 canvas, adversarial included), core canvas 44, SFU whiteboard 13 unit + 4 integration, desktop 517 (the gate's WSL count), web whiteboard.spec.ts 7/7 + reactions.spec.ts 3/3, layering 4/4, workspace clippy -D warnings clean; scripts/gate.ps1 PASS 14/14 rc=0 (1433/1433 both modes) at ad35df7 on a clean tree (receipt docs/perf/gate-latest.txt); sensitive-scan clean rc=0; claims-check rc=0.

**Binaries (ad35df7).** openroomd.exe 10766336 B sha256 198948E85C3FDA3B0EC4D120D4703FD6479B8AB9F3704AF5873BB4E7ED8E261F; openroom-desktop.exe 20718592 B sha256 76DAA4BAD337FB6F0057F2337ABFD9BD6CD321A2A72E4DD15E2118A3D6D7C40A (audio-device + camera-mf + screen-wgc), both --version git ad35df71b488a12e6285137de413c59aa18716e9.

**Live verification (artifacts .opencode/zr-cua-loop/wave4-turn2-verify-1/, OPENROOM_HW_VIDEO unset, OPENROOM_HW_DECODE=1, client log info+openroom_client_media=debug+openroom_desktop=debug, server openroom_media=debug).** 15 Pub ChannelOpen (3 per seat x A, B, Web, B-rejoin and the A2 picker twin) and 0 Sub ChannelOpen, 0 ChannelClose; the board opened from A and B + Web switched to it; every tool drawn (Pen, Highlighter, Arrow, Rect, Text, Laser) and Web drew back, all with SFU-stamped authors; the idle ticker stopped 2.06 s after the last activity; Undo removed only A's latest object and the Eraser synchronized on A/B/Web; Page 2 was added and drawn, then switched back; the exported PNG (exported-wb-page1.png) was independently verified as 1920x1080 RGBA with 146738 non-white pixels; B WM_CLOSE exited 0 with the full chain and B-rejoin received the snapshot at revision 16 (matching A's 16); the 1080p primary share was sustained for 3115.8 s with mf-hw encode 1920x1080 encode_errors=0 (kbps 3579-4379 across all 310 samples, p50 4000) and mf-hw decode errors=0, audio lines canceller=aec3 ns=rnnoise encode_errors=0, and the reaction picker usable while presenting; A, A2, B and B-rejoin all exited with integer 0 (kernel watchers) and full 3-part chains; 0x8000FFFF=0, falling back=0, panicked=0, Time went backwards=0 across the canonical logs; CrashDumps 1 pre-existing dump and 0 new; 0 lingering processes; ports free (Win+WSL); binaries unchanged.

**Recorded deviations.** The laser broadcast has no log line of its own, so its relay is not log-proven (the evidence is the UI still a-32-laser.png plus the ticker lifecycle, D1); A's own window is capture-excluded, so the picker-while-presenting proof ran on a capturable twin A2 that entered the same fullscreen presenting path, with a Heart from it received by A and B-rejoin (D2); the server stop has no graceful path (source-verified), so the probe's terminate code is 0xFFFFFFFF (D3/D4); the server log names the snapshot mechanism "sending board snapshot" (D5); the A2 twin and two post-session server probes wrote their own log files and server-w4t2.log was untouched (D6); Sub-DataChannel counting is by ignored-open lines plus the CDP subCount (D7); the late-join comparison is revision-level (D8); the pre-run CrashDumps baseline was the 1 pre-existing openroomd.exe.24492.dmp from a cancelled attempt at 15:36:47 (exception 0xC0000005, execute at unmapped 0x7ff900000000, no module; preserved, never deleted, not reproduced in the verified run) (D9); no exit code is claimed for Chrome (D10).

## Wave 4 Turn 3 - Screen annotation: contract, SFU session, presenter Win32 overlay, web parity (2026-12-18)

**Status: PASS (QA code + audit 0 defects; gate PASS 24/24; live verification PASS with recorded deviations).** Implementation 8f053d3, gate follow-ups 83fc02c (HEAD). Zero wire rewrites: the Turn 2 canvas opcodes carry `CanvasScope::ScreenAnnotation { share_session }`, extended with `0x2C AnnotationControl`, `0x2D AnnotationStateBroadcast`, `ClearMode::ClearViewers = 3` and `ResyncDomain::ScreenAnnotation = 2`. `AnnotationRoomState` is coupled to the `ScreenGate`: monotonic non-zero `share_session` minted on the false->true transition (skip-zero, retry-idempotent), teardown on stop/leave/remove/ICE reap, default-off viewer drawing, stale-session and permission rejects with `ann_stale_session_dropped` / `ann_permission_denied` counters, per-domain resync buckets, `ClearViewers` preserving presenter objects, domain-2 late-joiner state+snapshot (also unicast on a re-opened `or-rel`, closing the re-publish race), and `canvas_laser_relayed` with a per-peer 2 s sampled DEBUG line (closes Turn 2 D1). Core adds `MonitorRect` (negative-origin physical<->norm, DPI), `AuthorTagState` (1500 ms), `clear_viewers` and one pure `overlay_objects(now)` projection. Desktop adds a two-HWND Win32 presenter overlay (`screen_overlay_win.rs`: `WS_EX_LAYERED` drawing surface + dedicated pill pinned above it, both requesting `WDA_EXCLUDEFROMCAPTURE`, scoped `RegisterHotKey(VK_ESCAPE)` while annotating with RAII unregister, native Unicode `EDIT` popup for IME text, tiny-skia -> premultiplied BGRA -> `UpdateLayeredWindow`, dirty-flag idle rendering, `// SAFETY:` on every unsafe, RAII GDI guards) plus a viewer `AnnotationProgram` fitted to the shared picture's own aspect. Web gets the byte-identical codec, an annotation canvas glued to the video content rect, permission-aware toolbar, 1.5 s author pills and `__or.ann` hooks.

**Verification.** QA loop 3 rounds each: `ZR-QA-CODE: PASS (0 defects)`, `ZR-QA-AUDIT: PASS (0 defects)`; the audit defects (png lock claim, web+desktop i18n literals, overlay doc wording, DWM comment) and the code defects (window-frame overlay geometry, additive snapshot ghosts, pill GDI alpha, `DibGuard` bitmap leak, GDI-test serialisation, per-domain resync buckets, letterbox release latch, revoke text-edit) were all fixed and re-reviewed. `scripts/gate.ps1 -Full`: PASS 24/24 rc=0 at 83fc02c on a clean tree (docs/perf/gate-latest.txt), test-anon/test-accounts 1483 passed each; workspace clippy -D warnings clean in WSL and MSVC; layering 4/4; desktop overlay 16/16 on Windows incl. the GR_GDIOBJECTS 10-cycle delta-0 leak test; web annotation.spec.ts 7/7 and whiteboard.spec.ts 7/7. Sensitive scan clean; claims-check rc=0.

**Live verification (artifacts .opencode/zr-cua-loop/wave4-turn3-verify-1/, RUN_NONCE W4T3-FRESH-20261218-085912, RUN_START_UTC 2026-12-18T08:59:12.440Z, native openroomd.exe, OPENROOM_HW_VIDEO unset, OPENROOM_HW_DECODE=1, logs info+openroom_client_media=debug+openroom_desktop=debug+openroom_media=debug).** 12 Pub ChannelOpen (3 per seat x A, B, Web, B-rejoin) and 0 Sub ChannelOpen; share_session=1 with allow_viewers_annotate=false first; overlay+pill created with WDA_EXCLUDEFROMCAPTURE OK starting in Mouse mode; all tools drawn incl. Text=RUN_NONCE and a laser sweep (server canvas_laser_relayed final count 45 with sampled DEBUG lines); Esc returned to Mouse mode; **Zero-Hall-of-Mirrors pixel audit independently reproduced: raw_video_frame_1080p.png 1920x1080 with 0 vivid red/magenta pixels in the drawn bbox vs web_vector_overlay.png 7666 vivid pixels at the matching normalized bbox and composited_view.png 18656** (all three SHA-256 verified; browser-profile cache files carry pre-run mtimes, every evidence artifact is fresh); Allow Viewers then Web's blue stroke synced to A's overlay and B; B WM_CLOSE exit 0 with the full chain, B-rejoin received state+snapshot automatically; Clear Viewers erased Web's object while A's strokes and RUN_NONCE text stayed; the share was sustained 3794 s with A mf-hw 1920x1080 encode_errors=0, B/B-rejoin mf-hw decode errors=0, canceller=aec3 ns=rnnoise encode_errors=0, 0 ChannelClose on Pub, 0 Sub DataChannels, 0 Time-went-backwards, 0 panicked, 0x8000FFFF=0, falling back=0, 0 ERROR lines; Stop Share destroyed the overlay+pill with active=false on B-rejoin and Web; kernel watchers recorded exit 0 for A, B and B-rejoin with full 3-part chains; CrashDumps unchanged (0 new), 0 lingering processes, ports free (Win+WSL), binaries unchanged.

**Recorded deviations.** Step 4 (default-off viewer commit) is client-gated in the web client, so no rejected commit reached the server (`ann_permission_denied=0`); the server-side permission matrix is proven by the 4/4 enforcement integration tests, not by that live step. The 1.5 s author pill and idle-ticker stop are only partially corroborated in the live captures. The pill is WDA-excluded from every capture route, so it was driven from state/log oracles rather than screenshots. Web ICE needed `--allow-loopback-in-peer-connection` (Chrome gathers no loopback candidates; the server's LAN checks were firewall-blocked) and the server was restarted once after a config fix. An accidental Clear All during a blind sweep forced rebuilding the board before the Clear Viewers proof, and a 2 px red edge in GDI captures is an environment artifact absent from the shared video.

**Binaries at 83fc02c.** openroomd.exe 10802688 B sha256 59A361B2FAA20FEA2AF48CC0DE50FA132D9229E81F85A392A9BDF6AAEC17595D; openroom-desktop.exe 20958208 B sha256 723305529A0122DDC66F56E154CBF078E957C671F6DB0F09C366AD1F206052CE [audio-device, camera-mf, screen-wgc]; both --version git 83fc02ccead4e42e472c0d3a0a490d640f36512c.

**No push.**

## Wave 4 Turn 4 - In-meeting file transfer: unicast or-files relay, credits, SHA-256, atomic saves (2026-12-19)

**Status: PASS (QA code + audit 0 defects; gate PASS 24/24; live verification PASS with recorded deviations).** Implementation c46bfe5; fixes 7b6f2d3 (pacer rate window), 3aaa06c (SFU polls every 16 datagrams), 6529f87 (poll accounting + DTLS burst test), 098c361 (8 MiB stacks for str0m-driving threads), a915c87 (test/comment only, HEAD). Wire `openroom-proto::files` on the reserved `0x40..=0x48` (`0x49..=0x4F` reserved) plus `ResyncDomain::Files = 3`: offers/withdraw/pull/ack/abort/complete on `or-rel`, 32 KiB chunks on `or-files`, 50 MiB / 120 B name / 96 B mime caps, 8-credit window, strict channel pairing and exact lengths. Core `openroom-client-core::files`: filename sanitizer (reserved devices, trailing dots, UTF-8 truncation preserving the extension), dangerous-extension detector, non-colliding save paths, credit/ack state machines with streaming SHA-256, 15 s stall bounds, offer catalog. SFU `openroom-media::files`: authoritative per-room catalog with monotonic file ids, 100/20 offer caps and a 5/10 s limiter, a transfer registry with anti-spoof `(sender, dest, transfer)` validation, strict unicast relay of chunks to the destination's `Pub` or-files leg, lossless backpressure abort to both legs, per-domain resync buckets, late-joiner offer replay, sender/receiver leave settlement, `ft_*` counters. Desktop: `zr-files` worker thread (streaming hash, chunk serving, `.part` + atomic rename, `PartGuard` cleanup), anti-HoL pacer (4 chunks per 20 ms window, 256 KiB buffered cap), chat file cards (danger badge, progress, cancel, saved, show-in-folder, withdraw), drag-drop, localized native picker. Web: byte-identical codec, pure-TS incremental SHA-256, cards, drop/input, `__or.files`, `files.spec.ts` 8/8.

**Verification.** QA loop: `ZR-QA-CODE: PASS`, `ZR-QA-AUDIT: PASS (0 defects)` after 3 rounds each, then focused re-reviews for the queue fix and stack fix (their final minors are a915c87, test/comment only, verified by the WSL DTLS run). `scripts/gate.ps1 -Full`: PASS 24/24 rc=0 at 098c361 on a clean tree (docs/perf/gate-latest.txt), test-anon/test-accounts 1587 passed each. Targeted: proto 62+10, core files 26, layering 4/4, client-media session 11, SFU files 10 / sfu 31+3 / whiteboard 17+4, enforcement file_transfer 4/4 + dtls burst 1, desktop WSL files 29 and MSVC 579/579 with clippy clean on both venues, web files 8/8 + whiteboard 7/7 + annotation 7/7 + reactions 3/3. Sensitive scan clean; claims-check rc=0.

**Live verification (artifacts .opencode/zr-cua-loop/wave4-turn4-verify-1/, RUN_NONCE W4T4-FRESH-20261219-015044, RUN_START_UTC 2026-12-19T01:50:44Z, native openroomd.exe, OPENROOM_HW_VIDEO unset, OPENROOM_HW_DECODE=1, per-desktop OPENROOM_DOWNLOAD_DIR).** 18 Pub datachannel opens (6 seats x or-rt/or-rel/or-files), 0 Sub ChannelOpen, 0 ChannelClose; A 1080p share mf-hw encode_errors=0, B mf-hw decode errors=0; the 8 MiB transfer completed A->B and A->Web and back to A with the exact byte length and SHA-256 F1965AEE...B66D94A (independently re-hashed from downloads-b), hello-note.txt SHA 804CFABC... and 0 leftover .part files; SFU ft_offers=4 ft_pulls=4 ft_chunks_relayed=769 ft_bytes_relayed=25165939 with dc_files_dropped_backpressure=0, ft_aborts_backpressure=0, ft_unauthorized_chunks_dropped=0, parse_errors=0, parse_error_disconnects=0 and 0 "Receive queue full" lines (the two prior runs had 273 and 141); dangerous badge only on .ps1; B WM_CLOSE exit 0 with the full chain; B-rejoin auto-synced the offer catalog; offer withdraw propagated; all four desktop runs exited 0 (int64 kernel watchers) with full close chains; aec3+rnnoise encode_errors=0; 0x8000FFFF=0, falling back=0, Time went backwards=0, panicked=0; CrashDumps unchanged (0 new), 0 lingering processes, ports free (Win+WSL), binary SHA-256 unchanged.

**Recorded deviations.** The live run verified the 098c361 binaries; a915c87 changes only a test name, a constant reference and a comment (no release code). Desktop A's window is not capturable (the parent OpenCode window composites above it), so A was drivable but not observable: checkpoints 02-05 were captured from the Web-presented surface and 01 late; A's mid-transfer cancel completed instead (2 strategies), A's withdraw and laser were not delivered by the CUA input (2 attempts each) and were substituted by Web's withdraw and Web's laser; only one reaction exchange overlapped a transfer window; the final stats show canvas_laser_relayed=0, so the driver's separate 0->3 laser reading is not corroborated by the retained snapshot. An earlier failed run crashed openroom-desktop with 0xC0000005 (execute at an unmapped address, symbolized to Pipeline::step -> Subscriber::pump -> JitterBuffer::push -> conceal::BoundaryConceal::render); its root cause is UNPROVEN, the dump (openroom-desktop.exe.5324.dmp) is preserved, and the 8 MiB thread stacks are a measured mitigation, not a claimed fix.

**Binaries at 098c361 (live-verified).** openroomd.exe 10905088 B sha256 4C0AD1F24BAA6E0A0A7AE5B3B8AACFB3BEA0FA3ED5907B0A008071FA55413F0A; openroom-desktop.exe 21285888 B sha256 6E57D64AD8F41162CCDA83CBB60541B97F69D770682DC5E1AFFFB1ED06CC52E6 [audio-device, camera-mf, screen-wgc]; both --version git 098c36151c6abb3d2cc87c4dc85ec92285200870.

**No push.**

## Wave 4 Turn 5 - Breakout Rooms: child-room isolation, meeting-tree 50-seat accounting, host controls, safe transition barrier (2026-12-19)

**Status: PASS (QA code PASS; audit findings closed; gate PASS 24/24; live verification PASS with recorded deviations).** Implementation 1919f75 (local only). Wire `openroom-proto::breakout`: the `0x50..=0x54` `or-rel` codec (`[ver=1, opcode]`, hard bounds 2..=10 rooms, 10..=108000 s, 120 s countdown, 64 B title, 300 B announcement, 30 s help cooldown, 30 s transition TTL, 300 ms jitter, strict channel pairing, never-panic decode) plus REST bodies, tree/snapshot/directive JSON and `TransitionGrant`; `ServerMsg` gains `BreakoutSnapshot` (sent right after `Joined`), `BreakoutTree`, `BreakoutMove`, `BreakoutAnnouncement`, `BreakoutHelp`. Domain `openroom-domain::breakout`: pure session rules - round-robin assignment keeping the host in Main, per-room clocks clamped to the parent deadline, help cooldown, open/closing phase machine, monotonic revision. App `openroom-app::breakout`: first-class child rooms each with their own `RoomId` (SFU media, `or-rt`/`or-rel`/`or-files`, whiteboard, annotation, file catalog and chat isolate by construction), meeting-tree seat accounting (Main + all breakouts + pending grants + reconnect reservations) capped at the plan's 50, single-use 30 s grants bound to (participant, source, target, session), reconnect affinity through remembered identities, the server clock that closes/returns/reaps with no host connection, and a persist filter keeping ephemeral children out of the room store. HTTP: `/api/rooms/{id}/breakout` + `/open /move /join /announce /help /extend /close`, WS fan-out and the SFU binary mirror. Clients: `openroom-client-core::breakout` (assignment engine + `TransitionBarrier`: drain the old room completely, 0..300 ms anti-herd jitter, then join; monotonic (session, revision) dedup; fallback to Main), the desktop breakout UI (dock control, host setup/active manager, member HUD, broadcast toast, transition overlay, EN+VI) and web parity (`web/src/breakout.ts`, host manager, HUD, `breakout.spec.ts`).

**Verification.** QA loop 5 rounds: final `ZR-QA-CODE: PASS`; the audit's findings (stale assignment doc, restart-orphan children, transition-token doc, test claim, files fact wording, assign doc) were closed, and the last two comment corrections landed after the gate (comment-only, no code). `scripts/gate.ps1 -Full`: PASS 24/24 rc=0 at 1919f75 on a clean tree (docs/perf/gate-latest.txt), test-anon/test-accounts 1637 passed each. Targeted: proto 72, domain 76, client-core 138, app 57, http 71 + smoke 19 (4 breakout integration tests: 50-seat tree cap round trip, parent-deadline clamp, cross-room isolation + host controls, reconnect affinity), media 55, client-media 494, desktop 574, openroomd 11; web breakout.spec.ts 13/13 (codec/barrier + 3-tab live isolation, broadcast, help, hop, Close All with 3 Pub / 0 Sub). Sensitive scan clean rc=0; claims-check rc=0.

**Binaries (1919f75).** openroomd.exe 11358208 B sha256 3326F3A36FE3A9102307C2F8184E2CD6020498818E093FC129B2086E2C7D47D8; openroom-desktop.exe 21700096 B sha256 154347B3E4D6AA6CC0504AC4A22A9D6DB175C7FDE2C30228F3208C214F089978 [audio-device, camera-mf, screen-wgc]; both `--version` git 1919f75647c7a8c66ce4be2524d11567b4a0ffab. The desktop exe was rebuilt after the gate (the native publisher e2e is opt-in); its embedded SHA is HEAD's.

**Live verification (artifacts .opencode/zr-cua-loop/wave4-turn5-verify-1/, 87 PNGs, 18 logs, exit receipts; OPENROOM_HW_VIDEO unset, OPENROOM_HW_DECODE=1).** Proved: Main->Breakout->Main barrier on DeskB, WebPeer and Host (transition-token join, Pub-only SCTP 3/3 re-established, 0 Sub DCs, 0 "Time went backwards"); host broadcast received in both rooms; Ask-for-Help delivered to the host; host hop into a breakout with DeskB staying isolated; countdown auto-return of all three peers to Main and child-room client reaping; post-return 1080p mf-hw encode ~4 Mbps encode_errors=0, mf-hw decode errors=0, Opus 48 kHz/20 ms aec3+rnnoise encode_errors=0, WDA_EXCLUDEFROMCAPTURE active, 0x8000FFFF=0, fallback=0; Desktops A and B exit 0 under kernel watchers with complete close chains; 0 new crash dumps; ports free (one 8080 TIME_WAIT); binary SHA-256 unchanged.

**Recorded deviations.** The setup UI offers only 3 rooms / Auto / 10 min / 30 s countdown, so the live session used those values rather than 2 manual rooms / 90 s / 5 s; the host hopped into Room 1 rather than Room 2; annotation was not exercised live (the presenter pill is WDA-excluded and the web viewer is view-only); tagged cross-room isolation chat/reaction messages were not sent live (isolation is proven by the Playwright 3-tab spec); session 1 was externally stopped during an operator hold, so it has no close/reap receipt.

**No push.**
