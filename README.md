# OpenRoom

A clean-room Rust rebuild of the architecture behind the Zoom Android client —
a working **meeting server** with a real media plane, and the **browser UI** that
uses it. It is not Zoom: it speaks its own protocol, keeps its own data, and
never contacts Zoom's servers.

The product's display name, binary names and package identifiers are defined in
one place, [`IDENTITY.toml`](IDENTITY.toml) — the web build reads it, so the
name in the UI and the name in the packaging cannot drift.

The study this rebuild is based on was done with Craft Anything in deep mode; its
evidence ledger is kept in `zoom.cany/` and written up in
[`docs/craft-anything-report.md`](docs/craft-anything-report.md). How each crate
and screen maps back to that evidence is in
[`docs/architecture.md`](docs/architecture.md); the screen structure is in
[`docs/ui/apk-ui-study.md`](docs/ui/apk-ui-study.md).

## What it does today

- **Accounts** — register / sign in / sign out, Argon2 password hashes, a
  server-side session behind a `Secure; HttpOnly` cookie.
- **Rooms** — create with an optional passcode, join by id, host and guest
  roles, plan limits (participant cap, live-room cap).
- **Live meeting** — camera and microphone, **simulcast H.264 + Opus** forwarded
  by the SFU, per-receiver layer choice with rid-scoped keyframe requests, a
  roster with mute/camera state, gallery and speaker layouts.
- **50 participants** — the shipped default plan admits 50 seats per room (a 100-seat add-on plan is included in the example config); the 51st seat is refused cleanly with the room unaffected.
- **1080p screen share** — hardware H.264 (Media Foundation / Intel QSV) at 1920x1080 with a 4 Mbps tier for crisp text/UI; the software fallback stays at the proven 720p ceiling.
- **Clean voice** — AEC3 echo cancellation running at 48 kHz, RNNoise noise suppression (gain-domain blend), an always-on DC blocker and soft limiter, and Opus at 64 kbps / 20 ms frames.
- **A real pre-join step** — preview, device choice, mute-before-entry; a window
  without a camera joins as a receiver instead of failing silently.
- **Two languages** — English and Vietnamese, per browser.
- **Controls that are honest** — reactions, polls, whiteboard, host tools
  and dial pad are visible, disabled, and labelled "not wired yet"; in-meeting
  chat and a raised hand are wired end to end. Nothing is faked.
- **Meeting length** — meetings are capped at 30 hours by the shipped default plan; memory stability
  was verified for 4 hours at 20 participants (RSS fills to ≈406 MB in the first
  hour, +0.1 MB/h over the last two, `docs/perf/soak-2026-11-19.md`).
- **Client cost** — at 20 participants a real Chrome spends 0.82 cores receiving
  19 streams, 83 % of it decoding and compositing video; the shell's own script
  is 0.069 s per ten minutes, or 0.014 % of it (`docs/perf/client-load.md`).

## Build

Prerequisites: a Rust toolchain, Node 20+, a C compiler, and OpenSSL 3 development
headers (`libssl-dev` / `openssl-devel`) — `str0m` links the system OpenSSL for
WebRTC DTLS. No cmake and no vendored OpenSSL are needed.

```sh
cargo build --release          # server → target/release/openroomd
cargo build --release -p openroom-desktop --features openroom-desktop/audio-device,openroom-desktop/camera-mf,openroom-desktop/screen-wgc   # desktop client (Windows, target/release/openroom-desktop.exe)
cd web
npm install
npm run build                  # UI → web/dist/{index.html,main.js,main.css}
```

The UI build is `esbuild` + TypeScript, no framework (ADR-0013); it also writes
`web/src/identity.gen.ts` from `IDENTITY.toml`. `npm run typecheck` builds and
then type-checks; `npm run size` prints the shipped bytes (currently **19.8 KB
gzip**).

