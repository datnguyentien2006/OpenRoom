OpenRoom README benchmark receipt
Date: 2026-12-27 (local)
Final release tree: HEAD 9297f72a0b9805fefef31bfbfce03653756c11a3 + final release working-tree edits (Sprint 1-3, Wave 1 Breakout dock fix, Desktop VI tab fix)
Host: Windows 11, 1920x1080 @ 125% DPI; WSL Ubuntu-24.04 where noted.
Units: MB and MiB = 1,048,576 B. Byte counts are exact. Web gzip "KB" is decimal (1,000 B).
This file is the tracked home for every figure in README.md; verification also cites docs/perf/gate-latest.txt.

## Binaries (final release tree)

openroom-desktop.exe (MSVC release, full features audio-device,camera-mf,screen-wgc)
  target/x86_64-pc-windows-msvc/release/openroom-desktop.exe
  25,441,280 B = 24.26 MB (README display/badge 24.3 MB)
  SHA256 F425E28690F3901B3F79447A5A62BECC308442E0582269FA18B59108053FF5E6
  --version: openroom-desktop 0.1.0 (git 9297f72a0b9805fefef31bfbfce03653756c11a3) [audio: audio-device, camera: camera-mf, screen: screen-wgc]

openroomd.exe (MSVC release)
  target/x86_64-pc-windows-msvc/release/openroomd.exe
  11,362,816 B = 10.84 MB
  SHA256 7BB87677136C6F8545EE619E3E66FC836F9024AD44BEF1DDB6F7513A18264BF9
  --version: openroomd 0.1.0 (git 9297f72a0b9805fefef31bfbfce03653756c11a3)

Linux full-feature Desktop release (WSL; audio-device,audio-pipewire,camera-v4l,camera-pipewire,screen-portal)
  31,770,384 B = 30.30 MB (README display 30.3 MB)
  SHA256 0186a20ec59c9fb08fee1454557aa5dbcfcbb692e58b12d4e636e0312a7053f0
  --version: openroom-desktop 0.1.0 (git 9297f72a0b9805fefef31bfbfce03653756c11a3) [audio: audio-device,audio-pipewire, camera: camera-v4l,camera-pipewire, screen: screen-portal]

Linux openroomd release (WSL)
  11,169,368 B = 10.65 MB
  SHA256 f58180d0a0fcf29b6e6f04dbc94c1767b64158c34256d4a577b4e10c84416ffa
  --version: openroomd 0.1.0 (git 9297f72a0b9805fefef31bfbfce03653756c11a3)

Linux packages built from the exact preserved full-feature Desktop binary:
  target/linux-pkg/openroom-desktop_0.1.0_amd64.deb
    9,375,760 B = 8.94 MiB (tool display 9.0M); SHA256 dc248ae272b96baec8a8aef5979fc5cd597a9b19b00f9106d08bb70798316ace
  target/linux-pkg/openroom-desktop-0.1.0-linux-x86_64.tar.gz
    12,076,480 B = 11.52 MiB (tool display 12M); SHA256 31956603084ecff191d3ce374a8fbb16e56e738e8b83744ef61b75a997e86c90

## Web frontend (final web/dist; node web/scripts/size.mjs, 7 files)

  raw total  444,344 B = 0.42 MB
  gzip total 174,690 B = 174.7 KB decimal (1,000 B/KB)
  raw breakdown:
    index.html                   41,758 B
    main.css                     70,356 B
    main.js                     257,869 B
    fonts/Inter-Bold.woff2       23,656 B
    fonts/Inter-Regular.woff2    22,756 B
    fonts/Inter-SemiBold.woff2   23,572 B
    fonts/OFL.txt                 4,377 B
  baseline (pre-Sprint, .opencode/zr-cua-loop/full-audit-01/web/cdp-perf-1x.json): 1,334,940 B raw / 583,548 B gzip (zlib.gzipSync level 6)
  delta: -66.7% raw / -70.1% gzip (~70% smaller); final 174,690 B is size.mjs (different gzip implementation/level than the L6 baseline)
  CDP below was captured on the Sprint 3 final build before Wave 1's layout-only CSS; this web total is final.

## Startup & memory

Startup (source: .opencode/zr-cua-loop/full-audit-01/startup-bench.txt, 2026-12-25T22:42:06+07:00)
  Binary SHA256 A93DAB387D9A901B112307FC42918BC5EA17C47D2926967303F221F63D02E9D0 - same-repo 2026-12-25 build, earlier than final F425E286...; startup/lobby were not re-measured on the final binary.
  cold run 1: 1,656 ms to visible window (first-run WS 91.7 MB / private 111 MB; not representative)
  warm run 2: 1,139 ms; lobby WS 187.9 MB / private 227.8 MB
  warm run 3: 1,297 ms; lobby WS 188.0 MB / private 229.3 MB
  median of 3 launches: 1,297 ms; median of the 2 warm runs: 1,218 ms
  README lobby working set: 187.9-188.0 MB warm, private ~228-229 MB.

