# Status ledger — closure task before M3 and the LAN setup

Reconstructed from the repo, `docs/` and `git log` on 2026-11-22. Status is
**done** only when a path in this tree proves it; anything I could not prove is
**not done** (or **UNVERIFIED** when it ran but left no receipt). The "commit"
column is the commit that carries the evidence, or `step 1` for this pass.

| # | Item | Status | Evidence | Commit |
|---|---|---|---|---|
| 0 | `zr-ear/` ignored, never committed; scan rejects `*.wav`/`*.raw` and the path | done | `.gitignore`; `scripts/sensitive-scan.ps1`; `git rev-list --all -- zr-ear` = 0 | 5003157 |
| 1a-i | TLS gate for the anonymous flow (`-Tls -Repeat 3`), current tree | done | both halves on `6310cc4`: accounts `-Tls -Repeat 3` **3 passed** (Secure+HttpOnly cookie stored, `/api/me` 200, wss roster 1) and anonymous `-Tls -AuthMode anonymous -Spec tls.spec.ts -Repeat 3` **3 passed** (secure context, `getUserMedia`, wss roster, no cookie); `scripts/e2e.ps1` gained `-AuthMode` because one server is one mode | step 7 |
| 1a-ii | `-Audio -Repeat 3`, current tree | done | `gate.ps1 -Full` on `571e98e`: e2e-audio **3 passed** (receipt `docs/perf/gate-latest.txt`) | step 8 |
| 1a-iii | `-Drill -Repeat 3`, current tree | done | `gate.ps1 -Full` on `571e98e`: e2e-drill **3 passed** | step 8 |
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
| 1e-i | Rate-limiter pruning with the 100,000-address test | done | `crates/zoom-http/src/ratelimit.rs` `a_hundred_thousand_addresses_leave_a_table_that_is_bounded_and_expires` | historic |
| 1e-ii | Capacity defaults: ~20, unlimited; large plan 100/30 h; both auth modes | done | `crates/zoomd/src/main.rs` asserts 20/0 and 100/108000; the gate runs both modes | historic |
| 1f-i | 30-minute churn run | done | `docs/perf/s6-load.md` §4.2; `docs/perf/raw/churn-30min-2026-11-22T09-51-11.json` (+`.jsonl`, `.load`) — 1326 sessions created and closed, stale routes 0, fds/threads restored | step 6 |
| 1f-ii | 1-room vs 2-rooms RSS | done | `docs/perf/s6-load.md` §4.2; `docs/perf/raw/rss-1room-2026-11-22T10-21-14.json` and `rss-2room-2026-11-22T10-31-18.json` - 213 MB vs 397 MB for 2× the streams | step 6 |
| 1g-i | Chat / raise-hand / reactions: status only | done (status) | not implemented; rendered disabled with the "not wired yet" badge in `web/src/screens/room.ts` | historic |
| 1h-i | `docs/m3-plan.md` exists (refresh in step 7a) | done | `docs/m3-plan.md` | historic |
| 1h-ii | `docs/m4-plan.md` exists | done | `docs/m4-plan.md` | historic |
| 1h-iii | `docs/project-memory.md` is canonical; what was merged | done | repo copy is a 7-line strict superset of the Downloads original (`zoom-proto`, the desktop-client bullet, S7/ADR-0021, Next-Step 4); 0 lines missing, nothing merged | step 1 |
| 1h-iv | `.github/workflows/windows.yml` is `workflow_dispatch`-only | done | `.github/workflows/windows.yml` — the `push`/`pull_request` triggers were removed | step 1 |
| 1h-v | `.github/workflows/windows.yml` is **not pushed** | not met | tracked at 10011de and present on `origin/main`; cannot be un-pushed without a history rewrite, which the standing rules forbid | 10011de |
| 1i-i | `docs/desktop-acceptance.md` | done | path exists | historic |
| 1i-ii | `docs/desktop-manual-checklist.md` | done | path exists | historic |
| 1i-iii | `docs/phone-test-checklist.md` | done | path exists | historic |
| 1i-iv | `docs/network/second-device.md` | done | path exists | historic |
| 1j | e2e `moderation.spec.ts` co-host race (was unlisted in every report) | done | 7/20 on d70e8b9, 9/20 on the pre-fix HEAD, 20/20 after; WS regression in `crates/zoom-http/tests/smoke.rs` (fails on the old fan-out); five plain runs green | step 3 |

