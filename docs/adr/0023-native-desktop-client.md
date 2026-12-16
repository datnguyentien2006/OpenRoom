# ADR-0023 — A native desktop client: iced, layered, no web runtime

**Status:** accepted (2026-11-20), **amended 2026-11-21 and 2026-11-26** — the
Windows cross-check compiles for `x86_64-pc-windows-gnu`, and on 2026-11-26 a
native MSVC venue *built and ran* the desktop binary and the media probes, so
the "cannot be run" limitation below is itself narrowed (see the amendments).
**Decision owner:** operator (binding instruction, 2026-11-20)
**Supersedes:** nothing. **Amends:** [0013](0013-ui-shell-typescript-native-dom.md) —
the web shell stays, for QR and phone guests; this ADR adds a second client.
**Plan:** [`../desktop-architecture.md`](../desktop-architecture.md).
**Evidence:** iced 0.14.0 is the latest stable (crates.io, 2025-12-07).
The CPU baseline this client will be judged against is
[`../perf/client-load.md`](../perf/client-load.md).

## Context

The product has one client: the TypeScript shell in `web/`, which is verified,
accessible (axe 0) and cheap — at 20 participants a real Chrome spends 0.82
cores and 0.014 % of that is our script, so the web client is not slow, it is
video.

The operator wants a **desktop application written in Rust**, as an additional
client of the same backend, not as a replacement for the web one. "Pure Rust"
means *our own code* is Rust: every native library the app links is inventoried
with its licence and the Rust alternative that was considered
([`../desktop-rust-inventory.md`](../desktop-rust-inventory.md)).

The alternatives are excluded by decision, not by measurement: **Tauri** (a web
runtime with a Rust shell — the UI would still be the TypeScript client),
**Leptos** (a web frontend in Rust — a browser, not a desktop app) and **Rune**
(measured and rejected in [0021](0021-rune-canvas-web-frontend.md)). **iced** is
chosen: pure-Rust toolkit, retained-mode-free Elm architecture
(Model-Update-View), one binary, no system webview, no JS engine.

## Decision

**The desktop client is `crates/openroom-desktop`, an iced 0.14.0 application, built
on three new crates whose dependency edges are enforced by a test.**

```
openroom-proto        wire types shared by server and clients (serde only)
   ^
openroom-client-core  signalling, join state machine, reconnect, roster, chat/hand
   ^              no UI, no OS APIs, no iced, no window
openroom-client-media str0m media client; codec/capture/playback TRAITS
   ^              per-OS adapters behind cfg, behind the traits
openroom-desktop      iced app: Model-Update-View, theme from docs/ui/design.md
```

Rules the arrows carry:

1. **`openroom-proto` depends on `serde` and `serde_json` and nothing else.** It is
   the wire, not the domain: the server keeps its rules in
   `openroom-domain`/`openroom-app`, and moving a type here must not move a rule. This
   is an allow-list in the layering test, not a ban-list, so a new dependency
   here has to be argued for rather than merely not-yet-forbidden.
2. **`openroom-client-core` has no UI and no OS API.** No `iced`, no `winit`, no
   `wgpu`, no window, no clipboard, no filesystem path for credentials. It is
   driven by injected transports (traits) so its tests are ordinary tests.
3. **`openroom-client-media` depends on `openroom-client-core` only through the wire
   types**, and holds capture/playback/codec behind traits. OS adapters
   (`cfg(target_os = ...)`) are leaves; the crate builds and tests without a
   camera, a microphone or a display.
4. **`openroom-desktop` is the only crate allowed to know iced exists.**

**Enforcement:** `crates/openroom-client-core/tests/layering.rs` parses every
member's `Cargo.toml`, builds the actual dependency graph and fails on a
forbidden edge (see the test for the exact matrix). A rule that is only written
down is a rule that drifts.

