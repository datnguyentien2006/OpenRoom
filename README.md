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
  <img alt="Binary size 24.3 MB" src="https://img.shields.io/badge/binary-24.3%20MB-blue">
  <img alt="License MIT / Apache-2.0" src="https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-green">
  <img alt="Platforms Windows, Linux, Web" src="https://img.shields.io/badge/platforms-Windows%20%7C%20Linux%20%7C%20Web-lightgrey">
</p>

<p align="center">
  <img src="docs/assets/readme/01-hero-desktop-light.png" alt="OpenRoom desktop client" width="900">
</p>

---

## Why OpenRoom

Most video conferencing desktop apps ship a browser inside a browser-shaped box. OpenRoom does not.

- **The desktop client is pure native Rust**, compiled to machine code: iced 0.14 for the UI, wgpu for rendering. There is no Electron, no Chromium, no WebView2, no bundled browser runtime - the whole client is a single executable, with zero WebView/browser crates in the desktop manifest and zero `.html`, `.css`, or `.js` files under the desktop crate.
- **The SFU is a single Rust binary.** `openroomd` handles signalling, WebSocket presence and the media plane (str0m WebRTC: UDP, DTLS-SRTP, simulcast forwarding) in one self-hosted process.
- **The web client is zero-install** TypeScript/WebRTC - a browser tab that speaks the same protocol as the native desktop client, against the same server.

Same meeting, three shapes: native desktop, browser tab, self-hosted server.

## By the Numbers

All figures measured on this repository. Binary sizes use MB/MiB = 1,048,576 B; web gzip uses decimal KB (1,000 B).

| Metric | Value | Receipt |
| --- | --- | --- |
| Desktop binary, Windows MSVC release (full features: `audio-device,camera-mf,screen-wgc`) | **24.3 MB** (24.26 MB / 25,441,280 B) | `docs/perf/raw/readme-bench.txt` |
| Desktop binary, Linux release (full features: `audio-device,audio-pipewire,camera-v4l,camera-pipewire,screen-portal`) | **30.3 MB** (30.30 MB / 31,770,384 B) | `docs/perf/raw/readme-bench.txt` |
| SFU server `openroomd` | **10.84 MB** Windows (11,362,816 B) · **10.65 MB** Linux (11,169,368 B) | `docs/perf/raw/readme-bench.txt` |
| Linux packages (built from the preserved full-feature Desktop binary) | `.deb` **8.94 MiB** (9,375,760 B; `9.0M` display) · `.tar.gz` **11.52 MiB** (12,076,480 B; `12M` display) | `docs/perf/raw/readme-bench.txt` |
| Web frontend (`web/dist`) | **0.42 MB raw** (444,344 B) · **174.7 KB gzip** (174,690 B, decimal KB, final `size.mjs`) - 7 files incl. 3 Inter WOFF2; **-66.7% raw / -70.1% gzip** vs receipted baseline 1,334,940 B raw / 583,548 B gzip (CDP zlib level 6) | `docs/perf/raw/readme-bench.txt` |
| Cold start to visible window | **1,656 ms** cold · **1,139 / 1,297 ms** warm (median of 3 launches **1,297 ms**; warm-only median **1,218 ms**) | `docs/perf/raw/readme-bench.txt` |
| Lobby working set | **187.9-188.0 MB** warm (private ~228-229 MB) | `docs/perf/raw/readme-bench.txt` |
| Server `openroomd` runtime (WSL full sampler, n=6,051) | RSS median **112.8 MB** (p95 117.4, max 117.5) · CPU median **1.0%** of one core (p95 3.9%, single max 44.6%) | `docs/perf/raw/readme-bench.txt` |
| 1080p screen share | **29.1-30.1 fps** steady-state; 0 dropped, 0 errors every interval incl. late-join/rejoin; OpenH264 decode avg **5.62-7.11 ms/frame** (max 23.38-32.57 ms) | `docs/perf/raw/readme-bench.txt` |
| Glass-to-glass latency | **104-181 ms** across live runs (Sprint 1: 160/104/145 ms; Sprint 1B: 181/166/166 ms) | `docs/perf/raw/readme-bench.txt` |
| Desktop CPU (active 1080p30 share + 30 fps camera) | median **54.0%** of one core (p95 73.3%, max 77.9%); **-29.6%** relative from 76.7% baseline; all-run median 38.0% | `docs/perf/raw/readme-bench.txt` |
| Active Desktop memory | WS median **260.5 MB** / private **307.4 MB**; no leak/regression | `docs/perf/raw/readme-bench.txt` |
| Web CDP (1x / 4x CPU throttle) | **1x:** load/interactive/LCP 120/139/336 ms, CLS 0.0029; W3 6,649 ms, 255 objects, frame p95/p99 7.1/7.1 ms, Event p95 16 ms; W4 LayoutCount 1; W5 heap +0.91/+1.07 MB. **4x:** 357/431/348 ms, CLS 0.0029; W3 9,989 ms, 255 objects, frame p95/p99 7.1/13.9 ms, Event p95 32 ms; W4 LayoutCount 0; W5 +0.93/+1.10 MB. W5 not meaningfully reduced vs Sprint 2; no memory-reduction claim | `docs/perf/raw/readme-bench.txt` |
| Native UI audit | **0** WebView/browser crates in desktop manifest · **0** `.html` / `.css` / `.js` files in desktop crate | `docs/perf/raw/readme-bench.txt` |
| Workspace tests | **1,768 passed** per auth mode (desktop crate **690 passed**) · gate **24 steps** | `docs/perf/raw/readme-bench.txt` · `docs/perf/gate-latest.txt` |
| Browser E2E | **137 passed, 15 skipped** plain · **31** Playwright spec files; parity **4 passed**, audit **13 passed / 0 axe violations / 90 page-states**, native **7 passed, 1 env-gated skip** | `docs/perf/raw/readme-bench.txt` |