**Counts: 35 rows — 32 done, 1 not done, 0 UNVERIFIED, 1 not met, 1 done (status).**
(Re-verified 2026-11-23: rows `1c-i`/`1c-ii`/`1c-iv`/`1c-v` moved to **done** on
the evidence of `3edae3b`, which shipped the share warnings, the mask/reveal
control, the passcode generator and the clipboard fallback.)

Open P0/P1: none. The single not-done row is `1c-vi` (a phase-1 anonymous-flow
manual checklist), **P2**; the `windows.yml` "not pushed" clause is a P2 history
fact, not an open defect: the workflow is dispatch-only, so it cannot run on its
own.

## LAN round (2026-11-23) — automated gates accepted, manual phone test not run

The LAN trial's host-side protocol passed under mirrored networking and is
**accepted at `0589362`** (`perf/p1-gate.md` §8): `e2e plain` 30 passed / 6
skipped, `-Audio`/`-Drill` 3 passed each, `-Tls` both halves 3 passed each,
`-Lan` 1 passed, native-interop 1 passed, `audio-latency` PASS (drift +0.130 s).
`clientload` passed but read above the recorded baseline (cause unattributed).
The operator then **reverted** the setup (`lan-revert.ps1` + `wsl --shutdown`;
`.wslconfig` back to no `networkingMode`, WSL on NAT). The **manual phone test was
not run on hardware** (`phone-test-checklist.md`). The revert left two
desktop-side items: the standard firewall store's `ZoomRS LAN TCP 8443` and
`ZoomRS LAN UDP 7000` rules (the Hyper-V store was already clear) and the
dev leaf `%LOCALAPPDATA%\mkcert\zoomrs\dev.pem`, which still carries `172.20.10.3`
in its SAN (pre-LAN backup present). The operator **deleted both firewall rules on
2026-11-24**; re-checked read-only here, `Get-NetFirewallRule -Name 'ZoomRS-LAN-*'`
returns nothing, so only the dev-leaf SAN remains.
The clean-room result is REVIEW, not PASS: the second phrase-level overlap is
`crates/zoom-desktop/src/i18n.rs` "Start or join a meeting" (also in the APK and
already in `web/src/catalog.en.ts`). It is generic UI vocabulary, not copied
prose — recorded as P2.

## M3 send path, AEC and the venue (2026-11-24) — the operator's follow-up list

Reconstructed from the tree, `docs/` and `git log` on 2026-11-24. Same rule as
above: **done** only when a path in this tree proves it. The three device rows are
recorded at the priority the operator set (**P1**); each is a prerequisite of
**Step 4** (video simulcast q/h, keyframe on PLI, the encode-cost governor), which
is **not started** (`docs/HANDOFF.md` line 205).

