# Desktop client — non-Rust dependencies, inventoried

"Pure Rust" in this project means **our own code is Rust**. The desktop client
will link native libraries that are not Rust; this file is the complete list, kept
honest as the client grows. Rules:

- **No GPL, no x264, no bundled ffmpeg.** Ever, in any build.
- Every entry names its licence, why it is needed, and the Rust alternative that
  was considered — including "none that works", which is a legitimate answer.
- An entry marked *planned* has not been linked yet; its licence is taken from the
  project's own licence file, not from memory, before it is added.

## The client's native dependencies, as measured (M0)

Measured, not assumed: `ldd` on the release binary
(`openroom-target/release/openroom-desktop`, 17 MB, commit at M0) lists **only**

```
libc.so.6   libm.so.6   libgcc_s.so.1   linux-vdso.so.1   ld-linux-x86-64.so.2
```

Everything native is loaded through `dlopen` at runtime by `winit` (`x11-dl`,
`wayland-sys` with its `dlopen` feature) and by `wgpu` (EGL / Vulkan loaders).
The practical consequences, both worth stating before the table:

- **No `-dev` packages are needed to build.** The first iced build on this
  machine succeeded with no `pkg-config`, no `libxkbcommon-dev`, no
  `libwayland-dev`, no `libgl1-mesa-dev` installed (`cargo build --release -p
  openroom-desktop`, 78 s). A build that "needs apt" on another distro is a
  distribution problem, not a source one.
- **The runtime needs them present, or the window does not open.** On WSLg they
  are part of the image. These are the libraries actually loaded at startup,
  and what they are for:

| Library | Licence | Why | Rust alternative considered |
|---|---|---|---|
| `libwayland-client` | MIT | the surface on WSLg (`WAYLAND_DISPLAY=wayland-0`); `winit`'s Wayland backend | none practical: the compositor hands over a protocol socket and an xkb keymap; every toolkit links or dlopens it |
| `libxkbcommon` | MIT | keyboard layout and state — without it there is no text input on Linux | none practical, same reason |
| `libX11` / `libxcb` | MIT | the X11 fallback path `winit` builds unconditionally | `x11rb` (pure Rust) exists, but `winit` uses its own bindings |
| `libEGL`, `libvulkan` (loaders) | MIT / Apache-2.0 | `wgpu` reaches the driver through them | `tiny-skia`, the pure-Rust CPU rasteriser iced already ships as its fallback — no GPU path for 25 video tiles, so it is the fallback, not the plan |
| Mesa (`dzn`/Dozen, Zink) | MIT | the driver WSLg presents; a system component, not shipped with the app | — |

Font rasterising is **not** on this list: iced 0.14 uses `cosmic-text` /
`cryoglyph` in pure Rust and does not link `fontconfig` or `freetype`. The
earlier draft of this table guessed that it would; `ldd` says otherwise, which
is why the table is now measured.

## Linked since M0

