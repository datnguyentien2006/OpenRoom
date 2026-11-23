# Handoff — resume here after a restart

**Date:** 2026-11-22. **Tree:** `main`, everything in this handoff is committed
and pushed unless a line says otherwise. **Do not start M3.**

## Where the project is

Phase 1 is closed enough to prepare M3, and the LAN/phone work is *prepared but
not applied*. Two things are in flight, in this order:

1. **LAN preparation (done in the repo, not applied to the machine).**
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
   - **Not run:** the mutating paths need elevation and the network on the
     **Private** profile; the hotspot is currently **Public**, so
     `lan-setup.ps1` refuses by design. Nothing has been applied.

2. **Audio crackle (Part 2) — not started.** The ear results and the full plan
   are in [`perf/raw/`](perf/raw/) and the operator's brief. Time-box: 3 hours
   of measurement. Do not restart WSL during it.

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
3. Then Part 2 (audio crackle) per the brief.