| # | Item | Status | Evidence | Commit / priority |
|---|---|---|---|---|
| F1 | The e2e venue regression: cause, and the commit that fixed it | done | `ddc195a` added a pre-flight to `scripts/e2e.ps1` that threw whenever `ip route get <wsl eth0>` answered `local … dev lo`, on the theory a host browser could not reach the SFU. Under **NAT** (the shipped default) that address is WSL's own, so the route is `local` there too, yet a browser on this host still reaches it over the vEthernet pair — the check rejected a working venue and every browser spec failed for the wrong layer. `d9b5420` reads `wslinfo --networking-mode` first and asserts only under `mirrored` (skips if the tool is absent, prints the mode either way) | d9b5420 (cause: ddc195a) |
| F2 | The AEC delay taken from the **device** layer plus an estimator — not a hard-coded `mouth_to_ear_ms` | partial | **Estimator half done:** `crates/zoom-client-media/src/aec.rs` `DelayEstimator` (bounded, decimated cross-correlation of far end against capture, EMA-smoothed so the peak *tracks* a delay change; tests `the_estimator_finds_a_known_delay`, `the_estimator_tracks_a_delay_jump`, and a silent far end). The trait doc (`aec.rs` 57–65) and the estimator doc (287–298) explicitly reject `mouth_to_ear_ms`; `6a96a45` *removed* the ADR's `mouth_to_ear_ms`→`Nlms::new` feed. **Not done:** the estimator is wired into nothing but its own unit tests; no code reads a device-reported delay (the doc's "cpal stream timestamp / ALSA delay query" claim, `aec.rs` 308–312, has no implementation), and the far-end `push_reference` is called only in `send.rs`'s tests — the app (`crates/zoom-desktop/src/media.rs`) holds `NoCanceller` (delay 0) | 6a96a45 — **P1, Step 4** |
| F3 | The **HELD-OUT** AEC robustness set, per-case ERLE/preservation, and the failures | done | Receipt `docs/perf/raw/m3-aec-heldout-2026-11-23.txt`; generator `crates/zoom-client-media/examples/aec_heldout.rs` (`cargo run --release -p zoom-client-media --example aec_heldout`). Bar **ERLE ≥ 20 dB AND preservation ≥ 20 dB**; the frozen `Nlms` passes only 3 of 16 cases and **FAILS every perturbation** — full per-case table below | 6eacc4d |
| F4 | `Nlms` worded as *opt-in, experimental*; the default stays `NoCanceller` | done | `docs/adr/0030-m3-codecs-and-send-path-budget.md` §"Decision — echo cancellation" (experimental library candidate; the shipped client wires `NoCanceller`, exposes no switch); `crates/zoom-client-media/src/aec.rs` 9–12; the app's default `Box::new(NoCanceller)` at `crates/zoom-desktop/src/media.rs:456`; test `the_default_canceller_is_the_headset_only_one` (`send.rs`); `Nlms` is constructed only in `examples/` and tests | 97f4d23 |
| F5 | `rust-toolchain.toml` present, pinning the toolchain, with the rustfmt change that turned `fmt` red | done | `rust-toolchain.toml` — `channel = "1.100.0"`, `components = ["rustfmt", "clippy"]`. Its header records the cause: `gate fmt` went red on `main` when this host's WSL `stable` moved **1.99.1 (rustfmt 1.10.0) → 1.100.0 (rustfmt 1.11.0)**, whose edition-2024 style reordered imports and re-wrapped the camera supervisor; `f8af30c` re-formatted the tree | 209389f |
| F6 | Which Opus encoder: crate, version, licence, maturity, and the independent check | done (the "SNR" half is **not** in the tree) | `opus-pure` **0.2.3**, licence **BSD-3-Clause**, pure Rust — no C, no `build.rs`, no FFI, **empty `[dependencies]`** (`docs/desktop-rust-inventory.md` lines 95, 109; `docs/adr/0025-opus-in-rust-not-libopus.md`; ADR-0030 §"Decision — audio encode"). Maturity: complete SILK/CELT/hybrid codec at every rate/frame size, pre-1.0, and its own measurement puts **decode at 0.84–1.02× libopus** (slower). Independent check: RFC 8251 vectors decode **12/12** (`docs/perf/raw/opus-conformance-2026-11-23.txt`) **and** a real Chrome (libopus) decodes the native stream in `web/e2e/native-publish.spec.ts` (the `-Native` gate) — `getStats` decoded samples/energy growing, plus Web Audio on the received PCM for the **440 Hz** tone, its level and gaps. Note: **no SNR is measured anywhere** in the repo; the frequency check is the 440 Hz tone | 3549958 (conformance) / d729a08 (decoder) |
| F7 | (i) Camera-off releases the device | partial — **P1** | Implemented and fault-injection-tested at the **library** level: `crates/zoom-client-media/src/camera_supervisor.rs` `set_enabled` + `CameraState::Off` drop the capture object (fd/handle closed), test `camera_off_releases_the_device_and_on_opens_a_fresh_one`. **Not wired to the app:** nothing outside the module constructs `CameraSupervisor` (`grep -rn CameraSupervisor crates` hits only `camera_supervisor.rs`), so the running meeting does not use it yet | 8b526df — **Step 4** |
| F8 | (ii) The capture thread's watchdog, with bounded shutdown | partial — **P1** | Library level: `CameraSupervisor::shutdown` / `shutdown_timeout` bound the wait (a stuck pull becomes `Shutdown::TimedOut`, never a frozen caller), test `a_hung_pull_does_not_block_shutdown_past_the_timeout`. The module's own limit is stated (a `frame()` that never returns cannot be force-closed; the async `ReadSample` fix is Step 4). **Not wired to the app** (same as F7) | 8b526df — **Step 4** |
| F9 | (iii) The `Running → Lost → Retrying → Running` capture supervisor with fault injection | partial — **P1** | Library level: the state machine with bounded backoff, tests `an_error_once_is_recovered_from` (fail once), `an_error_that_never_clears_backs_off_without_spinning` (fail always, bounded retries), `a_flapping_device_is_reported_and_recovers`, `an_open_that_keeps_failing_retries_and_reports_it`. **Not wired to the app** (same as F7) | 8b526df — **Step 4** |