**What is actually Rust.** Our backend code is Rust: nine workspace crates, all Rust. Its dependencies include two crates that
bring native code — `openssl-sys`, which links the **system** OpenSSL 3 for
WebRTC DTLS, and `ring`, which compiles its own C and assembly for TLS. The
browser UI is TypeScript in `web/`; `esbuild` and Node are build and test
tooling only. The Rust **desktop client** (`openroom-desktop`, iced/WGPU, no web runtime)
ships beside the browser one
([ADR-0023](docs/adr/0023-native-desktop-client.md)). The measured inventory,
including the numbers and the commands that produce them, is
[`docs/rust-inventory.md`](docs/rust-inventory.md).

On this repository's dev machine the release build and the browser gates run
under WSL2 — see [`docs/network/second-device.md`](docs/network/second-device.md)
and `scripts/wsl-cargo.sh`.

## Run

```sh
cp openroomd.toml.example openroomd.toml     # then edit it
target/release/openroomd openroomd.toml
```

Two keys must describe *your* machine, not mine:

- `http.web_dir` — where `npm run build` put the shell (`web/dist`).
- `http.advertise` — the address handed to browsers in SDP answers. On WSL2 that
  is the eth0 address (`ip -4 addr show eth0`); in production, the public
  address. Get it wrong and calls signal fine and carry no media.

TLS is expected (ADR-0012); the dev CA is mkcert's, and `scripts/install-ca.ps1`
trusts it on a Windows client.

## Test

```sh
cargo test --workspace         # domain, app, HTTP smoke, media, desktop
./scripts/e2e.ps1              # the browser gates (real Chrome, fake devices)
./scripts/e2e.ps1 -Tls         # same, over HTTPS on the WSL address:8443
./scripts/e2e.ps1 -Drill       # the simulcast/PLI drill only
./scripts/e2e.ps1 -Parity      # the shell against docs/ui/prototype, style + pixels
```

The browser gates start a real `openroomd`, run the suite in real Chrome, and judge
only by numbers the page or the server reports: encoded/decoded frames per rid,
`totalAudioEnergy` on the receiver, decoded picture size after a forced layer
switch, SFU counters. The gate table is
[`docs/perf/p1-gate.md`](docs/perf/p1-gate.md); the dev-cert/SPKI story is
[`docs/adr/0012-tls-dev-ca.md`](docs/adr/0012-tls-dev-ca.md).

## Layout

```
crates/
  openroom-domain   the rules, transport-free: users, sessions, rooms, plan limits
  openroom-app      product policy: auth, plans, room services, the signalling hub
  openroom-media    the SFU: UDP, DTLS/SRTP, simulcast forwarding, layer policy
  openroom-http     the browser adapters: REST, WebSocket presence, static UI
  openroomd         the binary: config, logging, wiring, TLS
web/            the TypeScript shell (esbuild, native DOM) and its E2E gates
legacy/         the Phase-0 signalling workspace, kept buildable as-is
docs/
  architecture.md       crate- and screen-by-crate mapping to the evidence
  ui/apk-ui-study.md    the abstract screen structure the UI models
  perf/                 spike measurements and the Phase-1 gate table
  adr/                  architecture decision records
scripts/        build, e2e, dev-cert, WSL helpers
spikes/         throwaway Phase-0/1 spikes (not product code)
zoom.cany/      Craft Anything's project: evidence, findings, plan
```

The crate layering — `domain ← app ← adapters ← binaries` — is ADR-0011. The
codec decision is ADR-0009, the media-plane threading model ADR-0010, the UI
shell ADR-0013.

## Scope

Phase 1 is a working two-participant (and beyond, within the plan cap) meeting:
signalling, SFU, UI, gates. Not yet built: reactions, polling, whiteboard,
host moderation beyond layer forcing, recordings, phone, and the sharded media
plane (ADR-0010). `legacy/` holds the Phase-0 signalling rebuild whose
phone/notes/clips domain models Phase 1 does not surface yet.

## Licence

Dual-licensed, at your option, under either the MIT licence
([`LICENSE-MIT`](LICENSE-MIT)) or the Apache License, Version 2.0
([`LICENSE-APACHE`](LICENSE-APACHE)). The Zoom name is used only to describe what
was studied; no Zoom code, asset or trademark is included in this project.