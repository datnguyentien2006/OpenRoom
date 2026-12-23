OpenRoom README benchmark receipt
Date: 2026-12-23 (local)  HEAD: 85a12af9e367da1fdab0f779a2af19c05dc534e8 (dirty working tree)
Host: Windows 11, 1920x1080 @ 125% DPI. MB = 1,048,576 B throughout.

## Binaries

openroom-desktop.exe (MSVC release, full features audio-device,camera-mf,screen-wgc)
  target\x86_64-pc-windows-msvc\release\openroom-desktop.exe
  25,320,960 B = 24.15 MB
  SHA256 A93DAB387D9A901B112307FC42918BC5EA17C47D2926967303F221F63D02E9D0
  --version: openroom-desktop 0.1.0 (git 85a12af9e367da1fdab0f779a2af19c05dc534e8) [audio: audio-device, camera: camera-mf, screen: screen-wgc]

openroomd.exe (MSVC release)
  target\x86_64-pc-windows-msvc\release\openroomd.exe
  11,358,208 B = 10.83 MB
  SHA256 CC170330F9762C00E4BBDD8B9BE07320CFB60923092916CA3D99BC168AFF78DF

WSL release builds (/home/usertiendat/openroom-target/release/)
  openroom-desktop 31,470,472 B = 30.01 MB  [audio: audio-device]
  openroomd        11,167,896 B = 10.65 MB

web/dist: 1,334,940 B = 1.27 MB raw; 569,485 B = 0.54 MB gzip (7 files: index.html,
main.css, main.js, 3 Inter TTF, OFL.txt).

## Cold start to visible window (3 launches, main window handle non-zero)

Command: Start-Process openroom-desktop.exe, poll MainWindowHandle every 5 ms.
  run 1 (cold): 2,146 ms
  run 2 (warm):   960 ms
  run 3 (warm):   887 ms
  median warm:    960 ms

## Working set (Get-Process WorkingSet64)

Lobby, 2 s after the window appears (same 3 launches):
  run 1: 57.8 MB (measured during first-run asset load; not representative)
  run 2: 188.4 MB
  run 3: 184.7 MB

Live showcase session (sampler every 3 s, 569 samples of openroom-desktop):
  median 156.4 MB, max 189.0 MB, private max 240.7 MB
  Sampler: .opencode/zr-cua-loop/readme-shots/ws-sampler.ps1, raw CSV beside it.
  NOT measured: openroomd working set (the server ran inside WSL; the Windows
  sampler cannot see it), and a separate active-meeting figure (the session peak
  above is the whole session).

## Historical receipts on disk (not re-measured here)

  1080p screen decode 2.274 ms/frame avg, p95 2.590, 34.1 fps at 2374 kbps
    docs/perf/raw/track2a1-screen-codec-2026-11-28.txt:16-31
  camera decode 0.207 / 0.761 / 0.899 ms per frame (low / high / high-entropy)
    docs/perf/raw/decode-cost-2026-11-20.txt:20-34
  mouth-to-ear audio 122-189 ms (range only; that receipt's own verdict is FAIL
  on marker drift)
    docs/perf/raw/audio-latency-fixed40-2026-11-22T14-55-06-767Z.txt:21-25
  25-tile p95 frame 12.3-14.3 ms; 20-participant meeting 28.9-30.5% of one core
    docs/perf/desktop-budgets.md
  workspace tests 1703 passed per auth mode; 24-step gate
    docs/perf/gate-latest.txt (gitignored; cited as text)

No figure in README.md is derived from anything other than this receipt or the
historical receipts above.