**Counts: 9 rows — 5 done, 4 partial (every partial is P1), 0 not done.**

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
why the canceller ships **opt-in, experimental** with `NoCanceller` as the default
(F4).

### What the follow-up changed

- **F1** restores the pre-LAN e2e behaviour: the pre-flight is a *mirrored-mode*
  assertion, not a NAT fault test. (The LAN setup itself was reverted by the
  operator; `scripts/e2e.ps1` was mid-gate and was not touched by this pass.)
- **F2** is the one row that turns on a wrong **claim**: `docs/HANDOFF.md` (lines
  203–204) and ADR-0030 say the canceller "is aligned to the device play-to-capture
  delay"; in the tree that alignment exists only in `aec.rs`'s `DelayEstimator`
  and its tests. The device-report half and the send-path wiring are **Step 4**.
- **F6**: the operator's wording says the independent check reports "SNR and the
  tone frequency". The receipt measures the **tone frequency (440 Hz)** and level,
  and `getStats` sample/energy growth — there is no SNR number anywhere in the
  repo, so that half of the claim is not backed and is recorded as such, not
  silently accepted.

## The native consent round-trip (2026-11-24) — the item-2 spec

The last round's gap was a test, not a feature: *no automated test drove the
**client's socket** against a real `zoomd` and a host mute* (`docs/m3-plan.md`,
Step 3). It is now closed. `web/e2e/native-publish.spec.ts` (the `-Native` gate)
gains two cases, and the desktop client gains a measurement-only mic driver
(`ZR_MIC_CONTROL`, `crates/zoom-desktop/src/media.rs`) that emits the same
`ClientMsg::MediaState` the dock's control does — the product reads no file.

| # | Item | Status | Evidence | Commit / priority |
|---|---|---|---|---|
| C1 | The native consent round-trip: allow mode (only the guest's own unmute restores his voice) and strict mode (the host's release leaves him muted until he unmutes himself), driven on the client's socket against a real `zoomd` | done | `web/e2e/native-publish.spec.ts` — `.scripts\e2e.ps1 -Native` in NAT mode: **3 passed / 1 env-gated skip / 0 venue-missing** (allow + strict green); negative controls shown — with `MediaState` disabled the allow case fails on the roster, and with the old "release clears both flags" the strict case fails on the mic flag | this pass |

## The Step 0 clean state and the remaining follow-up rows (2026-11-24)

The earlier `STEP 0` asked for one table confirming the LAN revert (read-only, an
elevated command instead of a change). Re-measured on this tree. **One row is
still not clean** — the dev leaf's SAN, **P2** and the operator's, neither a repo
change nor a blocker for M3. The firewall row and the sudoers file were both
cleared by the operator on 2026-11-24.