Two notes on what the graph says *today*, so the document and the manifests
agree. The arrows above are what each crate **may** use, not what it must: at M0
`openroom-client-media` declares no dependency on `openroom-client-core`, because
nothing travels on that edge yet — cargo warns on an unused dependency and the
gate turns warnings into errors, so each arrow is drawn with the first code that
crosses it. The wire crate's rule is the one strengthened from "in the diagram"
to "exactly this": `serde` and `serde_json`, enforced as an allow-list.

**Runtime shape:** no async runtime in the client. `openroom-client-core` is
blocking (sockets on their own threads), `str0m` is sans-io, and iced already
owns the main loop. The desktop app talks to the network through channels, so a
stalled socket cannot stall a frame. This keeps idle RSS and start-up low, and
it means every layer is testable without an executor.

**No throwaway spike.** Code written under `crates/` is production code from its
first commit; measurement harnesses stay in `spikes/` and out of the workspace.

## Consequences

- **Accessibility is the known gap.** iced 0.14.0's winit backend has no
  AccessKit dependency (checked: `iced_winit` 0.14.0's dependency set contains
  no `accesskit*` crate), so a screen reader cannot see the window. The web
  client has axe 0. The desktop client therefore ships with a documented
  accessibility deficit, not a claimed one; closing it needs `accesskit_winit`
  wired into a fork or an upstream change, which is **not** started here and
  needs the operator's approval.
- **Codecs are the licensing risk.** No GPL, no x264, no bundled ffmpeg.
  Decode/encode paths are behind traits so the backend (openh264, VA-API,
  Media Foundation) is a build-time and a runtime decision, recorded in M2/M3.
- **Windows cannot be built or executed in this venue.** *Partly superseded
  2026-11-21; see the amendment below.* Measured at M0, not
  assumed: `cargo check --workspace --all-targets` on the host (rustc 1.99.1,
  `x86_64-pc-windows-gnu`) fails before any of our code is compiled — every
  build script is refused with `An Application Control policy has blocked this
  file. (os error 4551)`. It happens in `%TEMP%` **and** in the repository's own
  `target/`, so it is the host's Application Control policy, not a path
  problem, and there is no flag that lifts it. The consequence for the
  milestone plan is concrete: **no `cfg(windows)` code path in this client has
  been compiled, let alone run**, and none may be described as working. They
  are listed UNVERIFIED until the operator builds on a machine without that
  policy, or M5's cross-build (`cargo check --target x86_64-pc-windows-gnu`
  from WSL, which needs a mingw-w64 linker this WSL image does not have).
- **Budgets are measured, not asserted** — [`../perf/desktop-budgets.md`](../perf/desktop-budgets.md).
  A miss is reported as a miss.

## Amendment — the Windows target compiles (2026-11-21)

The consequence above, that "no `cfg(windows)` code path in this client has been
compiled", no longer holds. `cargo check --target x86_64-pc-windows-gnu` from
WSL — with the mingw-w64 linker the earlier note said the image lacked — now
compiles all four client crates, including the whole iced/wgpu tree in
`openroom-desktop`. Full result and the one fix it needed:
[`../perf/m2-closure.md`](../perf/m2-closure.md) §4.

The fix was the crypto provider, and it belongs here because it is a decision,
not a build flag. It was refused first inside a *dependency's* build script:
`openssl-sys`, pulled by str0m's `openssl` feature (ADR-0009/0010), tried to
expand the Linux OpenSSL headers with the mingw compiler and the host has no
Windows OpenSSL. Rather than cross-build OpenSSL, `openroom-client-media` now selects
str0m's provider per platform — `openssl` on unix, unchanged, and the
Windows-native **`wincrypto`** (CNG) on Windows — so a Windows build needs no
OpenSSL headers or DLL.

What the 2026-11-21 amendment did **not** claim: as of that date a Windows
build had still never *run* — that changed on 2026-11-26 (see the next
amendment). `cargo check` buys compile-correctness of the `cfg(windows)` paths,
nothing about a window opening or audio playing, and the Application Control
block above still stands for executing a Windows binary in this venue. The
per-platform provider is `wincrypto` on Windows.