Server openroomd WSL full sampler (sources: .opencode/zr-cua-loop/full-audit-01/perf-openroomd.csv, .opencode/zr-cua-loop/full-audit-01/FULL-AUDIT-REPORT.md section 4.2)
  Window: 2026-12-25 15:41Z - 17:25Z (local 22:41 Dec 25 - 00:25 Dec 26 +07:00); n=6,051 samples.
  Audit-time provenance: earlier same-repo server build reported git 85a12af (commit 85a12af9e367da1fdab0f779a2af19c05dc534e8; short in audit report); audit report HEAD 189c7efd8df3ce5a4521bebd8a6e94718ed6d20a; not the final Linux openroomd f58180d0... above.
  RSS median 112.8 MB, p95 117.4 MB, max 117.5 MB
  CPU median 1.0% of one core, p95 3.9%, single max 44.6% spike

## Media, latency, Desktop CPU/memory (Sprint 1B, 2026-12-26)

Sources: .opencode/zr-cua-loop/iter-sprint1b/SPRINT1B-REPORT.md and .opencode/zr-cua-loop/iter-sprint1b/evidence.md (2026-12-26).
Sprint 1B Desktop binary SHA256 743D06AE7BC320AB9C086131DF1837AFB91B6E0DC6B9E8F021B068122EBA77B2 (earlier than final F425E286...).
1080p screen share:
  steady-state 29.1-30.1 fps; interval table 30.00 / 29.13 / 29.12 / 30.09 / 29.21 / 29.26 fps
  dropped=0, errors=0 in every interval including late-join/rejoin
  OpenH264 decode avg 5.62-7.11 ms/frame (max 23.38-32.57 ms)
Glass-to-glass latency: 104-181 ms across live runs
  Sprint 1 pixels: 160 / 104 / 145 ms (.opencode/zr-cua-loop/iter-sprint1/SPRINT1-REPORT.md, 2026-12-26)
  Sprint 1B pixels: 181 / 166 / 166 ms (.opencode/zr-cua-loop/iter-sprint1b/SPRINT1B-REPORT.md, 2026-12-26)
Desktop CPU (% of one core):
  all-run median 38.0%
  active 1080p30 share + 30 fps camera median 54.0%, p95 73.3%, max 77.9%
  down -29.6% relative from 76.7% baseline
  Sprint 1B report marks the 15-25% CPU target NOT met; no lower-CPU claim is made here.
Desktop memory: active WS median 260.5 MB / private median 307.4 MB; no memory leak/regression.

## Web CDP (Sprint 3 final build, 2026-12-26; before Wave 1 layout-only CSS)

Sources: .opencode/zr-cua-loop/iter-sprint3/web/cdp-perf-1x.json, .opencode/zr-cua-loop/iter-sprint3/web/cdp-perf-4x.json; .opencode/zr-cua-loop/iter-sprint3/SPRINT3-REPORT.md (Sprint 3 checkpoint HEAD 9297f72a0b9805fefef31bfbfce03653756c11a3).
| Metric | 1x | 4x CPU throttle |
| --- | --- | --- |
| load / interactive / LCP | 120 / 139 / 336 ms | 357 / 431 / 348 ms |
| CLS | 0.0029 | 0.0029 |
| W3 300-stroke wall / objects | 6,649 ms / 255 | 9,989 ms / 255 |
| W3 frame p95 / p99 | 7.1 / 7.1 ms | 7.1 / 13.9 ms |
| W3 Event p95 | 16 ms | 32 ms |
| W4 annDrag LayoutCount | 1 | 0 |
| W5 heap delta leave / rejoin | +0.91 / +1.07 MB | +0.93 / +1.10 MB |
W5 is not meaningfully reduced vs Sprint 2 (disclosed honestly); no memory-reduction claim.

## Verification (final scripts/gate.ps1 -Full refresh recorded in docs/perf/gate-latest.txt after this README/receipt edit on 2026-12-27; base HEAD 9297f72a0b9805fefef31bfbfce03653756c11a3)

  gate: 24/24 steps rc=0, verdict PASS
  workspace Rust tests: 1,768 passed / 0 failed per auth mode (anonymous and accounts); desktop crate 690 passed
  browser E2E plain: 137 passed, 15 skipped (skip classes auth-mode=2, LAN-only=1, env-gated=12, venue-missing=0)
  parity: 4 passed
  audit: 13 passed; 0 axe violations across 90 page-states
  native: 7 passed, 1 env-gated skip
  Playwright spec files: 31 under web/e2e/ (counted 2026-12-27)
  Native UI audit (2026-12-27): 0 WebView/browser crates in crates/openroom-desktop/Cargo.toml; 0 .html/.css/.js files under crates/openroom-desktop/

## README screenshot inventory (docs/assets/readme/, verified 2026-12-27)

  01-hero-desktop-light.png         96,889 B  1280x880  camera-off light live meeting + Chat drawer
  02-desktop-lobby.png              90,072 B  1280x880  lobby
  03-desktop-screenshare-annotate.png 104,022 B 1280x669 Desktop Fit share + #4655D5 annotation bar
  04-desktop-whiteboard-sync.png    35,310 B  1040x1020 Desktop-only whiteboard single toolbar/dot grid; strokes sync live with Web peer
  05-desktop-dark-mode.png          99,713 B  1280x880  camera-off dark mode
  06-web-client-parity.png          70,756 B  1280x800  Web client
  room-logo.svg                      1,945 B  unchanged
  Previous reaction screenshot removed from the README set.

Every README.md figure is traceable to this receipt or docs/perf/gate-latest.txt.
