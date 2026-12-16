#!/usr/bin/env bash
# Gate commands with honest exit codes.
export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export CARGO_TARGET_DIR="$HOME/openroom-target"
cd "$(cd "$(dirname "$0")/.." && pwd)" || exit 1
case "$1" in
  fmt)    cargo fmt --all -- --check ;;
  fmtfix) cargo fmt --all ;;
  clippy) cargo clippy --workspace --all-targets -- -D warnings ;;
  # The camera backends live behind non-default features (`camera-v4l`,
  # `camera-pipewire`, `camera-mf`), so no other step compiles them and without
  # this they rot. This is the "compile-checked only" the M3 plan promises: v4l2
  # and the PipeWire client against the host (the PipeWire client is reached
  # through `dlopen`, so it needs no dev package), Media Foundation against the
  # mingw target when the target and its binutils (`dlltool`) are installed.
  # None opens a device — `docs/desktop-manual-checklist.md` owns that.
  camera)
    rc=0
    cargo clippy -p openroom-client-media --all-targets --features camera-v4l,camera-pipewire -- -D warnings || rc=1
    if rustup target list --installed 2>/dev/null | grep -qx x86_64-pc-windows-gnu && command -v dlltool >/dev/null 2>&1; then
      cargo clippy --target x86_64-pc-windows-gnu -p openroom-client-media --features camera-mf -- -D warnings || rc=1
    else
      echo "camera: x86_64-pc-windows-gnu + dlltool not installed; the Media Foundation adapter is not checked here"
    fi
    test "$rc" -eq 0
    ;;
  # The screen adapters live behind non-default features (`screen-portal` on
  # Linux, `screen-wgc` on Windows), so no other step compiles them. This is
  # "compile-checked only" for the device halves: the Linux portal client
  # (`screen_dbus`/`screen_portal`/`screen_pipewire`, PipeWire reached through
  # `dlopen`) and its pure parsers are built and tested on the host, and the
  # Windows Graphics Capture adapter is built against the mingw target when the
  # target and its binutils (`dlltool`) are installed. Neither opens a display;
  # the device run is `docs/desktop-manual-checklist.md` §5.
  screen)
    rc=0
    cargo clippy -p openroom-client-media --all-targets --features screen-portal -- -D warnings || rc=1
    cargo test -p openroom-client-media --features screen-portal || rc=1
    cargo clippy -p openroom-desktop --features screen-portal -- -D warnings || rc=1
    if rustup target list --installed 2>/dev/null | grep -qx x86_64-pc-windows-gnu && command -v dlltool >/dev/null 2>&1; then
      cargo clippy --target x86_64-pc-windows-gnu -p openroom-client-media --all-targets --features screen-wgc -- -D warnings || rc=1
    else
      echo "screen: x86_64-pc-windows-gnu + dlltool not installed; the Windows Graphics Capture adapter is not checked here"
    fi
    test "$rc" -eq 0
    ;;
  # The audio backends live behind non-default features, so no other step
  # compiles them. The Linux system-audio loopback (`audio-pipewire`) reaches
  # PipeWire through `dlopen`, so it needs no dev package: it is compile-checked
  # and its probe tests run on the host. The Linux cpal backend
  # (`audio-device`) additionally needs ALSA dev headers, so that half is
  # compile-checked only when `pkg-config alsa` is present and skipped with an
  # honest line otherwise. The pure parts (the device filter in `audio_linux`,
  # the SPA pod build/parse and PCM decode in `spa_audio`, and the classifier in
  # `loopback`) are in the default build and covered by `test`. The Windows
  # WASAPI process-loopback adapter is compile-checked against the mingw target
  # when the target and its binutils (`dlltool`) are installed. No step opens a
  # device; the device run is `docs/desktop-manual-checklist.md`.
  audio-device)
    rc=0
    cargo clippy -p openroom-client-media --all-targets --features audio-pipewire -- -D warnings || rc=1
    cargo test -p openroom-client-media --features audio-pipewire || rc=1
    if pkg-config --exists alsa; then
      cargo clippy -p openroom-client-media --all-targets --features audio-device,audio-pipewire -- -D warnings || rc=1
      cargo clippy -p openroom-desktop --features audio-device,audio-pipewire -- -D warnings || rc=1
    else
      echo "audio-device: ALSA dev headers (pkg-config alsa) not installed; the Linux cpal backend is not checked here"
    fi
    if rustup target list --installed 2>/dev/null | grep -qx x86_64-pc-windows-gnu && command -v dlltool >/dev/null 2>&1; then
      cargo clippy --target x86_64-pc-windows-gnu -p openroom-client-media --all-targets --features audio-device -- -D warnings || rc=1
    else
      echo "audio-device: x86_64-pc-windows-gnu + dlltool not installed; the WASAPI process-loopback adapter is not checked here"
    fi
    test "$rc" -eq 0
    ;;
  # The virtual-time audio-latency bound, alone, so its measured numbers show.
  audio-latency) bash scripts/audio-latency.sh ;;
  # The audible-dropout detector's own controls (NEGATIVE + POSITIVE).
  audio-detector) python3 scripts/audio-dropout-scan.py --selftest ;;
  # Every repository path a doc/README/ADR names must exist (same script checks
  # a report: `python3 scripts/claims-check.py report.md`).
  doc-refs) python3 scripts/claims-check.py ;;
  # The browser tier (e2e plain/audio/drill/parity/audit) is `gate.ps1 -Full`;
  # it needs Chrome and a real openroomd, so it is not part of this fast shell gate.
  # The deployment mode is a product variable: the suite runs once per mode.
  # `gate.ps1` is the receipt-writing entry point and does both; this is the
  # by-hand equivalent. The desktop e2e test boots the `openroomd` beside the test
  # binary and `cargo test --workspace` does not build it, so each mode builds
  # it first (same as gate.ps1's `build-openroomd` step).
  # Hard KPI gates (W2-L14): deterministic probes + thresholds manifest.
  # Debug profile here (WSL gate); the release/windows-msvc tier runs
  # via scripts/kpi-gate.ps1. OPENROOM_KPI=1 is set by the runner itself.
  kpi)      python3 scripts/kpi_gate.py --profile debug --platform wsl ;;
  test)   cargo build -p openroomd &&
          OPENROOM_AUTH_MODE=anonymous cargo test --workspace &&
          OPENROOM_AUTH_MODE=accounts  cargo test --workspace ;;
  test-anon)     cargo build -p openroomd && OPENROOM_AUTH_MODE=anonymous cargo test --workspace ;;
  test-accounts) cargo build -p openroomd && OPENROOM_AUTH_MODE=accounts  cargo test --workspace ;;
  build-openroomd)   cargo build -p openroomd ;;
  deny)   cargo deny --workspace check 2>&1 ;;
  audit)  cargo audit 2>&1 ;;
  *) echo "usage: $0 fmt|fmtfix|clippy|camera|screen|audio-device|audio-latency|audio-detector|doc-refs|build-openroomd|test|test-anon|test-accounts|kpi|deny|audit" >&2; exit 2 ;;
esac
echo "RC=$?"