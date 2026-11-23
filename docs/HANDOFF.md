# Handoff — resume here after a restart

**Date:** 2026-11-23. **Tree:** `main`, everything in this handoff is committed
and pushed unless a line says otherwise. **Do not start M3.**

## Where the project is

Phase 1 is closed enough to prepare M3, and the LAN/phone work is *applied on
this machine but not yet trialled*. Four things are in flight, in this order:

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
     `networkingMode=mirrored`, both firewall stores hold `ZoomRS-LAN-Tcp-8443`
     and `ZoomRS-LAN-Udp-7000`, and `zoomd.local.toml` advertises
     `172.20.10.3:7000`. The trial protocol below has **not** been run.
   - **Gap found running the gates (2026-11-23):** mirrored mode alone is not
     enough for a browser **on this machine**. Without `hostAddressLoopback=true`
     (under `[experimental]`) WSL treats the host's own LAN address as local
     (`ip route get <lan>` -> `local ... dev lo`), so the SFU's media replies
     never leave WSL: `datagrams_in` stays 0, ICE stalls in `checking`, and every
     media spec times out a minute later pointing at the wrong layer. The key is
     added to `lan-setup.ps1` and `e2e.ps1` now fails fast naming it, so
     **re-run `lan-setup.ps1` (elevated) + `wsl --shutdown`** before the trial.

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

1. Operator: switch the Wi-Fi to Private, run `lan-setup.ps1`, `dev-cert.ps1`,
   `wsl --shutdown`, `lan-verify.ps1`; send **"LAN applied"**.
2. Then run the trial protocol: gates under mirrored mode (`e2e plain`,
   `-Audio -Repeat 3`, `-Drill -Repeat 3`, `-Tls`, `-Lan`, the self-skipped
   specs, one native-client meeting), then `docs/phone-test-checklist.md`.
3. Operator: the live-mic ear round in `docs/audio-listening-checklist.md` (the
   record-mode section, `ZR_RECORD=1`) — this is what settles the **UNPROVEN
   3.7×** claim above.
4. Then M3, on the operator's explicit "go" (Part B of `docs/m3-plan.md`).