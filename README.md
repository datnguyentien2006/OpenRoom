<p align="center">
  <img src="docs/assets/readme/room-logo.svg" alt="OpenRoom" width="96" height="96">
</p>

<h1 align="center">OpenRoom</h1>

<p align="center">
  <em>Self-hosted, ultra-lightweight video conferencing - 100% Pure Native Rust Desktop (iced + wgpu) &amp; modern Web client. Zero Electron. Zero WebView.</em>
</p>

<p align="center">
  <img alt="Pure Rust" src="https://img.shields.io/badge/Rust-100%25%20native-DEA584?logo=rust&amp;logoColor=white">
  <img alt="Zero Electron" src="https://img.shields.io/badge/Electron-zero-black">
  <img alt="Binary size 24.15 MB" src="https://img.shields.io/badge/binary-24.15%20MB-blue">
  <img alt="License MIT / Apache-2.0" src="https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-green">
  <img alt="Platforms Windows, Linux, Web" src="https://img.shields.io/badge/platforms-Windows%20%7C%20Linux%20%7C%20Web-lightgrey">
</p>

<p align="center">
  <img src="docs/assets/readme/01-hero-desktop-light.png" alt="OpenRoom desktop client" width="900">
</p>

---

## Why OpenRoom

Most video conferencing desktop apps ship a browser inside a browser-shaped box. OpenRoom does not.

- **The desktop client is pure native Rust**, compiled to machine code: iced 0.14 for the UI, wgpu for rendering. There is no Electron, no Chromium, no WebView2, no bundled browser runtime - the whole client is a single executable.
- **The SFU is a single Rust binary.** `openroomd` handles signalling, WebSocket presence and the media plane (str0m WebRTC: UDP, DTLS-SRTP, simulcast forwarding) in one self-hosted process.
- **The web client is zero-install** TypeScript/WebRTC - a browser tab that speaks the same protocol as the native desktop client, against the same server.

Same meeting, three shapes: native desktop, browser tab, self-hosted server.

## By the Numbers

All figures measured on this repository. Binary sizes use 1 MB = 1,048,576 B.