| Library | Licence | Why | How it is linked | Rust alternative considered |
|---|---|---|---|---|
| `openssl` (via `str0m`) | Apache-2.0 | DTLS-SRTP in the media client | dynamic, through `str0m`'s `openssl` feature | `str0m`'s pure-Rust crypto backend (`ring`). Not taken: the server already links OpenSSL (ADR-0012's rustls-only rule is about TLS termination, not DTLS), and two crypto stacks in one product means a failure report has to say which one. Revisit if the deployment story wants OpenSSL gone |
| `openh264` (OpenH264 2.6.0 source, built by `openh264-sys2`) | BSD-2-Clause (Cisco) | software H.264 decode (M2) and encode (M3) | **static**: `cc` compiles the vendored C at build time into four archives (`openh264_decoder` 2.8 MB, `openh264_encoder` 4.4 MB, `common` 0.7 MB, `processing` 0.9 MB, debug sizes). No `pkg-config`, no system package, and nothing extra in `ldd` | Rust H.264 decoders are incomplete (no reference-frame management at the profile the SFU negotiates); "none that works" was the M0 answer and is still the M2 answer |
| `libasound` (ALSA) via `cpal` 0.18.2 | **LGPL-2.1+** (libasound); `cpal` is MIT | the real speaker and microphone behind `playback::Playback` and `playback::AudioCapture` (M2 item 2) | dynamic, through `cpal`'s ALSA host, and **only** with `--features audio-device` — off by default, so the shipped default and every gate build link no ALSA at all. Build-time needs `libasound2-dev` + `pkg-config`. Moved out of *Planned* on 2026-11-21 | none: ALSA, PipeWire and WASAPI are OS interfaces reachable only through their own APIs, so there is nothing to reimplement — the only choice is which wrapper. Reasoning and the licence trade in [ADR-0026](adr/0026-audio-out-mixer-now-device-later.md) |

The licence above is read from the crate's own `Cargo.toml`
(`license = "BSD-2-Clause"`), not from memory. The static archive is why the
`ldd` list at the top of this file still looks the same on a machine that
decodes: a static library adds no shared object. Since the meeting screen runs
the receive pipeline (`openroom-desktop::media` → `openroom-client-media::pipeline`), the
app calls `OpenH264::new` on the first video access unit, so the linker now keeps
the decoder's objects in the binary instead of dropping them.

## Pure-Rust audio dependencies (no native code)

Two meeting-audio dependencies in the tree are Rust-only, so they add nothing to
the native tables above. They are recorded here so their licence and source
decisions are visible rather than implied: `nnnoiseless` from Track 1A, and
`sonora` from Track 1B (`OPENROOM_AEC=aec3`, the shipped default since 2026-11-27).

| Crate | Licence | Why | Rust source and build cost |
|---|---|---|---|
| `nnnoiseless` 0.5.2, `default-features = false` | BSD-3-Clause | noise suppression on the microphone's send path (`OPENROOM_NS`), used by `crates/openroom-client-media/src/ns.rs` | **no `build.rs`, no `cc`, no `bindgen`, no system package.** Its non-dev dependency tree is Rust (`easyfft` → `rustfft`/`realfft`, `parking_lot`/`generic_singleton`, `once_cell`). Denoises 48 kHz in 480-sample frames — the 10 ms capture period this client already uses. `default-features = false` drops the crate's `bin` CLI and its `dasp` resampling helpers. The crate itself carries **one compiled `unsafe`** (RNN byte handling, its `src/rnn.rs`); its nine `unsafe extern "C"` sit behind `capi`/`cargo_c` and are **not** compiled here. This repository adds **0 `unsafe`** in `ns.rs`/`fade.rs`. |
| `sonora` 0.3.0 | BSD-3-Clause | echo cancellation (AEC3) on the microphone's send path, the **shipped default** since the Track 1B acceptance (2026-11-27); `OPENROOM_AEC=off`/`headset-only` opts back to `NoCanceller` (`crates/openroom-client-media/src/aec3.rs`, selected in `crates/openroom-desktop/src/media.rs`) | **no `build.rs`, no `cc`, no `bindgen`, no system package.** Licence read from the crate's own `Cargo.toml`; `cargo tree -e normal -p sonora@0.3.0` measures a **22-crate** normal closure. `unsafe` audited as source lines containing the `unsafe` keyword / of which `unsafe fn`, across each crate's `src`: `sonora` 18 / 4; `sonora-aec3` 25 / 11; `sonora-agc2` 0 / 0; `sonora-common-audio` 0 / 0; `sonora-ns` 0 / 0; `sonora-simd` 136 / 42; `sonora-fft` 42 / 12 — the bulk is `sonora-simd`'s SIMD intrinsics. This repository adds **0 `unsafe`** in `aec3.rs`. Shipped by default since the Track 1B acceptance (2026-11-27); `OPENROOM_AEC=off`/`headset-only` opts back to `NoCanceller`. |

A third Rust-only audio dependency, `opus-pure` 0.2.3, is documented under
*Decided against linking* and in the M3 pre-flight table below.

## Planned, with the decision milestone

| Library | Licence | Why | Rust alternative considered | When |
|---|---|---|---|---|
| `libva` (VA-API) | MIT | hardware decode on Linux | — (it *is* the hardware path) | M2 |
| Media Foundation (OS) | Windows component | hardware decode/encode on Windows | — | M2 |
| `v4l2` (kernel UAPI) | kernel headers, syscalls only | camera capture on Linux | `nokhwa` wraps the same ioctls | M3 — **decided: no binding crate.** `crates/openroom-client-media/src/camera_v4l.rs` calls `open`/`ioctl`/`mmap` through `libc`; see the M3 pre-flight row below for why |
| `webrtc-audio-processing` (AEC3) | BSD-3 | echo cancellation | SpeexDSP (BSD-3, weaker); **decided: not taken** — the M3 measurement first chose a pure-Rust NLMS canceller (`crates/openroom-client-media/src/aec.rs`). AEC now *does* have a path that needs no package: the pure-Rust `sonora` 0.3.0 AEC3 behind `OPENROOM_AEC=aec3` (`crates/openroom-client-media/src/aec3.rs`), now the shipped default since the Track 1B acceptance (2026-11-27). The C++ `webrtc-audio-processing` itself is still not taken ([ADR-0030](adr/0030-m3-codecs-and-send-path-budget.md)) | M3 |
| OS trust store (via `rustls-native-certs`) | OS | system roots for TLS | pin one CA and ignore the system — rejected: breaks every real deployment | M1 |

One entry in this table is a *different kind* of dependency from the rest. The
codec rows can be replaced by Rust because a codec is an algorithm with a
specification — that is what [ADR-0025](adr/0025-opus-in-rust-not-libopus.md)
did for Opus. The audio **output device** cannot: ALSA, PipeWire and WASAPI are
OS interfaces reachable only through their own APIs, so there is nothing to
reimplement, and the only choice is which wrapper.

That row was *Planned* for the reason [ADR-0026](adr/0026-audio-out-mixer-now-device-later.md)
recorded — this machine had no card, no `libasound`, and no root to get either —
and because `libasound`'s LGPL-2.1+ is more restrictive than anything else in this
file and deserves a deliberate decision rather than a reflexive one. **It was
linked on 2026-11-21, behind a default-off feature**, and that is how the licence
question was answered rather than dodged: a build that must not carry LGPL does
not enable `audio-device`, and the default build's dependency graph is unchanged.
The device itself (WSLg's PulseAudio, through `cpal`'s ALSA host) is still
reachable only on Linux; the Windows adapter is M3 and UNVERIFIED.

## Decided against linking

| Library | Licence | Why it was planned | The re-check, and what was chosen instead |
|---|---|---|---|
| `libopus` (via `audiopus`) | BSD-3 | Opus decode/encode for the meeting audio | The M0 note was "no mature pure-Rust Opus decoder; re-check before linking" — and the re-check found one. `opus-pure` 0.2.3 is a complete Opus codec (SILK, CELT, hybrid; every frame size and rate) in Rust: no C, no `build.rs`, no FFI, and an **empty** `[dependencies]`, so it adds no system package and no `pkg-config` step. Licence BSD-3-Clause, read from the crate's own `Cargo.toml` — the same class as libopus's, so §"no GPL" is unaffected. It holds itself byte-exact against libopus 1.6.1 where the format allows by its own tests; the price is decode speed (0.84–1.02× libopus by its own measurement), which the M2 gate will check rather than assume. Decided in [ADR-0025](adr/0025-opus-in-rust-not-libopus.md) |

## M3 pre-flight — what each send-path candidate costs at build time

Measured 2026-11-23, on this host, with **nothing installed** (a throwaway crate
in `~`, read-only against the repo). The M3 directive asks for the non-Rust
dependency list; this is the part of it that decides whether the operator has to
install anything, and every row was built, not read. The host's toolchain, as
probed: `cc`/`g++`/`make`/`pkg-config` present; `autoconf`, `automake`, `libtool`,
`m4`, `clang`, `nasm`, `cmake`, `meson`, `ninja` absent.

| Candidate crate | For | Build-time cost, measured |
|---|---|---|
| `openh264` 0.9, `default-features = false, features = ["source"]` | H.264 encode (M3) and decode (M2) | **no system package.** `openh264-sys2` compiles Cisco's C++ from source with `cc`, and its assembly step uses the vendored `nasm_rs` rather than a system `nasm`. Built green here with only `build-essential` (already installed). **MSVC:** the same crate was built for `x86_64-pc-windows-msvc` on 2026-11-25 (dependency-only throwaway crate, `cargo +1.100.0-x86_64-pc-windows-msvc build --target x86_64-pc-windows-msvc` under `vcvars64`); `openh264-sys2` compiled from source and the probe finished **rc 0** ([`perf/raw/msvc-openh264-probe-2026-11-25.txt`](perf/raw/msvc-openh264-probe-2026-11-25.txt)) with only the MSVC `cl.exe`/`link.exe` (VS 2022 Build Tools, `system-changes.md` row 16), the Windows SDK (row 17) and the vendored `nasm_rs` — **no system `nasm`, no `pkg-config`, no `-dev` package**; `build.rs` handles `TargetEnv::Msvc`. |
| `opus-pure` 0.2.3 | Opus encode (M3) and decode (M2) | **no system package, no `build.rs`, no FFI, empty `[dependencies]`.** Already decided and linked ([ADR-0025](adr/0025-opus-in-rust-not-libopus.md)); listed for completeness. |
| `webrtc-audio-processing` 0.3.3 (`webrtc-audio-processing-sys` 0.3.2) | echo cancellation (AEC3), the M3 decision by measurement | **a system package either way.** Without `bundled` it probes `pkg-config` for `webrtc-audio-processing` and needs `libwebrtc-audio-processing-dev`. With `bundled` it statically compiles the vendored C++ and needs the autotools chain plus `libclang` (bindgen); it failed here with `autotools` absent. Neither path builds on this host today. **Not taken:** the measurement chose the pure-Rust `Nlms` canceller instead — behind `OPENROOM_AEC=nlms` — with the pure-Rust `sonora` AEC3 now the *default* (`OPENROOM_AEC`, Track 1B acceptance 2026-11-27), and headset-only under `OPENROOM_AEC=off`/`headset-only` ([ADR-0030](adr/0030-m3-codecs-and-send-path-budget.md)). |
| `nokhwa` 0.10 (`input-native`) / `v4l` 0.14 | camera capture adapter, compile-checked only | **a system package, and that cost was decisive: not used.** Both reach `v4l2-sys-mit` 0.3.0, whose `build.rs` runs `bindgen` unconditionally — it ships no pregenerated bindings and has no feature that skips generation — so it needs `libclang.so` (`libclang-dev`), and this host has **no sudo** to install it (`docs/system-changes.md` row 8). The other branch the pre-flight named was taken: a hand-written ioctl binding over `libc` (`crates/openroom-client-media/src/camera_v4l.rs`), **no package at all**. The risk of hand-written FFI — a struct layout the kernel disagrees with, silently — is closed by measuring `<linux/videodev2.h>` on the machine and asserting every size, offset and derived ioctl number at compile time (`docs/perf/raw/m3-v4l2-abi-2026-11-23.txt`). |
| `windows` 0.62.2 (`Win32_Media_MediaFoundation`, `Win32_Media_Audio`, `Win32_System_Com`, `Win32_System_Com_StructuredStorage`, `Win32_System_Variant`, `Win32_Foundation`, `Graphics_Capture`, `Graphics_DirectX_Direct3D11`, `Win32_Graphics_Direct3D11`, `Win32_System_WinRT_Graphics_Capture`) | camera, screen and system-audio capture adapters on Windows | **no system package.** The crate is a Rust projection of the SDK headers - no `bindgen` step, no `libclang` - and Media Foundation, Windows Graphics Capture, D3D11 and WASAPI are parts of Windows, so nothing is installed or shipped. Windows target only, behind `--features camera-mf` / `screen-wgc` / `audio-device`. Each is compile-checked; `camera_mf` opened this host's camera on 2026-11-26, `screen_wgc` opened its primary display on 2026-12-02 ([receipt](perf/raw/screen-wgc-2026-12-02.txt)), and the system-audio backend (`loopback_win.rs`, WASAPI process loopback behind `audio-device`) type-checks on the MSVC Windows host. |

Two candidates the directive names are unchanged by this: Opus stays `opus-pure`
(no `libopus`, no `-dev`), and H.264 needs nothing installed. Of the two that
would have dragged in a system package, **neither is taken**: the camera adapter no
longer needs one — the Linux side is a hand-written UAPI binding plus, since
W2-L7, a `dlopen` PipeWire client (`camera_pipewire.rs`, also no crate and no
package), the Linux screen share is the XDG Desktop Portal spoken over a
hand-rolled D-Bus socket plus its own `dlopen` PipeWire client
(`screen_dbus.rs`, `screen_pipewire.rs`, since W2-L8 - again no crate and no
package: `zbus`/`ashpd` stay absent and `dbus`/`libdbus-sys` would need a `-dev`
package this host cannot install), and the Windows side is an OS component plus a
header projection - and
the echo canceller is the
pure-Rust `Nlms`, chosen by the Step 3 measurement
([ADR-0030](adr/0030-m3-codecs-and-send-path-budget.md)). **The send path therefore
adds no non-Rust dependency and no system package**, so nothing is asked of the
operator.

## Unmaintained crates in the tree, and what we decided

Two RustSec advisories are ignored in `deny.toml`, both of the "unmaintained,
no CVE" kind. Recorded here because the ingest decision is a dependency
decision, and the second one does ship:

| Crate | Brought in by | Compiled on our targets | Decision |
|---|---|---|---|
| `paste` | `metal` → `wgpu-hal` → `wgpu` | **no** — `metal` is wgpu's Apple backend | ignore: no object code in the Linux/Windows builds |
| `ttf-parser` | `fontdb` → `cosmic-text` → `cryoglyph` | **yes** — it parses the fonts iced lays out | ignore: parses only the font this application embeds, never a downloaded one, so the untrusted-input surface is absent |

The alternative to the second entry is not "a different parser" but a different
text stack, which iced does not offer. Both entries carry the same retirement
condition in `deny.toml`: the upstream tree moving off the crate. Neither is a
licence question — `ttf-parser` is MIT/Apache-2.0 and `paste` MIT — so the
licence allow-list is unaffected.

## One iced feature deliberately not enabled

`iced`'s default features are used **minus `linux-theme-detection`**. That
feature pulls `mundy` → `zbus` → `zvariant` → `zvariant_derive` and
`zbus_names`: four crates with "unmaintained, no safe upgrade" advisories,
compiled into every Linux build, in exchange for asking the desktop portal
whether the system prefers light or dark. This application answers that from
its own token table (`crates/openroom-desktop/src/theme.rs`, `PREFERRED_MODE`), so
the feature buys nothing. `cargo deny` confirms the tree is gone from
`Cargo.lock` and the desktop build still succeeds. Revisit if system-theme
following is wanted *and* the zbus tree has moved on.

## Deliberately absent

| Not used | Why |
|---|---|
| Tauri / `wry` / WebView2 / WebKitGTK | the decision excludes a web runtime: the UI is not HTML |
| ffmpeg (any build) | bundling it drags in GPL components and a large surface; codecs are per-trait backends instead |
| x264 | GPL |
| `libwebrtc` | the media plane is `str0m` (Rust); AEC is the one piece that may need a C++ library, and only that piece |
| Electron/Node | — |

## Keeping this honest

`cargo deny` (gate step) covers the Rust side. The native side is covered by this
file plus a packaging review at M6: the installer's dependency list is checked
against this table, and an entry that is not here is a bug. Anything that turns
out to be linked but unlisted is reported as a defect, not quietly added.