Full hashes, versions, file breakdowns, run dates and caveats are in `docs/perf/raw/readme-bench.txt`. Web CDP was captured on the Sprint 3 final build before Wave 1's layout-only CSS; the web size row is the final `web/dist`.

## OpenRoom vs Zoom

| | OpenRoom | Zoom (typical public reference) |
| --- | --- | --- |
| Desktop architecture | Native Rust - iced + wgpu, compiled to machine code; no web runtime | Proprietary C++ core with an embedded Chromium/WebView runtime for its in-app web panels |
| Install footprint | **24.3 MB** single `.exe` (Windows, full features) | ~250-400+ MB installed - *reference range* |
| RAM | **187.9-188.0 MB** lobby working set (warm) | ~300-600 MB typical desktop - *reference range, varies by meeting size* |
| Cold start | **1,656 ms** cold / **1,297 ms** median of 3 launches (warm; warm-only median **1,218 ms**) to visible window | Multi-second heavyweight boot |
| Deployment | **Self-hosted** - one Rust binary you run | Cloud SaaS |
| Meeting length | **No 40-minute cap** | Basic plan: 40-minute group limit |
| Transport security | **Encrypted in transit** (TLS/WSS signaling + DTLS-SRTP media via self-hosted SFU). **Not P2P, not E2EE.** | TLS/SRTP + optional E2EE |
| Collaboration | Chat, raised hand, reactions, whiteboard (live sync), screen-share annotation, breakout UI | Chat, reactions, polls, whiteboard, breakout rooms, recording |
| Web parity | Full web client - same protocol as desktop, zero install | Web client with a narrower feature set than desktop |

**Footnote:** OpenRoom figures were measured on this repository (see [By the Numbers](#by-the-numbers)). Zoom figures are typical public desktop specifications included for context only - they were not benchmarked here and vary by version, platform, and meeting size.

## Screenshots

| | |
| --- | --- |
| ![Desktop client - light theme](docs/assets/readme/01-hero-desktop-light.png) | ![Lobby](docs/assets/readme/02-desktop-lobby.png) |
| The native desktop client (iced + wgpu) in a live meeting - camera off, light theme, Chat drawer open | Lobby - create or join a room |
| ![Desktop screen share with annotation bar](docs/assets/readme/03-desktop-screenshare-annotate.png) | ![Desktop whiteboard](docs/assets/readme/04-desktop-whiteboard-sync.png) |
| Desktop Fit screen share with the annotation bar (`#4655D5` ink) | Whiteboard on Desktop - single toolbar and dot grid; strokes sync live with a Web peer (Desktop-only capture) |
| ![Desktop dark mode](docs/assets/readme/05-desktop-dark-mode.png) | ![Web client parity](docs/assets/readme/06-web-client-parity.png) |
| Dark mode - camera-off live meeting on Desktop | Web client parity - same protocol, zero install |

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

Windows (exact command used for the measured 24.3 MB binary):

```sh
cargo build --release -p openroom-desktop --features audio-device,camera-mf,screen-wgc --target x86_64-pc-windows-msvc
```

Linux (full-feature command used for the measured 30.3 MB binary):

```sh
cargo build --release -p openroom-desktop --features audio-device,audio-pipewire,camera-v4l,camera-pipewire,screen-portal
```

### Tests

```sh
./scripts/gate.ps1                 # Windows (PowerShell)
./scripts/gate.sh                  # Linux / macOS
```

The Rust gate runs fmt, clippy, the workspace tests in both auth modes (1,768 passed per auth mode), the KPI gate and dependency checks - 24 steps in all. The browser E2E suite (31 Playwright spec files) runs against a real `openroomd` via `./scripts/e2e.ps1`: the plain run passes 137 tests (15 skipped), and the full gate also runs parity (4 passed), audit (13 passed, 0 axe violations across 90 page-states) and native (7 passed, 1 env-gated skip).

## Security & Privacy

- **Encrypted in transit (TLS/WSS signaling + DTLS-SRTP media via self-hosted SFU):** signaling is TLS/WSS; media is DTLS-SRTP; both terminate at your own self-hosted SFU.
- **Not P2P, not E2EE:** all media relays through the SFU you run. OpenRoom does not claim end-to-end encryption - the server sees the media it forwards.
- **Self-hosted:** accounts, rooms and media stay on your server. No telemetry, no third-party cloud.

## Status

Early-stage (`0.1.0`) and under active development. Rust workspace with nine crates plus the TypeScript web client; the gate and E2E suites run on every change.

**Contributing:** issues and pull requests are welcome at [github.com/datnguyentien2006/OpenRoom](https://github.com/datnguyentien2006/OpenRoom).

## License

Dual-licensed under [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE).