| Metric | Value | Receipt |
| --- | --- | --- |
| Desktop binary, Windows MSVC release (full features: `audio-device,camera-mf,screen-wgc`) | **24.15 MB** (25,320,960 B) | release build |
| Desktop binary, Linux release (`audio-device`) | **30.01 MB** (31,470,472 B) | release build |
| SFU server `openroomd` | **10.83 MB** Windows (11,358,208 B) · **10.65 MB** Linux (11,167,896 B) | release build |
| Web frontend (`web/dist`) | **1.27 MB** raw (1,334,940 B) · **0.54 MB** gzip (569,485 B) - 7 files incl. 3 Inter TTF fonts | `web/dist` |
| Cold start to visible window | **2,146 ms** cold · **960 ms** and **887 ms** warm (median **960 ms**) | `docs/perf/raw/readme-bench.txt` |
| Lobby working set | **184.7-188.4 MB** (warm runs) | `docs/perf/raw/readme-bench.txt` |
| 1080p screen decode | **2.274 ms/frame** avg, p95 **2.590 ms**; sustained **34.1 fps** at 2,374 kbps | `docs/perf/raw/track2a1-screen-codec-2026-11-28.txt` |
| Camera decode | **0.207 / 0.761 / 0.899 ms** per frame (low / high / high-entropy) | `docs/perf/raw/decode-cost-2026-11-20.txt` |
| Mouth-to-ear audio latency | **122-189 ms** (range only - the receipt's own verdict is FAIL on marker drift) | `docs/perf/raw/audio-latency-fixed40-2026-11-22T14-55-06-767Z.txt` |
| 25-tile render | p95 frame **12.3-14.3 ms** | `docs/perf/desktop-budgets.md` |
| 20-participant meeting CPU | **28.9-30.5%** of one core (hardware path) | `docs/perf/desktop-budgets.md` |
| Workspace tests | **1,703 passed** per auth mode · gate **24 steps** | the local gate receipt (`docs/perf/gate-latest.txt`, gitignored) |
| Browser E2E | **28** Playwright spec files under `web/e2e/` | `web/e2e/` |

## OpenRoom vs Zoom

| | OpenRoom | Zoom (typical public reference) |
| --- | --- | --- |
| Desktop architecture | Native Rust - iced + wgpu, compiled to machine code; no web runtime | Proprietary C++ core with an embedded Chromium/WebView runtime for its in-app web panels |
| Install footprint | **24.15 MB** single `.exe` (Windows, full features) | ~250-400+ MB installed - *reference range* |
| RAM | **184.7-188.4 MB** lobby working set (warm) | ~300-600 MB typical desktop - *reference range, varies by meeting size* |
| Cold start | **2,146 ms** cold / **960 ms** median warm to visible window | Multi-second heavyweight boot |
| Deployment | **Self-hosted** - one Rust binary you run | Cloud SaaS |
| Meeting length | **No 40-minute cap** | Basic plan: 40-minute group limit |
| Transport security | **Encrypted in transit** - TLS/WSS signalling + DTLS-SRTP media via your self-hosted SFU. **Not P2P, not E2EE.** | TLS/SRTP + optional E2EE |
| Collaboration | In-meeting chat, raised hand, reactions, whiteboard, breakout UI | Chat, reactions, polls, whiteboard, breakout rooms, recording |
| Web parity | Full web client - same protocol as desktop, zero install | Web client with a narrower feature set than desktop |

**Footnote:** OpenRoom figures were measured on this repository (see [By the Numbers](#by-the-numbers)). Zoom figures are typical public desktop specifications included for context only - they were not benchmarked here and vary by version, platform, and meeting size.

## Screenshots

| | |
| --- | --- |
| ![Desktop client - light theme](docs/assets/readme/01-hero-desktop-light.png) | ![Lobby](docs/assets/readme/02-desktop-lobby.png) |
| The native desktop client (iced + wgpu) in a live meeting | Lobby - create or join a room |
| ![Reaction in the meeting](docs/assets/readme/04-desktop-reaction.png) | ![Web client](docs/assets/readme/06-web-client-parity.png) |
| A live reaction crossing the room | Web client parity - same protocol, zero install |

## Architecture

```
┌───────────────────────────┐     ┌───────────────────────────┐
│  Desktop client           │     │  Web client               │
│  Rust · iced 0.14 · wgpu   │     │  TypeScript · WebRTC      │
│  Windows / Linux          │     │  zero install, any browser│
└─────────────┬─────────────┘     └─────────────┬─────────────┘
              │      WSS signaling (JSON)       │
              │      UDP DTLS-SRTP media        │
              └────────────────┬────────────────┘
                               ▼
                ┌──────────────────────────────┐
                │  openroomd · Rust SFU        │
                │  str0m WebRTC · axum · TLS   │
                │  self-hosted, single binary  │
                └──────────────────────────────┘
```

Media is relayed by the SFU - never peer-to-peer between clients.

### Crates

| Path | Role |
| --- | --- |
| `crates/openroom-desktop` | Native desktop client (iced 0.14 + wgpu) |
| `crates/openroom-client-core` | Client state and protocol layer |
| `crates/openroom-client-media` | Client media: capture, codecs, rendering |
| `crates/openroomd` | The server binary: config, logging, wiring, TLS |
| `crates/openroom-media` | The SFU: UDP, DTLS/SRTP, simulcast forwarding, layer policy |
| `crates/openroom-app` | Product policy: auth, plans, room services, signalling hub |
| `crates/openroom-http` | Browser adapters: REST, WebSocket presence, static UI |
| `crates/openroom-proto` | Wire protocol types |
| `crates/openroom-domain` | Transport-free domain rules: users, sessions, rooms, plan limits |
| `web/` | TypeScript web client (esbuild, native DOM) and its Playwright E2E gates |

## Quick Start

**Prerequisites:** a Rust toolchain, Node 20+, a C compiler, and OpenSSL 3 development headers (`libssl-dev` / `openssl-devel`) - `str0m` links the system OpenSSL for WebRTC DTLS.

### Server

```sh
cargo build --release              # → target/release/openroomd
cp openroomd.toml.example openroomd.toml   # then edit it
target/release/openroomd openroomd.toml
```

### Web client

```sh
cd web
npm install
npm run build                      # → web/dist/{index.html,main.js,main.css}
```

Point `http.web_dir` in `openroomd.toml` at `web/dist`, then open the server's URL in a browser.

### Desktop

Windows (exact command used for the measured 24.15 MB binary):

```sh
cargo build --release -p openroom-desktop --features audio-device,camera-mf,screen-wgc --target x86_64-pc-windows-msvc
```

Linux:

```sh
cargo build --release -p openroom-desktop --features audio-device
```

### Tests

```sh
./scripts/gate.ps1                 # Windows (PowerShell)
./scripts/gate.sh                  # Linux / macOS
```

The Rust gate runs fmt, clippy, the workspace tests in both auth modes (1,703 passed per auth mode), the KPI gate and dependency checks - 24 steps in all. The browser E2E suite (28 Playwright specs) runs against a real `openroomd` via `./scripts/e2e.ps1`.

## Security & Privacy

- **Encrypted in transit:** TLS/WSS for signalling, DTLS-SRTP for media, terminated at your own self-hosted SFU.
- **Not P2P:** all media relays through the SFU you run. **Not E2EE:** OpenRoom does not claim end-to-end encryption - the server sees the media it forwards.
- **Self-hosted:** accounts, rooms and media stay on your server. No telemetry, no third-party cloud.

## Status

Early-stage (`0.1.0`) and under active development. Rust workspace with nine crates plus the TypeScript web client; the gate and E2E suites run on every change.

**Contributing:** issues and pull requests are welcome at [github.com/datnguyentien2006/OpenRoom](https://github.com/datnguyentien2006/OpenRoom).

## License

Dual-licensed under [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE).
