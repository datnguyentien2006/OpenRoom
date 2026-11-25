# Desktop manual checklist — the things with no venue

Every automated check in this repo runs without a window, a camera, a
microphone, a speaker or a second machine. This file is the other half: the
checks that need real hardware, run by you, because this venue has none of it.
No `cfg(windows)` binary has ever *executed* here ([ADR-0023](adr/0023-native-desktop-client.md)
— the host's Application Control policy refuses freshly built build scripts),
and WSL2 exposes no camera at all. Until a row below is filled in and signed by
you, the part it covers is **UNVERIFIED** — not "working", not "probably fine".

Rows marked **not runnable yet** have no tooling in the tree: the milestone in
the last column adds it. Do not spend time trying them before then.

The lists that already exist, so nothing here is duplicated:

| Already written | Covers | Runnable now |
|---|---|---|
| [`audio-listening-checklist.md`](audio-listening-checklist.md) | the WSLg speaker and microphone drill, tone, the 10-minute 20-stream mix | **yes** |
| [`desktop-acceptance.md`](desktop-acceptance.md) | the 3-hour, 20-participant acceptance protocol | M5 |
| [`phone-test-checklist.md`](phone-test-checklist.md) | Android Chrome and iOS Safari as a real second device | no (§1 of that file) |
| [`phase1-manual-checklist.md`](phase1-manual-checklist.md) | the web client in two windows, real camera and mic | **yes** |

## 0. What this checklist needs that this laptop does not have

| Need | Why it cannot be faked here |
|---|---|
| A camera | WSL2 has no `/dev/video*`, and WSLg does not forward the Windows camera. A synthetic source proves the encode path, never the adapter. |
| A microphone other than the Windows default | WSLg's capture *is* the Windows default input through RDP; device selection, gain and mute are the OS's, not ours. |
| A Windows machine that can run an unsigned local `.exe` | This host refuses every freshly built build script (`os error 4551`). GitHub's `windows-latest` runner (`.github/workflows/windows.yml`) can build and test, but it has no camera, no sound card and no desktop to look at. |
| Distance between speaker and microphone | Echo cancellation is judged on a real acoustic path. The synthetic path (50–200 ms delay, gain, noise) is the *gate*; the ear is the acceptance. |

## 1. Real camera (M3 — tooling exists, needs a machine with a camera)

The v4l2 adapter (`crates/zoom-client-media/src/camera_v4l.rs`, Linux) and the
Media Foundation adapter (`crates/zoom-client-media/src/camera_mf.rs`, Windows)
are **compile-checked only**: `WSL2` has no `/dev/video*` and this host has no
Windows venue at all, so neither has ever opened a device. These rows are that
first run. The probe is in the tree:
`crates/zoom-client-media/examples/camera_probe.rs`, reachable from neither
default build because both adapters sit behind a feature. The v4l2 module is
gated to **x86_64** Linux — the only architecture whose V4L2 layouts are
measured — so on any other target the `camera-v4l` feature is a `compile_error!`
by name, not an unmeasured binding.

```bash
# Linux, on a machine with /dev/video0 (not WSL2)
cargo run -p zoom-client-media --features camera-v4l --example camera_probe -- 640 360 60
# Windows, in a normal shell on the machine with the camera
cargo run -p zoom-client-media --features camera-mf  --example camera_probe -- 640 360 60
```

It opens the first camera, asks for the size, pulls the frames, and prints
`requested … negotiated …` then `pulled N/M frames (K empty), mean luma lo..hi`.
A picture that never changes prints a warning, which is how a covered lens and a
stalled device look the same — check the lens before filing it.

| # | Do | Expect | Status |
|---|---|---|---|
| 1 | `v4l2-ctl --list-devices`, then `v4l2-ctl -d /dev/video0 --list-formats-ext` (Linux) | the camera's formats and rates, so the adapter's `negotiated` line can be checked against reality rather than taken on trust | UNVERIFIED |
| 2 | Run the probe above | `negotiated` is a size the camera really offers (row 1); `pulled 60/60`; `empty` is 0 or a small startup count, not most of them; the luma range **moves** | UNVERIFIED |
| 3 | Point the probe at a camera then unplug it (or `Ctrl-C` the device from another shell) | no panic, no hang: the adapter stops the stream and reports no frame, and the camera light goes out. Recovering needs a fresh `open` — the adapter closes a device that errors rather than retrying it, so a re-plug is a new process | UNVERIFIED |
| 4 | Second camera / phone as USB webcam: `V4l2Camera::open("/dev/video2", w, h)` or `MfCamera::open(1, w, h)` | the named device opens and captures. **No selection UI is exercised**: the adapter takes a path (Linux) or an index (Windows), and the tile's device picker is not built yet — that row belongs to the meeting screen, not to this adapter | UNVERIFIED |
| 4b | Turn the camera **off**, then **on** (the camera button's seam) | off **releases** the device — the light goes out and the camera shows as free to another app (`v4l2-ctl --list-devices` on Linux, Settings on Windows); on opens a fresh device and frames resume. This is [`CameraSupervisor`](../crates/zoom-client-media/src/camera_supervisor.rs), which *drops* the device rather than [`Switchable`](../crates/zoom-client-media/src/capture.rs)'s pause-only toggle | UNVERIFIED |
| 4c | Cover/stall the camera or unplug it mid-preview, then replug | the tile shows **camera lost — retrying**, then returns to **camera on** by itself within a bounded backoff; the app never freezes while the device is gone | UNVERIFIED |

Two limits of this first version, so a failure here is diagnosed instead of
re-filed:

- **The Windows adapter's `ReadSample` blocks** until the next sample arrives
  (the synchronous form). On a healthy camera that is one frame interval; on a
  stalled one it is a hung call, so the probe — which pulls from the main thread
  and prints nothing until it returns — hanging is *evidence*, not a new bug.
  The async form is the fix when the camera is wired to the tile.
- **A device that errors is closed by the adapter and retried by the
  supervisor.** The adapter marks itself shut and reports no frame afterwards, so
  a row 3 failure shows as an empty pull count, never a panic or a spinning
  thread. Above it, [`CameraSupervisor`](../crates/zoom-client-media/src/camera_supervisor.rs)
  drops that device and reopens one on a **bounded backoff**
  (`Running → Lost → Retrying → Running`), so the camera can return on its own;
  the status line reads `camera lost — retrying` while it is gone (row 4c).
- **A hung pull no longer hangs the application — but it cannot be force-closed.**
  The supervisor pulls on its own thread and bounds its own shutdown, so a
  stalled `ReadSample` becomes a reported timeout (`Shutdown::TimedOut`) instead
  of a frozen window, encoder or exit. It still cannot *close* a source whose
  `frame()` never returns — `frame` takes `&mut self`, so no other thread can
  reach the object while the call is in flight. The device is dropped the moment
  the call returns; the async-only fix for the Windows adapter is Step 4.

## 2. Real microphone (M3 — not runnable yet)

| # | Do | Expect | Status |
|---|---|---|---|
| 5 | Speak at a normal level; watch the level meter | the meter tracks speech, sits near silence between phrases, and does not pin | UNVERIFIED |
| 6 | Mute, then speak | the meter stops and the far end receives nothing; unmute restores it within a frame | UNVERIFIED |
| 7 | Move the input gain slider to both ends | audible/visible change with no clipping at the top and no abrupt jump | UNVERIFIED |
| 8 | Switch input device while in a meeting | capture restarts on the new device; the meeting is not dropped | UNVERIFIED |

## 3. Echo cancellation, by ear (M3 decision)

The choice is made by *measurement* on a synthetic echo path (ERLE ≥ 20 dB with
no audible near-end damage) or a headset-only mode with a visible warning. The
measurement selected the **pure-Rust `Nlms` canceller** ([ADR-0030](adr/0030-m3-codecs-and-send-path-budget.md)):
across 50–200 ms it reads **ERLE 21–33 dB** with **21–31 dB** near-end preservation.
This is the check the measurement cannot make — and it runs only once the send path
carries the canceller (Step 4), so until then the app is headset-only in practice:

| # | Do | Expect | Status |
|---|---|---|---|
| 9 | Speakers on (no headphones), far end talking continuously | no echo returned to them; your own voice is not chopped into syllables | UNVERIFIED |
| 10 | Same, with the speaker volume high and the mic close to it | the canceller holds, or the app falls back to the documented headset-only mode **with its warning visible** | UNVERIFIED |
| 11 | Type while the far end talks | no keyboard clatter reaches them | UNVERIFIED |

## 4. Windows execution (M6 — the compile is proven, the run is not)

`cargo check --target x86_64-pc-windows-gnu` compiles every client crate
([`perf/m2-closure.md`](perf/m2-closure.md) §4). Nothing below has ever happened.

| # | Do | Expect | Status |
|---|---|---|---|
| 12 | Build the release binary on a Windows machine without the Application Control block, and start it | a window opens; wgpu picks a device; no console window | UNVERIFIED |
| 13 | Join a room and receive one publisher | video decodes and draws; the decode report's `video_frames` climbs | UNVERIFIED |
| 14 | Play audio through WASAPI | sound, and the device's own rate/width is what the mixer runs at | UNVERIFIED |
| 15 | Change Windows display scaling 100 % → 150 % → 200 %, and move between two monitors | text and tiles scale without a blurry bitmap stretch; no clipped layout | UNVERIFIED |
| 16 | Vietnamese with a real Windows IME (Telex and VNI): type in the display-name, password and chat fields | preedit underline appears in place; commit composes the word; Backspace removes one composed character, not one scalar; no dropped first letter | UNVERIFIED |
| 17 | Keyboard only: Tab through welcome → pre-join → meeting | focus is visible and ordered; Enter activates; Escape does not strand focus | UNVERIFIED |
| 18 | Sleep the machine mid-meeting, wake it | the documented resilience behaviour (M5) — a reconnect or a clear failure, never a frozen window | UNVERIFIED |
| 19 | Run the installer, then uninstall | installs under the expected path, registers the protocol/tray entry, and uninstall removes both; installer ≤ 30 MB | UNVERIFIED |
| 20 | Launch the signed build with the signature checked by SmartScreen | no "unknown publisher" prompt once signing (ADR-0001) is in place | UNVERIFIED |

## 4a. Reading the `windows.yml` result (only you can dispatch it)

`.github/workflows/windows.yml` is **dispatch-only** and has **never run** — no
desktop crate, and no `camera-mf` build, has met MSVC yet. If you dispatch it
(Actions is a paid minute budget; ~20–30 runner-minutes cold, never measured),
read each step like this:

| Step | Green means | Red means |
|---|---|---|
| `cargo check (desktop crates)` | the three desktop crates build under MSVC and the checked-in lock resolves on Windows | a `cfg(windows)` path or a dependency does not compile on the real toolchain — that is the receipt to file |
| `cargo check (Media Foundation camera adapter)` | `camera_mf.rs` compiles against real MSVC and the real SDK headers — the strongest claim the adapter can earn without a device | the `windows` 0.62 projection and this code disagree on a signature; quote the `error[…]`/`HRESULT` line |
| `cargo test (headless)` | the loopback-SFU and off-screen iced tests pass under MSVC | a test that has only ever run on Linux breaks on Windows |

Green does **not** mean "working": the runner has no camera, no sound card and no
desktop, so a green run proves **compilation and headless tests**, never a
device. Paste the run URL and its commit into the report; the adapter rows below
stay UNVERIFIED until a *device* run, not a CI run.

## 4b. Vietnamese input — what WSLg showed, and the venue that separates the causes

Operator test on the iced client under WSLg, 2026-11-22:

| Path | Result | What it means |
|---|---|---|
| Paste `Nguyễn Văn Ạ` | **VERIFIED** — renders correctly | rendering and the NFC storage rule are fine |
| Type with the Windows IME under WSLg | **FAILS** — the first accented letter disappears: the IME's Backspace reaches the app, the composed Unicode event does not | points at WSLg input forwarding; **unconfirmed** |
| Type with a Windows IME on native Windows (TSF → winit → iced `Ime::Preedit`/`Commit`) | **UNVERIFIED** — no venue | row 16 |

To separate "WSLg" from "the app", type Telex/VNI into a plain Chromium input
under WSLg, with no app code in the path:

```bash
bash scripts/wslg-ime-venue.sh
```

The script opens a `data:` URL with one focused `<input>` in Chrome for Testing.
If the browser is absent it fetches it, plus `libnspr4`/`libnss3` extracted into
`$HOME/chrome`, with `apt-get download` and `dpkg-deb -x` — user-local, no sudo,
no system package. If the same lost-first-letter happens there, the cause is
WSLg's forwarding, not this client.

**Never claim Vietnamese typing works.** Only row 16, filled in on native
Windows, can say that.

## 5. Screen sharing (M4 — not runnable yet)

| # | Do | Expect | Status |
|---|---|---|---|
| 21 | Windows: share a window, then the whole screen, then stop | the far end sees the right surface at a readable resolution; stop restores the camera tile | UNVERIFIED |
| 22 | Linux/Wayland: share through the PipeWire portal | the picker appears once, the chosen surface is shared, and cancelling does not hang the meeting | UNVERIFIED |
| 23 | Share a window that is playing video | frame rate and motion are usable; the share does not stall the receive path | UNVERIFIED |
| 24 | Share while a second monitor is attached, then unplug it | the share survives or degrades to a documented fallback, not a black tile | UNVERIFIED |

## 6. What to report back

Failures are worth more than passes. Copy and fill:

```
machine (CPU/GPU/RAM, Windows build):     commit:
rows run: ___-___            date:
camera: model, negotiated WxH @ rate ___   pulled __/60 (empty __), luma __..__
mic: device, level at speech ___          mute/unmute: ok / ___
echo: rows 9-11 pass/fail, headset-only mode shown: y/n
windows: rows 12-20 pass/fail; scaling; IME; installer size ___ MB
screen share: rows 21-24 pass/fail; which surface
anything that felt wrong (and what you expected):
```

Two things make a report actionable: the **commit**, and the **exact device
name** as the OS lists it. A "camera does not work" without those cannot be
reproduced and will be filed as UNVERIFIED again.

## 7. Known limits going in, so you do not spend time re-finding them

- **The synthetic source is not a substitute for any row here.** It proves the
  encode, the mux and the SFU path; it cannot prove a driver, a permission
  dialog, or a device that changes format mid-stream.
- **GitHub's Windows runner is not a venue for rows 12–24.** It builds and runs
  headless tests; it has no camera, no sound card, no desktop and no signer.
- **`windows-latest` cannot tell you anything about WASAPI, tray, notifications
  or the installer** — those are Windows *product* concerns and need a machine
  you can look at.
- **A row that passes once is not a pass.** Rows 9–11 and 12–20 are checked on
  the release build, and the run's commit goes in the report; a later change can
  silently break a device path that no automated test covers.
- **Step 4 was accepted on `1a0cef8` (2026-11-26).** The operator's re-run saw
  the crackle under video **gone at 0–80 % volume**, the `q` <-> `h` switch move
  both ways (`HTTP 200 {"changed":1}`), and the PLI invariant hold across
  camera-off. Rows 9–11 (echo), 12–20 (Windows) and 21–24 (screen share) are
  still open — the acceptance
  covers the Step 4 video/audio-in-Chrome path only. Row-by-row evidence:
  [`status-ledger.md`](status-ledger.md) §"Step 4 manual re-test acceptance".
- **Known audio limit (backlog, not a defect): a low-level microphone hiss at
  90–100 % headphone volume.** At high output volume the unprocessed microphone
  noise floor is audible ("xì xì", continuous, *not* the popping Step 4 fixed):
  the client ships **no noise suppression and no noise gate**. Tracked as
  post-Windows-bring-up audio polish in
  [`status-ledger.md`](status-ledger.md) §"Post-bring-up audio-polish backlog".
  It is not a row here — nothing on this list asks you to re-find it.