| Check | Result | Evidence |
|---|---|---|
| `.wslconfig` equals the timestamped backup, no `networkingMode=mirrored` | **clean** | SHA256 `3C097B67A46CAC203D1733167A62D8514A541A007853965BAB072142A931D9AC` is identical for `.wslconfig`, `.wslconfig.zoomrs-bak-20261123-103658` and `.wslconfig.bak-nat`; the file is `[wsl2] memory=10GB` + `[experimental] autoMemoryReclaim=gradual`, no `networkingMode` line |
| WSL networking mode is NAT | **clean** | `wslinfo --networking-mode` → `nat`; `hostname -I` → `172.19.217.76` |
| No firewall rule with the LAN-rule prefix | **clean** | Closed by the operator on 2026-11-24 (they deleted both `ZoomRS-LAN-Tcp-8443` and `ZoomRS-LAN-Udp-7000`); re-checked read-only here: `Get-NetFirewallRule -Name 'ZoomRS-LAN-*'` returns nothing |
| Nothing on 8080/8443/7000; no `zoomd`/`pub.js`/`parec`/`zoom-desktop` | **clean** | `Get-NetTCPConnection -LocalPort 8080,8443,7000 -State Listen` → none; `pgrep -af 'zoom[d]\|pub\.js\|parec\|zoom-desktop'` → none |
| `git status` clean; `origin/main` in sync | **clean tree; 8 ahead** | `git status --porcelain` empty; `HEAD=e0c5ca8`, `origin/main=f61c820`, ahead 8 / behind 0 — these commits are pushed in item 5 |
| No LAN IP, `lan.toml`, key or certificate tracked | **clean** | `git ls-files` matches for `lan.toml\|*.key\|*.pem\|dev.pem` → none |
| Dev leaf in `%LOCALAPPDATA%\mkcert\zoomrs` still carries the LAN SAN? | **still carries it** | `dev.pem` SAN = `localhost, 127.0.0.1, ::1, **172.20.10.3**, 172.19.217.76`; pre-LAN backup `dev.pem.zoomrs-bak-20261123-103638` / `dev-key.pem...103638` present. Restoring it is the operator's call (the standing rule forbids touching the trust store here) — **P2** |
| `Get-NetConnectionProfile` (Wi-Fi) | reported | `Caubengocnghech_5G`, `Wi-Fi`, `Public`, `Internet` (read-only; the operator sets it back) |
| No sudoers file of ours | **clean** | Closed by the operator on 2026-11-24: `ls /etc/sudoers.d/zoomrs-apt` → *No such file or directory* (their `ear test done` receipt). It had been re-created during the AEC3/SpeexDSP experiment, the package ADR-0030 records as **not taken**; `docs/system-changes.md` row 8 now carries the deletion. |

| # | Item | Status | Evidence | Commit / priority |
|---|---|---|---|---|
| G1 | The Step 0 clean-state table | done (1 open operator row, above) | this section | this pass |
| G2 | `unsafe` inventory | done | `docs/rust-inventory.md` §4 — **44 occurrences / 4 files** (camera_mf 27, camera_v4l 9, device 4, record 4), each shape with its stated invariant; re-counted, matches | historic |
| G3 | `v4l2` `compile_error!` on unmeasured architectures | done | `crates/zoom-client-media/src/lib.rs` 88–102 — the module is `cfg(target_os="linux", target_arch="x86_64")`; any other arch or a non-Linux target with `feature="camera-v4l"` is a `compile_error!` naming the header to measure | 209389f |
| G4 | `windows.yml` wording (no MSVC claim) | done | `.github/workflows/windows.yml` header: prepared, `workflow_dispatch`-only, **no MSVC build has ever run** | 31c2285 |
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
| Step 0 | the operator's closure | `/etc/sudoers.d/zoomrs-apt` deleted (`ls` → *No such file or directory*) |

### This round's items