## Amendment — the Windows build runs under native MSVC (2026-11-26)

The limitation the 2026-11-21 amendment left standing — "a Windows build has
still never *run*" — no longer holds. A native MSVC venue (the Build Tools and
SDK of `docs/system-changes.md` rows 15–18, driven through `vcvars64`) built and
**executed** Windows binaries of this repository for the first time:

- `openroom-desktop.exe` (16.0 MB, `--features audio-device,camera-mf`) built for
  `x86_64-pc-windows-msvc` and answered `--version` with the
  `[audio: audio-device]` tag, so the binary that ran carried the real WASAPI
  path (`perf/raw/windows-native-2026-11-26.txt`);
- the `audio_device` example opened this host's own WASAPI output and input
  (`48000 Hz, 2 ch, F32`), played a tone with **0 underruns / 0 stalls** and read
  the microphone;
- the Media Foundation `camera_probe` opened **this host's camera** through the
  now-**asynchronous** `ReadSample` reader — `YUY2` negotiated at every size,
  samples delivered and converted.

What this does **not** claim: no meeting was joined (the grid, renderer and
in-meeting audio path stay `desktop-manual-checklist.md` rows 12–13 and 15–20 —
row 14, the WASAPI device path, did run); no camera
frame was checked against a known scene, and the host's device is slow (~8 fps)
and chosen `YUY2`, so the **NV12** path never ran; and the Application Control
block still applies to a *bare* PowerShell build script, which is why every
command goes through `vcvars64`. `windows.yml` is still dispatch-only and has
never run. The per-platform provider is `wincrypto` on Windows (the amendment
above), and this is the first real confirmation of a Windows build end to end.

## Amendment — the SFU's Windows provider is `aws-lc-rs` (2026-11-30)

"The per-platform provider is `wincrypto` on Windows" above is a statement about
the *client*, `openroom-client-media`, and it stays: that client is always the DTLS
initiator and its handshakes complete. It was never a statement about the other
end. The SFU (`crates/openroom-media`, i.e. `openroomd`) is the DTLS **responder**, and
`wincrypto`'s handshake match treats any status that is not `SEC_E_OK`/`SEC_I_*`
as a permanent `Failed` while its `handle_timeout` is a no-op, so a benign
non-handshake status wedges the responder for good: 8/8 native attempts reached
ICE `Completed` and never emitted `MediaAdded`
(`perf/raw/windows-loopback-dtls-2026-11-26.txt` §4,
`perf/raw/bwe-native-ab-2026-11-29.txt` §3). `crates/openroom-media/Cargo.toml` now
selects str0m's `aws-lc-rs` on `cfg(windows)`; unix keeps `openssl` and the
client keeps `wincrypto`.

The first responder candidate was str0m's pure-Rust `rust-crypto`. It did clear
the wedge — a diagnostic build completed DTLS on its first attempt and sustained
a ~5.7 Mbit/s publisher estimate on loopback
(`perf/raw/bwe-native-ab-2026-11-29.txt` §4) — but it is not shipped: it pulls
`crypto-bigint 0.5.5`, which carries RUSTSEC-2026-0387 (timing variability), and
the fix (`crypto-bigint` 0.7.6) cannot be adopted because `dimpl` →
`elliptic-curve 0.13` pins `crypto-bigint ^0.5`. `cargo deny --workspace check`
and `cargo audit` therefore fail on it, and `deny.toml` forbids ignoring a
fixable vulnerability. `aws-lc-rs` is str0m's own default backend, is
advisory-clean, and completes DTLS as the responder: on the native `openroomd.exe` it
runs `web/e2e/screen.spec.ts` **7/7**, the share-and-decode and the
late-join/re-share survival test included. It is not pure Rust — `aws-lc-sys`
compiles from source with cmake and a C toolchain (the host's Visual Studio Build
Tools provide one) — but it links statically, so no Windows build needs OpenSSL
headers or a DLL.