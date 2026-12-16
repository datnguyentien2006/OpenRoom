# Rust inventory — measured, not claimed

Every number below is produced by a command in §7, run on the tree at the commit
that added this file. Nothing here is an estimate. If a number and the code
disagree, the code is right and this file is a bug.

The point of the file is to make one sentence defensible and to stop any stronger
sentence from being written. That sentence is in §6.

## 1. The backend is six Rust crates

| Crate | Role | Rust lines in `src/` | Rust lines in `tests/`+`benches/` | Total |
|---|---|---:|---:|---:|
| `openroom-domain` | rooms, seats, identity, display names — no I/O | 2 562 | 0 | 2 562 |
| `openroom-app` | use-cases, auth, session cookie, ports | 3 279 | 0 | 3 279 |
| `openroom-media` | str0m SFU: RTP fan-out, seats, RTCP | 1 883 | 712 | 2 595 |
| `openroom-http` | axum router, API, WebSocket signalling | 1 977 | 1 198 | 3 175 |
| `openroomd` | the binary: config, TLS, wiring | 535 | 856 | 1 391 |
| `openroom-proto` | the wire: REST bodies and socket messages, shared with the clients ([ADR-0023](adr/0023-native-desktop-client.md)) | 270 | 143 | 413 |
| **total** | | **10 506** | **2 909** | **13 415** |

28 `.rs` files. `openroom-domain` and `openroom-app` keep their tests in `#[cfg(test)]`
modules inside `src/`, which is why their `tests/` column is zero rather than
missing.

### The desktop client: three more crates, counted separately

They are not backend code and are not part of the "backend is Rust" claim; they
are measured here so the file stays a measurement rather than a memory.

| Crate | Role | `src/` | `tests/` | Total |
|---|---|---:|---:|---:|
| `openroom-client-core` | join state machine, room-ID rules, signalling over injected transports | 658 | 354 | 1 012 |
| `openroom-client-media` | I420 frame, capture/playback traits, synthetic source | 420 | 0 | 420 |
| `openroom-desktop` | the iced app: window, theme tokens | 288 | 0 | 288 |
| **total** | | **1 366** | **354** | **1 720** |

12 `.rs` files. The client's screens, grid and media path are M1–M3; these are
the M0 foundations only.

## 2. Non-Rust source inside the crates: none

`find crates -type f ! -name '*.rs'` returns exactly nine files, all of them
manifests:

```
crates/openroom-app/Cargo.toml         crates/openroom-client-core/Cargo.toml
crates/openroom-domain/Cargo.toml      crates/openroom-client-media/Cargo.toml
crates/openroom-http/Cargo.toml        crates/openroom-desktop/Cargo.toml
crates/openroom-media/Cargo.toml       crates/openroom-proto/Cargo.toml
crates/openroomd/Cargo.toml
```

No C, no C++, no assembly, no build script of our own. The only thing in a
product crate that is not Rust is the dependency list that says which crates to
link.

## 3. Dependencies that carry native code

The product lock has 527 packages (the iced tree for the desktop client is most
of the growth: 226 → 486 at ADR-0023, then 486 → 527 as M2/M3 added the desktop
media path). Six of them involve machine code that is not Rust, and each has a
reason:

| Package | Version | Why it is in the tree | What it compiles / links |
|---|---|---|---|
| `openssl` + `openssl-sys` | 0.10.82 / 0.9.118 | `str0m`'s `openssl` feature: the DTLS-SRTP handshake for WebRTC media | **Links the system OpenSSL**, dynamically — `ldd` on the release `openroomd` shows `libssl.so.3` and `libcrypto.so.3`. Not vendored, not built from source. `openssl-sys`'s `build.rs` runs `cc` only to compile a small feature probe. |
| `ring` | 0.17.14 | rustls' crypto provider (`axum-server`'s `tls-rustls-ring`) — TLS for the HTTP side | `build.rs` compiles ring's own C and per-arch assembly with `cc`. (OpenH264's C++, below, is the other native code built from source.) |
| `cc` | 1.x | build-time tool for the two above | Nothing is shipped; it is a compiler driver. |
| `libc` | 0.2.191 | `tokio`, `socket2` | Bindings only — declares `extern "C"` symbols, compiles no code. |
| `windows-sys` | 0.6x | Windows-only target gate | Bindings only, and not compiled on Linux. |
| `openh264-sys2` | 0.9.10 | `openh264` 0.9: the desktop client's software H.264 codec (M2 decode, M3 encode) | **Compiles Cisco's OpenH264 C++ from the vendored source with `cc` and links four static archives**; its assembly step uses the crate's own vendored `nasm-rs`, not a system `nasm`. Licence **BSD-2-Clause** (read from the crate's `Cargo.toml`). Measured in [`desktop-rust-inventory.md`](desktop-rust-inventory.md). |