| # | Item | Status | Evidence | Commit |
|---|---|---|---|---|
| L1a | The ear round recorded; `docs/status-ledger.md` and `docs/system-changes.md` close the sudoers P1 row | done | this section; the Step 0 table row "No sudoers file of ours" is now **clean**; `docs/system-changes.md` row 8 | this pass |
| L1b | `tap.drops.txt` written on a clean/SIGINT shutdown, and the 63/33 MB sizes explained | done | `crates/zoom-client-media/src/record.rs` arms a self-pipe SIGINT/SIGTERM handler (one async-signal-safe `write`; a waiter thread runs the ordinary `finish` and exits 130); test `crates/zoom-client-media/tests/record_sigint.rs` raises SIGINT in a child process and requires the file to exist. Sizes: the receive taps are 48 kHz **stereo**, `tap.send` is **mono** and fills only while the microphone is open — `docs/audio-listening-checklist.md` §3f | this pass |
| L1c | `zoom-desktop` embeds its git SHA; `-Full` and `-Native` verify **both** release binaries | done | `crates/zoom-desktop/build.rs` (`ZR_GIT_SHA`), `--version`/`-V` in `crates/zoom-desktop/src/main.rs`, `scripts/binary-sha.sh` checks `zoomd` **and** `zoom-desktop`, and `scripts/e2e.ps1 -Native` runs it before spawning anything | this pass |
| L1d | The `-Tls -Repeat 3` count audit | done | `scripts/e2e.ps1` prints a `repeat:` line — (distinct specs) × N against the report's `tests[]` entries, `OK`/`MISMATCH` — plus a `tests:` line with per-repeat counts; `scripts/gate.ps1` keeps both lines in the receipt | this pass |
| L2 | The send-path hop table, the optimization, the floor, the device-delay API | done | `docs/perf/send-latency.md`; receipts `docs/perf/raw/send-latency-before-2026-11-24T06-43-42-381Z.txt` and `...-after-...06-45-29-570Z.txt`; the shipped capture period is 10 ms (`crates/zoom-client-media/src/device.rs`). The earlier "≈430–630 ms WSLg RDP floor" is **withdrawn**: it was `600…800 − 170`, arithmetic on the ear estimate. A later `500–700 ms` figure is **also withdrawn** — it was subtraction from the ear estimate, not a measurement. The Windows mic → WSLg RDP input and the Chrome → Windows speaker legs are **UNMEASURED** | this pass |
| L2b | The SFU audio pacing and Chrome's adaptive jitter buffer — the two reported-but-untuned hops | done | `e242d9a` (same-poll-pass forwarding + a 3-packet audio reorder window) and `ba5e849` (5 ms send cadence); `b1a5a33` reports the capture delay as p50/p95 and drops the unfounded `PULSE_LATENCY_MSEC` default. Receipts `docs/perf/raw/send-latency-after-l2b-2026-11-24T12-08-22-470Z.txt`, `...-legacy-...12-14-45-175Z.txt`, `...-playout30-...12-19-11-132Z.txt`, `...-after-l2b-final-...12-43-13-417Z.txt`. Residence p50 **27.8 ms → 0.035 ms**, Chrome playout **90.3 → 37.8–50.6 ms**, `rtp_dropped` **5 → 0**, `capture_overrun` 0, sum of hops **≈171 → ≈99 ms** | e242d9a / ba5e849 / b1a5a33 |
| L2c | The 2f42cc7 ear re-test + control recorded; the gate feature fix; the PulseAudio capture audit; the audio-first loop; the 10 ms Opus benchmark | done | **Closed at `ca05150` (the receipts commit).** The operator accepted L2c there and **skipped the standalone 2-minute ear check on `ca05150`**, combining it with the combined post-F2/F7/F8/F9 check. **Operator's ear on `2f42cc7` (NAT, headphones):** first syllable clean = y, crackle = n, delay only slightly faster (~0.5–0.7 s); a same-machine **Chrome-to-Chrome** control (tab 1 → `zoomd` → tab 2, no WSLg mic) was **~200–300 ms**, isolating the extra ~300–400 ms to the WSLg/RDP capture leg. **Gate:** `4e3d0e1` builds release `zoom-desktop` with `--features audio-device` and `binary-sha.sh` fails a stripped build (`--version` prints `[audio: audio-device]`). **PulseAudio audit:** `pactl` grants the `RDPSource` a constant 10 ms `Source Latency` to cpal's ALSA→Pulse shim and to `parec` alike; the shim adds ~0.19 ms; `libpulse-dev` is absent (no `sudo`). **Loop:** `844d05f` drains the mic before the video decode and polls every 2 ms while publishing. **10 ms framing:** `a4cd206` makes it a `ZR_OPUS_FRAME_MS` opt-in; measured, it halves frame age but Chrome buffers 153/248 ms across two runs, so **20 ms stays the default**. `docs/perf/send-latency.md` now carries the L2c table's missing *sum of measured hops* row (≈99 / ≈113 / ≈202·≈324) and the run-to-run `dev_delay` band (p50 29–58 ms, p95 87–111 ms). Receipts `send-latency-after-L2c-{20ms,10ms,10ms-run2}-2026-11-24T14-*.txt` | 4e3d0e1 / a4cd206 / 844d05f / ca05150 |

**Counts: 7 rows — 7 done, 0 not done.** L2b and L2c are closed above. F2, F7,
F8 and F9 remain **P1 prerequisites of Step 4** (unchanged this round) and are not
wired here.

**The acceptance consequence.** The "below 200 ms" target is not reachable by any
change to this repository on this host. Our instrumented share is **≈99 ms**
(99–108 across the four after-L2b runs); the Windows microphone → WSLg RDP input
transport and the Chrome → Windows speaker output cannot be timestamped from
inside WSL, so both are **UNMEASURED** rather than attributed. Step 4 is not
blocked on a code defect here; the ear re-test is the acceptance on top of the
measured sum. The one in-repo framing lever (10 ms Opus) was measured in L2c and
**rejected for the default** — it makes Chrome buffer 150–250 ms (see L2c below).

