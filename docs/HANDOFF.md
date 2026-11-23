# Handoff — resume here after a restart

**Date:** 2026-11-23. **Tree:** `main`, everything in this handoff is committed
and pushed unless a line says otherwise. **Do not start M3.**

## Where the project is

Phase 1 is closed enough to prepare M3, and the LAN/phone work is *applied on
this machine and its host-side gates all pass*; the phone itself has not been
tried. Four things are in flight, in this order:

1. **LAN preparation (done in the repo; applied on this machine 2026-11-23).**
   Option A of [`network/second-device.md`](network/second-device.md): WSL
   mirrored networking so a phone on the LAN can reach `zoomd`.
   - `scripts/lan-setup.ps1` — elevated, idempotent, `-WhatIf`. Backs up
     `.wslconfig`, adds `networkingMode=mirrored`, creates two narrow inbound
     rules (TCP 8443, UDP 7000) on **both** the Windows and Hyper-V firewalls
     (Private profile, LocalSubnet; `-AllowPlainHttp` adds TCP 8080), writes a
     git-ignored `zoomd.local.toml`.
   - `scripts/dev-cert.ps1` — re-issues the mkcert dev leaf with the LAN address
     in its SAN. No `-install`, no trust store.
   - `scripts/lan-verify.ps1` — non-elevated: `GET /api/mode` over HTTPS on the
     LAN address, checks the media port is bound, prints the advertised
     candidates.
   - `scripts/lan-revert.ps1` — elevated: removes exactly those rules and
     restores the `.wslconfig` backup.
   - `docs/network/lan-setup-howto.md` — the operator-facing runbook (read this
     first), including the phone side (Android Chrome flag, iOS `rootCA.pem`).
   - **Applied on this machine (observed 2026-11-23):** `lan-setup.ps1` was run
     (Wi-Fi on Private at `172.20.10.3/28`): `.wslconfig` carries
     `networkingMode=mirrored` and `hostAddressLoopback=true`, both firewall
     stores hold `ZoomRS-LAN-Tcp-8443` and `ZoomRS-LAN-Udp-7000`, and
     `zoomd.local.toml` advertises `172.20.10.3:7000`.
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

4. **M3 pre-flight — done, committed; M3 itself not started.** The send-path
   candidates' build-time cost is measured and recorded in
   [`desktop-rust-inventory.md`](desktop-rust-inventory.md) — openh264 and
   opus-pure need no system package, while the AEC candidate and the v4l2 camera
   adapter each need one. Waiting for the operator's explicit "go" before M3.

## What changed in this pass (LAN)

- `http.advertise` accepts one address **or a list** (`zoomd` / `zoom-media`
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

1. **Done — the operator's "LAN applied".** `lan-setup.ps1` (with
   `hostAddressLoopback`), `dev-cert.ps1`, `wsl --shutdown` and `lan-verify.ps1`
   have been run; the LAN trial is in progress.
2. **Done — the host-side trial protocol (2026-11-23).** Every gate under
   mirrored mode is green: `e2e plain` **30 passed, 6 skipped, 0 failed**;
   `-Audio -Repeat 3` **3 passed**; `-Drill -Repeat 3` **3 passed** (the drill
   flaky on plain loopback was 3/3 here); `-Tls` both halves **3 passed** each;
   `-Lan` **1 passed**; the native-client meeting **1 passed**;
   `audio-latency-real.ps1` **PASS** (drift +0.130 s, click 14.8 % FS).
   `clientload` **passed** but read **1.029 / 0.974** cores, above the 0.819
   baseline — recorded in `perf/raw/`, cause unattributed (installed Chrome moved
   157 -> 158 and the media path is now mirrored). Receipts: `perf/p1-gate.md` §8.
3. Operator: the **phone test** in `docs/phone-test-checklist.md` — the QR, the
   phone's route and permission prompts, and audio/video across. It is ready
   (both former blockers are cleared); it is the one step nothing automated covers.
4. Operator: the live-mic ear round in `docs/audio-listening-checklist.md` (the
   record-mode section, `ZR_RECORD=1`) — this is what settles the **UNPROVEN
   3.7×** claim above.
5. Then M3, on the operator's explicit "go" (Part B of `docs/m3-plan.md`).