Two more appear in `Cargo.lock` but are **not** in the Linux build:
`wasm-bindgen` / `js-sys` / `web-sys` / `wit-bindgen` are target-gated to
`wasm32` by `getrandom`'s JS backend. `cargo tree -i wasm-bindgen` prints
"nothing to print", so no wasm reaches the product binary.

The Track 1A audio path adds a dependency that does **not** join this table:
`nnnoiseless` 0.5.2 (`license = "BSD-3-Clause"`, from the crate's own metadata),
the pure-Rust RNNoise port behind the desktop client's `OPENROOM_NS` suppressor
(`crates/openroom-client-media/src/ns.rs`). It has no `build.rs`, runs no
`cc`/`bindgen`, and needs no system package. With `default-features = false` —
which drops the crate's `bin` CLI and its `dasp` resampling helpers — its only
non-dev dependencies are Rust (`easyfft`, which pulls `rustfft`/`realfft`; the
`parking_lot`/`generic_singleton` tree; `once_cell`). It denoises 48 kHz audio in
480-sample frames, the 10 ms capture period this client already uses, which is
why it was chosen over a hand-written gate
([`feature-roadmap.md`](feature-roadmap.md) §Track 1). No C, no C++.

The Track 1B audio path adds a second such dependency: `sonora` 0.3.0
(`license = "BSD-3-Clause"`, from the crate's own `Cargo.toml`), the pure-Rust
AEC3 port behind the desktop client's `OPENROOM_AEC=aec3`
(`crates/openroom-client-media/src/aec3.rs`, selected at the app layer in
`crates/openroom-desktop/src/media.rs`). Like `nnnoiseless` it is pure Rust — **no
`build.rs`, no `cc`, no `bindgen`, no system package** — and the command
`cargo tree -e normal -p sonora@0.3.0` measures a 22-crate normal closure. It is
the shipped default since the Track 1B acceptance (2026-11-27); `OPENROOM_AEC=off`/
`headset-only` opts back to the headset-only `NoCanceller`. The audited `unsafe` picture is below, counted as source lines
containing the `unsafe` keyword, of which `unsafe fn`, across the closure's
`src`: `sonora` 18 / 4; `sonora-aec3` 25 / 11; `sonora-agc2` 0 / 0;
`sonora-common-audio` 0 / 0; `sonora-ns` 0 / 0; `sonora-simd` 136 / 42;
`sonora-fft` 42 / 12. The bulk is `sonora-simd`'s SIMD intrinsics; this
repository adds 0 `unsafe` in `aec3.rs`.

### The desktop client: four `-sys` bindings, plus OpenH264 compiled from source

Its `-sys` crates are bindings only — four of them on Linux:

| Crate | What it is | Compiled by us? |
|---|---|---|
| `openssl-sys` | OpenSSL's C headers, for `str0m` | no — the *system* library is linked dynamically |
| `linux-raw-sys` | kernel UAPI constants and structs | no — bindings only |
| `wayland-sys` | the Wayland client protocol | no — bindings only; `dlopen`ed at runtime |
| `renderdoc-sys` | wgpu's optional renderdoc hook | no — bindings only, and it is not opened unless a capture is requested |

That list is **not** the whole native story. Since M2 the client also links
**`openh264-sys2` 0.9.10**, whose `build.rs` compiles Cisco's OpenH264 C++ from
the vendored source and links four **static** archives into the client binary —
so the client *does* compile and link C++ of its own now (decode in M2, encode in
M3). It is easy to miss because the name ends in `-sys2`, so a `-sys$` grep does
not match it; `cargo tree --workspace -e normal -i openh264-sys2` is the check
(measured: `openh264-sys2` → `openh264` → `openroom-client-media` → `openroom-desktop`).
Its archive sizes and licence (BSD-2-Clause, Cisco) are in
[`desktop-rust-inventory.md`](desktop-rust-inventory.md).

The measurable claim about linking is `ldd` on the release binary: it lists
`libc.so.6`, `libm.so.6`, `libgcc_s.so.1` and nothing else — and a **static**
library adds no shared object, which is exactly why OpenH264 does not appear
there. Wayland, X11, `xkbcommon`, EGL and the Vulkan loader are opened at runtime
by `winit` and `wgpu`, which is what lets the app build with no `-dev` packages
([`desktop-rust-inventory.md`](desktop-rust-inventory.md)).

The practical consequence for the **server** build: **the build machine needs
system OpenSSL 3 headers** (`libssl-dev`) and a C compiler (`cc`). It does not
need cmake, a vendored OpenSSL, or `aws-lc`.

## 4. `unsafe` in our own code

**462 occurrences, in twenty-five files** - measured with the project's usual grep
(`grep -o unsafe` counts the word, so a few prose uses in doc comments are
included; those are noted below):

```
$ grep -rl 'unsafe' crates --include='*.rs' | while read -r f; do
    echo "$(grep -o 'unsafe' "$f" | wc -l) $f"; done | sort -rn
95 crates/openroom-client-media/src/codec_mf.rs
71 crates/openroom-client-media/src/screen_pipewire.rs
63 crates/openroom-client-media/src/camera_pipewire.rs
54 crates/openroom-client-media/src/loopback_pipewire.rs
36 crates/openroom-client-media/src/camera_mf.rs
33 crates/openroom-client-media/src/screen_wgc.rs
20 crates/openroom-client-media/src/loopback_win.rs
19 crates/openroom-client-media/src/codec_vaapi.rs
14 crates/openroom-client-media/src/camera_v4l.rs
11 crates/openroom-client-media/src/record.rs
 9 crates/openroom-client-media/src/screen_dbus.rs
 8 crates/openroom-client-media/src/device.rs
 7 crates/openroom-client-media/tests/aec3_no_alloc.rs
 6 crates/openroom-desktop/src/win_timer.rs
 4 crates/openroom-client-media/src/ns.rs
 2 crates/openroom-client-media/tests/record_sigint.rs
 2 crates/openroom-client-media/examples/capture_diag.rs
 1 crates/openroom-desktop/src/gpu.rs
 1 crates/openroom-desktop/src/camera.rs
 1 crates/openroom-desktop/src/app.rs
 1 crates/openroom-desktop/src/affinity.rs
 1 crates/openroom-client-media/src/screen_portal.rs
 1 crates/openroom-client-media/src/screen_backend.rs
 1 crates/openroom-client-media/src/camera_supervisor.rs
 1 crates/openroom-client-media/src/camera_backend.rs
```

Every file in the tree that contains the keyword is listed above, and no crate
declares `#![forbid(unsafe_code)]`, so the boundary is held by measurement, not
by an attribute. Six of the one-hit files and `ns.rs` are prose (`camera.rs`'s
`unsafe impl Send` in a doc comment, `camera_supervisor.rs`'s module doc saying
the dependency and not this module carries the `unsafe`, one code comment in
`app.rs`, and the module docs of `camera_backend.rs`, `screen_backend.rs` and
`screen_portal.rs` each stating the file holds no `unsafe`), not call sites;
`affinity.rs`'s single hit is the
`SetWindowDisplayAffinity` call the hall-of-mirrors guard makes, and `gpu.rs`'s
is the `std::env::set_var` the renderer pin makes. The real occurrences come in
a small number of shapes, and each rests on one stated invariant:

| File | # | What it is | The invariant it relies on |
|---|---:|---|---|
| `camera_v4l.rs` | 14 | the V4L2 UAPI calls: `open`, `close`, `ioctl`, `mmap`, `munmap`, three `zeroed` PODs (the capability twice and the frame-size entry), the `m.offset` and `v4l2_frmsizeenum` union reads, and `from_raw_parts` over a mapped buffer | the `fd` is valid and balanced by `close`; every `ioctl` `arg` points at a `#[repr(C)]` struct whose size is **asserted** against `<linux/videodev2.h>`, so the request number encodes that same size; a mapped slice is used only while the buffer is mapped and the mapping is freed exactly once |
| `camera_pipewire.rs` | 63 | the PipeWire 0.3 client, bound at run time with `libc::dlopen`/`dlsym`: the `unsafe extern "C"` function-pointer types (the `pw_stream_events` callbacks and the loop lock/unlock), the per-symbol handle plus `transmute_copy` that turns a resolved name into its function pointer, the `pw_init`/`pw_thread_loop`/`pw_stream_new_simple` calls, and the `from_raw_parts` slices over a dequeued buffer and a `SPA_PARAM_Format` pod | the library handle is resolved once and held for the process lifetime with one deliberate `dlopen` refcount leak, so a callback can never resolve a library that was torn down; each `transmute_copy` names the exact `dlsym`ed symbol and casts it to that symbol's signature; every struct mirrors the published PipeWire 0.3 ABI and the events block is filled at `PW_VERSION_STREAM_EVENTS`; the stream is owned by the thread loop, so every app-thread call into it (`pw_stream_new_simple`/`pw_stream_connect` in `open_default`, `pw_stream_set_active`, and `Drop`'s `pw_stream_disconnect`/`pw_stream_destroy`) is made with the recursive loop lock held; `Drop` releases that lock and only then stops the loop (`pw_thread_loop_stop`, which joins), so no callback outlives the stream; a buffer slice lives only between the `process` event's dequeue and its `stream_queue`, and a pod slice only for the `param_changed` call |
| `camera_mf.rs` | 36 | the Media Foundation / COM surface: `CoInitializeEx`/`CoUninitialize`, `MFStartup`/`MFShutdown`, device enumeration, the asynchronous `ReadSample` request, and a sample's `Lock`ed bytes | the COM apartment and the MF session are balanced by RAII guards; device pointers from `MFEnumDeviceSources` are released with `CoTaskMemFree`; the `from_raw_parts` slice lives only between `Lock` and `Unlock`; attributes are typed before they are set |
| `codec_mf.rs` | 95 | the Windows Media Foundation H.264 transform surface: MFTEnumEx activation (async-unlock on the activate and on the transform), media-type negotiation (partial/output-first orders, stream-change renegotiation), IMFSample memory buffers (Lock/CopyToBuffer in and out), the IMFAsyncCallback event sink (EndGetEvent + re-arm), and an isolated D3D11 device + DXGI manager association | the COM apartment and MF session are balanced by RAII guards declared so the transform releases before MFShutdown; sample bytes are copied out under the buffer lock before Unlock, and the sink callback only completes the async request, sets atomic flags and re-arms — it never calls Process* reentrantly; the D3D11 device is created solely for the manager association and is never shared with iced_wgpu |
| `codec_vaapi.rs` | 19 | the query-only libva/libva-drm dlopen probe: the `unsafe extern "C"` VA function-pointer types, the per-symbol handle plus `transmute_copy` resolution, and the drm display/init/query calls | the library handles are resolved once into a OnceLock and never dlclosed on the success path, so no resolved symbol can outlive its library; every transmute_copy names the exact dlsymed symbol; the probe only queries profiles/entrypoints and keeps no VA state |
| `device.rs` | 8 | the lock-free SPSC `Ring` the audio callback shares (`UnsafeCell<f32>` slots, `unsafe impl Sync`), plus the Windows MMCSS realtime request: the hand-declared `avrt`/`kernel32` FFI (`AvSetMmThreadCharacteristicsW`, `AvRevertMmThreadCharacteristics`, `GetLastError`) and its two `unsafe` call blocks | one producer (the mixer thread) and one consumer (the device callback) own opposite ends; the head/tail indices are atomic, so a slot is never written and read at the same time; the MMCSS handle is stored only after a non-zero return and reverted on the thread that registered it |
| `record.rs` | 11 | the same ring shape for the recording taps, plus the process-interruption guards: the unix self-pipe FFI (`pipe`/`read`/`write`/`signal`) and the Windows `SetConsoleCtrlHandler` | the identical SPSC argument, with `T: Send` bounding what may be shared; the self-pipe handler only writes one async-signal-safe byte and the console handler is an ordinary thread context |
| `record_sigint.rs` | 2 | the unix SIGINT test's `extern "C"` `raise` declaration and call | it names only `raise`, and the test's own process is the sole signal target |
| `capture_diag.rs` | 2 | the diagnostic example's Windows-only `winmm` `timeBeginPeriod` declaration and call, so the probe drains the ring on the same 1 ms timer the product uses | the call takes a millisecond period and no pointer, is idempotent at period 1, and the whole function is an empty no-op off Windows |
| `win_timer.rs` | 6 | the `winmm` timer-resolution FFI (`timeBeginPeriod`/`timeEndPeriod`) and the `avrt` MMCSS FFI (`AvSetMmThreadCharacteristicsW`/`AvRevertMmThreadCharacteristics`), with their `unsafe` call sites | the timer pair is refcounted per process, so every `acquire` is matched by a `drop`; the MMCSS guard is reverted on the thread that registered it; the calls take no pointer the caller does not own (the `"Pro Audio"` task name is a static NUL-terminated UTF-16 array) |
| `screen_wgc.rs` | 33 | the Windows Graphics Capture surface: COM MTA `CoInitializeEx`/`CoUninitialize`, the D3D11 device and the staging texture's `Map`/`Unmap`, the free-threaded WGC frame pool, the `IGraphicsCaptureItemInterop` cast (`CreateForMonitor` and `CreateForWindow`), the WinRT device wrap, the GDI monitor reads (`EnumDisplayMonitors` with its `extern "system"` callback and `LPARAM` deref, `GetMonitorInfoW`, `MonitorFromPoint`), and the window enumeration's reads (`EnumWindows` with the same callback shape, `GetWindowRect`, the DWM frame-bounds and cloaked attributes, `GetWindowLongPtrW` for the extended style, `GetWindow` for the owner, `GetWindowThreadProcessId`, `IsWindowVisible`, `IsIconic`, and `GetWindowTextLengthW`/`GetWindowTextW`) | the COM apartment is held by an RAII guard for as long as the capture lives; every mapped texture is unmapped on the same thread before its frame is closed, because an unclosed frame pins a pool buffer; each enumeration callback's `LPARAM` is the address of a live `Vec` the caller owns, which outlives the call and is not touched elsewhere meanwhile; every window fact is one read whose failure leaves the field at the value that keeps the window out of the picker, so an unmeasurable window is never offered |
| `screen_pipewire.rs` | 71 | the Linux screen leaf on the portal's PipeWire fd, bound at run time with `libc::dlopen`/`dlsym`: the `unsafe extern "C"` callback and client-call function-pointer types, the `dlsym` handle and `transmute_copy` per resolved symbol, the `pw_thread_loop`/`pw_context`/`pw_stream` calls in `open_from_portal` and `release`, the `process` callback's dequeue/queue and its `spa_buffer`/`SpaData`/`SpaChunk` reads, and the `SPA_PARAM_Format` pod slice | the library handle is resolved once and held for the process lifetime with the same deliberate `dlopen` refcount leak the camera uses, so a callback can never resolve a library that was torn down; each `transmute_copy` names the exact `dlsym`ed symbol and casts it to that symbol's published signature; every struct mirrors the PipeWire 0.3.85 ABI and the pod offsets the parser reads are pinned by tests; `pw_stream_new`/`pw_stream_add_listener`/`pw_stream_connect` are made with the recursive loop lock held, and `Drop` releases that lock and only then stops the loop (`pw_thread_loop_stop`, which joins), so no callback outlives the stream; a buffer is dequeued and queued on the same thread with no callback between, so its slice cannot alias; the portal fd is handed to `pw_context_connect_fd` and owned by PipeWire from then on, so this file never closes it |
| `screen_dbus.rs` | 9 | the session-bus socket and its `SCM_RIGHTS` half: the two `close` calls inside `Connection::close` (the received-fd queue and the pending messages' fds, reached from `Drop` including after a failed connect), `getuid` for the SASL `EXTERNAL` payload, `CMSG_SPACE`, a zeroed `msghdr`, `recvmsg`, and the control-message walk that copies received descriptors out | each `close` releases a descriptor this connection owns, once, and `close`/`Drop` also close every descriptor still queued in the connection; `getuid` takes no argument and cannot fail; the control buffer is sized by `CMSG_SPACE(MAX_FDS * sizeof(c_int))`, and every `cmsghdr` is bounds-checked against the length `recvmsg` reported before its payload is read; a descriptor is copied out into the connection's own queue and only the portal's PipeWire fd is ever handed to a caller, which the leaf gives to `pw_context_connect_fd` |
| `loopback_win.rs` | 20 | the WASAPI process-loopback surface: `CoInitializeEx`/`CoUninitialize`, the hand-built `VT_BLOB` `PROPVARIANT` in `ActivateAudioInterfaceAsync` and its `GetActivateResult`, `GetMixFormat` and the `WAVEFORMATEX`/`WAVEFORMATEXTENSIBLE` field reads, the `IAudioClient` `Initialize`/`GetService`/`Start`/`Stop`, and the `IAudioCaptureClient` `GetNextPacketSize`/`GetBuffer`/`ReleaseBuffer` loop | the COM apartment is balanced by an RAII guard on the same thread; the activation blob points at a stack `params` that outlives the call (the API copies it, and the `windows` `PROPVARIANT` has no `Drop`); the mix format is freed with `CoTaskMemFree` exactly once on every path; every `GetBuffer` is paired with one `ReleaseBuffer`; the two `from_raw_parts` slices live only between `GetBuffer` and `ReleaseBuffer` |
| `loopback_pipewire.rs` | 54 | the Linux system-audio leaf, bound at run time with `libc::dlopen`/`dlsym` on the same shape `camera_pipewire.rs` uses: the `unsafe extern "C"` callback and function-pointer types, the `dlsym` handle and `transmute_copy` per resolved symbol, the `pw_init`/`pw_thread_loop`/`pw_stream_new_simple`/`pw_stream_connect` calls, the `param_changed` `SPA_PARAM_Format` pod slice, and the `process` callback's dequeue/queue and `spa_buffer`/`SpaData`/`SpaChunk` reads | the library handle is resolved once and held for the process lifetime with the same deliberate `dlopen` refcount leak the camera and screen leaves use, so a callback can never resolve a torn-down library; each `transmute_copy` names the exact `dlsym`ed symbol and casts it to that symbol's published signature; every struct mirrors the PipeWire 0.3 ABI and the pod shapes the builder/parser use are pinned by tests in the ungated `spa_audio.rs`; the stream is opened without `PW_STREAM_FLAG_RT_PROCESS`, so `param_changed`, `state_changed` and `process` all dispatch on the one loop thread and the three non-atomic `UnsafeCell` members are never touched from two threads; `pw_stream_new_simple`/`pw_stream_connect` are made with the recursive loop lock held, and teardown releases that lock and only then stops the loop (`pw_thread_loop_stop`, which joins), so no callback outlives the stream; a buffer is dequeued and queued on the same thread and its slice is clamped to the buffer's `maxsize` |
| `aec3_no_alloc.rs` | 7 | the test's counting `GlobalAlloc` (`alloc`/`dealloc`/`realloc` and the `System` calls inside them), so the test can prove AEC3 allocates nothing on the audio path | each method forwards to `System` with the caller's own layout and pointer unchanged; `alloc` and `realloc` bump a counter and `dealloc` does not (frees are not counted), and the counters are `thread_local!` `Cell`s, so a test on another thread cannot interfere |
| `camera_backend.rs` | 1 | prose only: the module doc stating this orchestrator file holds no `unsafe` (the two adapters it chooses between own the syscalls and the client-library calls) | nothing to prove: there is no call site, the grep counts the word |
| `screen_backend.rs` | 1 | prose only: the module doc stating this chooser file holds no `unsafe` (the leaf owns the client-library calls and `screen_portal` owns the wire) | nothing to prove: there is no call site, the grep counts the word |
| `screen_portal.rs` | 1 | prose only: the module doc stating this file holds no `unsafe` (the socket and `SCM_RIGHTS` live in `screen_dbus`, the client-library calls in `screen_pipewire`) | nothing to prove: there is no call site, the grep counts the word |
| `ns.rs` | 4 | prose only: the module doc saying the dependency carries the `unsafe`, not this module | nothing to prove: there is no call site, the grep counts the word |

The camera files are the additions: `camera_v4l` and `camera_mf` from Step 2,
plus the W2-L7 `camera_pipewire` (the PipeWire client) and `camera_backend` (the
PipeWire-preferred orchestrator);
`device.rs` and `record.rs` predate them (M2), with `record.rs`'s count grown by
the crossing guards and `device.rs`'s and `win_timer.rs`'s by the Windows MMCSS
request. `win_timer.rs` is the Windows-port addition: its FFI is Windows-only,
but the module itself compiles on every platform and supplies a no-op / `None`
implementation elsewhere (`main.rs` declares `mod win_timer;` unconditionally).
`capture_diag.rs` is the diagnostic example added with the Windows audio round.
`screen_wgc.rs` is the SH12 display-capture addition: the monitor picker added
four GDI sites to it (the enumeration callback, the deref inside it, and the
`EnumDisplayMonitors` / `GetMonitorInfoW` calls), and the window picker added
fourteen more (the `EnumWindows` callback and its deref, the DWM frame-bounds and
cloaked reads, the `GetWindowRect` fallback, the extended-style and owner reads,
the title and process-id reads, and `CreateForWindow`); the file's remaining one
is the item factory split across the monitor and window arms, which makes
`CreateForMonitor` two call sites where it used to be one. That is 18 to 33.
`loopback_win.rs` is the W2-L6 system-audio addition: its twenty sites are the
WASAPI process-loopback surface - activation, the mix-format read and the
capture loop. `loopback_pipewire.rs` is the W2-L9 Linux system-audio
addition: its fifty-four sites are the same run-time binding shape, on the
default sink's monitor - the callback and function-pointer types, the `dlsym`
handle and `transmute_copy` per resolved symbol, the thread-loop and stream
calls, the `SPA_PARAM_Format` pod slice, and the buffer read in the `process`
callback. Its companions `spa_audio.rs` (the SPA pod builder/parser and the PCM
decoder) and `audio_linux.rs` (the ALSA device filter) add **no `unsafe`** - both
are pure arithmetic over bytes and names. `camera_pipewire.rs` is the W2-L7 PipeWire addition: its sixty-three
sites are the run-time binding - the callback and lock function-pointer types
the client's symbols are cast to, the `dlsym` handle and `transmute_copy` per
resolved symbol, the thread-loop and stream calls, and the buffer and pod reads
in the callbacks. `screen_pipewire.rs` is the W2-L8 Linux-screen addition: its
seventy-one sites are the same run-time binding shape, on the fd the portal
hands over - the callback and client-call function-pointer types, the `dlsym`
handle and `transmute_copy` per resolved symbol, the thread-loop, context and
stream calls, the buffer read in the `process` callback, and the
`SPA_PARAM_Format` pod slice; `screen_dbus.rs`'s nine are the socket half - two
`close` calls, `getuid`, `CMSG_SPACE`, the zeroed `msghdr`, `recvmsg`, and the
control-message walk that copies received descriptors out.
`camera_backend.rs`, `screen_backend.rs` and `screen_portal.rs` each carry one
prose hit: their module docs state the file holds no `unsafe`.
`gpu.rs`'s single hit is the `std::env::set_var` renderer pin.
`aec3_no_alloc.rs` is the M3 AEC test's allocator; `ns.rs`'s four are prose.
The `libc`, `ring`,
`windows` and
`openh264` dependencies use `unsafe` internally, as any FFI must; that is §3, not
this section.

The Track 1A audio files are the same case. `crates/openroom-client-media/src/ns.rs`
(the suppressor) and `fade.rs` (the mic-open ramp) are pure Rust over the
pure-Rust `nnnoiseless` crate and add **no `unsafe` of this repository's own**;
`send.rs`, which carries the suppressor, gains none either. The dependency is not
literally unsafe-free, and the distinction is the honest one: with
`default-features = false` it compiles **exactly one** `unsafe` block — the RNN
byte handling at `nnnoiseless`'s `src/rnn.rs` (`std::slice::from_raw_parts`) — and
its nine `unsafe extern "C"` in `src/capi.rs` sit behind the `capi`/`cargo_c`
features the client does not enable, so they are never compiled. Like the four
dependencies above, that one block is dependency-internal and belongs to §3, not
to this section's count.

## 5. Node and TypeScript live in two places

| Location | Lines | What it is |
|---|---:|---|
| `web/src/` | 6 810 (32 `.ts` + 5 `.css`) | The browser UI: screens, components, media capture, signalling. The only code that runs in a browser. |
| `web/e2e/` + `web/*.config.ts` | 8 108 | Playwright gates: e2e behaviour, parity screenshots, axe audit — test code, shipped nowhere. |
| `scripts/` | — | `*.ps1` / `*.sh` entry points, plus two Python helpers (`clean-room-audit.py`, `gen-vi-review.py`) that scan the tree. No product code. |

`web/node_modules/` is a local install and is gitignored; nothing from it is
tracked. The built `web/dist/` is generated by `esbuild` and is not tracked
either.

Nothing under `crates/` contains or imports JavaScript or TypeScript. The Node
toolchain builds the browser bundle; it never builds the server.

## 6. The precise claim

What the project may say, and now does say in
[`../README.md`](../README.md) and
[`architecture.md`](architecture.md):

> **Our backend code is Rust** — six crates, ~13 400 lines, no `unsafe` and no
> non-Rust source. Its dependencies include two crates that bring native code:
> `openssl-sys` (linking the system OpenSSL 3 for WebRTC DTLS) and `ring`
> (compiling its own C and assembly for TLS). The browser UI is TypeScript in
> `web/`; `esbuild` and Node are build and test tooling only.

And, separately, the desktop client:

> **The desktop client is Rust too** — three crates, ~1 700 lines at M0, an iced
> application with no web runtime and no JS engine, and a release binary that
> links only the C runtime.

What the project may **not** say, because it is false:

- "100 % Rust", "pure Rust", "no C or C++ anywhere" — `ring` compiles C and
  assembly, and `openssl-sys` links a C library.
- "statically linked" or "self-contained binary" — OpenSSL is dynamic here.
- "Rust all the way to the browser" — the UI is TypeScript by decision
  ([ADR-0013](adr/0013-ui-shell-typescript-native-dom.md)); the Rust-in-the-
  browser alternative was measured and declined
  ([ADR-0021](adr/0021-rune-canvas-web-frontend.md)).

## 7. How these numbers were produced

```bash
# lines per crate (src vs tests)
for c in crates/*/; do
  find "$c/src" -name '*.rs' -print0 | xargs -0 cat | wc -l
  find "$c" -name '*.rs' -print0 | xargs -0 cat | wc -l
done

# packages in the lock
grep -c '^name = ' Cargo.lock

# non-Rust source under crates/
find crates -type f ! -name '*.rs'

# unsafe
grep -rn '\bunsafe\b' crates --include='*.rs' | wc -l

# native dependencies: who pulls them, and do they build C
cargo tree -e normal -i openssl-sys
cargo tree -e normal -i ring
cargo tree --workspace -e normal --prefix none | grep -E -- '-sys(2)? v'
cargo tree --workspace -e normal,build --prefix none -i cc
cargo metadata --format-version 1 \
  | python3 -c 'import json,sys; m=json.load(sys.stdin); \
      print([p["name"] for p in m["packages"] \
             if "cc" in [d["name"] for d in p.get("dependencies",[]) if d.get("kind")=="build"]])'

# the binaries really link what the table says
ldd "$HOME/openroom-target/release/openroomd" | grep -Ei 'ssl|crypto'
ldd "$HOME/openroom-target/release/openroom-desktop"

# wasm crates are target-gated, not built
cargo tree -e normal -i wasm-bindgen   # -> "nothing to print"

# web source
find web/src -type f \( -name '*.ts' -o -name '*.css' \) -print0 | xargs -0 cat | wc -l
# web/e2e/ AND the top-level web/*.config.ts files (the 8 108 row)
find web/e2e -type f -name '*.ts' -print0 | xargs -0 cat | wc -l
find web -maxdepth 1 -type f -name '*.config.ts' -print0 | xargs -0 cat | wc -l
```