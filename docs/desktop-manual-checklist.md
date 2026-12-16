# Desktop manual checklist — the things that still need a real window, meeting or ear

Every automated check in this repo runs without a window, a camera, a
microphone, a speaker or a second machine. This file is the other half: the
checks that need real hardware, run by you, because this venue has none of it.
Until 2026-11-26 no `cfg(windows)` binary had *executed* here ([ADR-0023](adr/0023-native-desktop-client.md)
— the host's Application Control policy refuses freshly built build scripts, and
WSL2 has no Windows venue). That date a native MSVC venue built and ran the
desktop binary and the media probes; the receipts are
[`perf/raw/windows-native-2026-11-26.txt`](perf/raw/windows-native-2026-11-26.txt).
WSL2 still exposes no camera. Until a row below is filled in and signed by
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
| A camera worth trusting | WSL2 has no `/dev/video*`. The Windows host does have one — the 2026-11-26 probe opened it — but its pull rate is low (the ~8 fps inferred on 2026-11-26 is a pull-ratio artefact - the cadence line below measures the real interval) and its picture is a near-flat gray, so it can prove the adapter *runs* (it did) but not that a moving, textured scene converts correctly. |
| A microphone other than the Windows default | WSLg's capture *is* the Windows default input through RDP; device selection, gain and mute are the OS's, not ours. |
| A Windows machine that can run an unsigned local `.exe` | Resolved on 2026-11-26: a native MSVC venue (VS Build Tools + SDK, `vcvars64`) builds and runs the desktop binary and the media probes ([receipt](perf/raw/windows-native-2026-11-26.txt)). GitHub's `windows-latest` runner (`.github/workflows/windows.yml`) can build and test, but it has no camera, no sound card and no desktop to look at. |
| Distance between speaker and microphone | Echo cancellation is judged on a real acoustic path. The synthetic path (50–200 ms delay, gain, noise) is the *gate*; the ear is the acceptance. |

## 1. Real camera (M3 — tooling exists, needs a machine with a camera)

The Media Foundation adapter (`crates/openroom-client-media/src/camera_mf.rs`,
Windows) **opened this host's camera on 2026-11-26** through its asynchronous
reader ([receipt](perf/raw/windows-native-2026-11-26.txt)): it negotiated `YUY2`
at every size, pulled frames, and ran the packed-YUY2 converter on them. The
v4l2 adapter (`crates/openroom-client-media/src/camera_v4l.rs`, Linux) is still
**compile-checked only** — `WSL2` has no `/dev/video*` — and so is the PipeWire
client W2-L7 adds beside it (`crates/openroom-client-media/src/camera_pipewire.rs`,
behind `camera-pipewire`), which the orchestrator
(`crates/openroom-client-media/src/camera_backend.rs`) prefers when the PipeWire
library and daemon are present and falls back from to V4L2 otherwise. These rows
are the first *scored* run. The probe is in the tree:
`crates/openroom-client-media/examples/camera_probe.rs`, reachable from neither
default build because every adapter sits behind a feature. The v4l2 module is
gated to **x86_64** Linux — the only architecture whose V4L2 layouts are
measured — so on any other target the `camera-v4l` feature is a `compile_error!`
by name, not an unmeasured binding; `camera-pipewire` is gated the same way
(x86_64 Linux only, `compile_error!` on any other target).

```bash
# Linux on a PipeWire desktop (camera-pipewire preferred; falls back to V4L2)
cargo run -p openroom-client-media --features camera-v4l,camera-pipewire --example camera_probe -- 640 360 60
# Linux, a plain V4L2 host with /dev/video0 (not WSL2)
cargo run -p openroom-client-media --features camera-v4l --example camera_probe -- 640 360 60
# Windows, in a normal shell on the machine with the camera
cargo run -p openroom-client-media --features camera-mf  --example camera_probe -- 640 360 60
```

It opens the default camera — through the orchestrator on Linux, so a PipeWire
desktop is preferred and a plain V4L2 host falls back — asks for the size, pulls
the frames, and prints
`requested … negotiated …` then `pulled N/M frames (K empty), mean luma lo..hi`.
A picture that never changes prints a warning, which is how a covered lens and a
stalled device look the same — check the lens before filing it.

It then spends five seconds polling for the device's own cadence and prints
`cadence: N samples in S s, mean M ms/frame (F fps), gap p50 … min … max …`.
That line is the camera's rate, which the fixed 33 ms loop cannot show: it reads a
60 ms device as "50% pull success" rather than as 16.67 fps. A mean near 33 ms is
30 fps, 60 ms is 16.67, 100 ms is 10, and a device that pushes frames in bursts
shows a small `min` under a wide `max`.

| # | Do | Expect | Status |
|---|---|---|---|
| 1 | `v4l2-ctl --list-devices`, then `v4l2-ctl -d /dev/video0 --list-formats-ext` (Linux) | the camera's formats and rates, so the adapter's `negotiated` line can be checked against reality rather than taken on trust | UNVERIFIED |
| 2 | Run the probe above | `negotiated` is a size the camera really offers (row 1); `pulled 60/60`; `empty` is 0 or a small startup count, not most of them; the luma range **moves** | **RUN 2026-11-26 on this host — not a pass.** Windows/MF: the probe negotiated 640×480 but pulled only 12/60 and the picture was a near-flat gray. This host's camera is slow (43/150 pulled at VGA, 10/60 at 720p - not a bug; the old "~8 fps" is the 30 Hz loop's pull ratio (43/150, 29%, x 30 Hz = 8.6), an artefact - the cadence line above measures the device's real interval and read 31.14 fps at 640x360 on 2026-12-07; the settle to 16.67 fps after ~20 s came from a separate 3x10 s A/B run, not this 5 s phase) and has nothing in front of it. The adapter ran; the camera did not meet the expectation. Receipt: [`perf/raw/windows-native-2026-11-26.txt`](perf/raw/windows-native-2026-11-26.txt) |
| 3 | Point the probe at a camera then unplug it (or `Ctrl-C` the device from another shell) | no panic, no hang: the adapter stops the stream and reports no frame, and the camera light goes out. Recovering needs a fresh `open` — the adapter closes a device that errors rather than retrying it, so a re-plug is a new process | UNVERIFIED |
| 4 | Second camera / phone as USB webcam: `V4l2Camera::open("/dev/video2", w, h)` or `MfCamera::open(1, w, h)` | the named device opens and captures. **This row drives the adapter directly**; the meeting screen's device picker (§2a) reaches these adapters through `camera_backend::open_selected` on Linux (PipeWire for the default camera, V4L2 for a named `/dev/videoN`) / `MfCamera::open_selected` on Windows | UNVERIFIED |
| 4b | Turn the camera **off**, then **on** (the camera button's seam) | off **releases** the device — the light goes out and the camera shows as free to another app (`v4l2-ctl --list-devices` on Linux, Settings on Windows); on opens a fresh device and frames resume. This is [`CameraSupervisor`](../crates/openroom-client-media/src/camera_supervisor.rs), which *drops* the device rather than [`Switchable`](../crates/openroom-client-media/src/capture.rs)'s pause-only toggle | UNVERIFIED |
| 4c | Cover/stall the camera or unplug it mid-preview, then replug | the tile shows **camera lost — retrying** and, if the device stays gone past the attempt budget (`Params::max_attempts`, default 5), parks at **camera unavailable — retry** with no further opens; a device that returns within the budget comes back to **camera on** by itself, otherwise pressing the camera control starts a fresh budget; the app never freezes while the device is gone | UNVERIFIED |

Three notes on this first version, so a failure here is diagnosed instead of
re-filed:

- **The Windows adapter's `ReadSample` is asynchronous.** The reader is created
  with `MF_SOURCE_READER_ASYNC_CALLBACK`; samples arrive on a thread MF owns and
  land in a slot that `frame()` drains, so a pull never blocks and a stalled
  device shows as `None`, not a hung call. One request is kept outstanding and
  the pull re-arms it; dropping the reader, or `set_enabled(false)`, cancels it
  with `Flush`. It ran on this host's camera on 2026-11-26 — `YUY2` negotiated,
  samples delivered and converted, no block — so it is proven against **this one
  slow device and no other**; the NV12 path did not run because the device chose
  `YUY2` (row 2).
- **A device that errors is closed by the adapter and retried by the
  supervisor.** The adapter marks itself shut and reports no frame afterwards, so
  a row 3 failure shows as an empty pull count, never a panic or a spinning
  thread. Above it, [`CameraSupervisor`](../crates/openroom-client-media/src/camera_supervisor.rs)
  drops that device and reopens one on a **bounded backoff**
  (`Running → Lost → Retrying → Running`, or `→ Paused` after `max_attempts`
  consecutive failures), so a device that returns within the budget comes back
  on its own and a persistently unavailable one parks until a manual on; the
  status line reads `camera lost — retrying` while it is gone and `camera
  unavailable — retry` once parked (row 4c).
- **A source that blocks is bounded, not force-closed.** The supervisor pulls on
  its own thread and bounds its own shutdown, so a source whose `frame()` hangs
  becomes a reported timeout (`Shutdown::TimedOut`) instead of a frozen window,
  encoder or exit. No real backend takes that path — v4l2 polls non-blocking and
  MF is asynchronous — but the trait still cannot *close* an object while
  `frame()` holds `&mut self`, so the bound is a safety net for a bad source.

## 2. Real microphone (M3 — the level meter, Mute and the device switch are wired; the gain slider is not built)

| # | Do | Expect | Status |
|---|---|---|---|
| 5 | Speak at a normal level; watch the level meter | the meter tracks speech, sits near silence between phrases, and does not pin | UNVERIFIED |
| 6 | Mute, then speak | the meter stops and the far end receives nothing; unmute restores it within a frame | UNVERIFIED |
| 6a | Hold `Space` while muted, then release; then hold it and give another window focus | the dock reads "Talking" and the far end hears you only while held; the release restores the previous mute state; losing window focus (or opening the share picker) re-mutes at once | UNVERIFIED |
| 7 | Move the input gain slider to both ends | audible/visible change with no clipping at the top and no abrupt jump | UNVERIFIED |
| 8 | Open **Devices** in the meeting header and pick another microphone | the send path reopens on the chosen device — the level meter follows it — and the meeting is not dropped; closing the panel changes nothing | UNVERIFIED |

## 2a. Choosing a device, and losing one (W2-L2)

The meeting header's **Devices** control opens a modal with three sections —
microphone, speaker and camera — each led by a **System default** row and then
the machine's devices, the active one ticked. A pick is sent to the media thread,
which reopens that device on the thread that owns it: the microphone on the send
thread (a cpal stream is `!Send`), the speaker in the media loop (which retargets
the decode mixer to the new device's rate and channel count), the camera through
`CameraSupervisor::request_reopen`. The pick type and the picker's data model are
[`device_select.rs`](../crates/openroom-client-media/src/device_select.rs); the
fallback policy is applied by the switch engine where the device is opened, which
decides by open success: `Default` is a live instruction to follow the OS default
**re-resolved on every open**, so a removed device is followed on the reopen after its
loss (the capture does not watch for a live default change while it is open); a
specific pick that has gone away falls back to the OS default, and the tick moves to
the selection the media thread actually committed - the **System default** it opened
on - not the pick that failed; a kind with nothing left degrades (silence, no camera)
rather than
failing the meeting, and a lost device is reported as *lost* even when the reopen
lands back on the same pick. A build with no `audio-device` feature enumerates no
audio endpoints, so the audio sections read *None found* rather than showing a
device the build cannot open.

| # | Do | Expect | Status |
|---|---|---|---|
| 8a | Open **Devices** with a meeting running | three sections, each with **System default** first and the machine's devices under it, the active one ticked; Refresh re-enumerates | UNVERIFIED |
| 8b | Switch the speaker to a device that runs at a different rate (44.1 vs 48 kHz) or channel count | playback continues on it with no glitch, no resample artefact and no dropped meeting | UNVERIFIED |
| 8c | Switch the camera to a second camera | the self-view opens the new camera; the previous camera's last frame does not freeze on the tile | UNVERIFIED |
| 8d | Open **Devices** while holding `Space` | push-to-talk ends on open, and `Space` picks in the panel rather than talking | UNVERIFIED |
| 8e | Pick a device another application holds open (WASAPI exclusive mode), or one just unplugged | the meeting continues on the System default and the panel shows the one-line fallback ("… couldn't be opened; using the system default") | UNVERIFIED |

## 2b. The pre-join lobby (W2-L3)

While the user sits on the pre-join screen the client runs a **real local preview**
with the network taken out: the lobby's own thread ([`lobby.rs`](../crates/openroom-desktop/src/lobby.rs),
the meeting's media loop minus the socket) opens the machine's camera and
microphone, and the pre-join screen
([`screens/prejoin.rs`](../crates/openroom-desktop/src/screens/prejoin.rs)) draws the
camera's newest frame **mirrored** (the meeting's own self-view tile, `tile` with
`with_mirror(true)`) in the preview well and the microphone's level on the bar
under it — the same lock-free `LevelTap` slot the meeting's dock reads. Nothing
here opens a socket or a room; the room only exists after **Join**.

The microphone and camera toggles are the state the meeting starts in, and the
three picks (microphone, speaker, camera) are remembered and handed to the
meeting through `media::Start`'s initial-state fields (`initial_mic_muted`,
`mic_device`, `speaker_device`, `camera_device`), so a muted-and-camera-off
choice in the lobby boots the meeting exactly that way. **Test speaker** plays a
quarter-second local tone on the picked speaker. The device modal is the
meeting's own (`device_picker`), so the lobby and a running meeting enumerate,
tick and fall back on one vocabulary. The screen is split so the two actions can
never be pushed off a short window: the body — the hero, the room, the preview,
the meter and the device card — scrolls, and the **Back**/**Join** action bar is
pinned under it, so both controls are on screen without resizing at the shipped
`980x640` and at shorter windows.

The handoff is stop-before-start and lives in one place, `lobby::handoff`: the
preview's camera and microphone handles are closed (`shutdown`, bounded by
`SHUTDOWN_BOUND`) **before** the meeting's media thread opens them, so Windows'
exclusive camera is never asked for twice at once. Leaving with **Back**, or
leaving a meeting, releases the preview the same way.

| # | Do | Expect | Status |
|---|---|---|---|
| 8f | Reach the pre-join screen with a room id (the **Join** path) | the well shows a live, mirrored camera frame and the level bar follows your voice **before any room exists**; the devices are opened on this machine only, nothing is sent | UNVERIFIED |
| 8g | Turn the camera **off**, then **on** | off clears the picture and releases the device (the camera light goes out and it shows free to another app); on opens a fresh device and the picture returns | UNVERIFIED |
| 8h | Turn the microphone **off**, then **Join** | the level bar drops to zero and the meeting starts muted — no room audio leaks at the first block | UNVERIFIED |
| 8i | Press **Test speaker** | a short tone plays on the picked speaker; a picked speaker that will not open shows the one-line "could not play a test tone on the selected speaker" note instead | UNVERIFIED |
| 8j | Open **Devices** on the lobby, pick each kind, then **Join** | the meeting opens the exact devices picked, on the picked microphone and speaker; the camera is released then reopened by the meeting (its light goes out at the handoff and comes back on — never held twice) | UNVERIFIED |
| 8k | Press **Back** from the pre-join screen | the preview's devices are released (the camera light goes out) and the welcome screen returns | UNVERIFIED |
| 8l | Reach the pre-join screen at the default `980x640`, and again at a shorter `980x540` | the **Join** and **Back** actions are both visible without scrolling, pinned under the body; the body itself scrolls when it is taller than the window | UNVERIFIED |

## 3. Echo cancellation, by ear (M3 decision)

The choice was made by *measurement*: the synthetic path picked the pure-Rust
`Nlms` (ERLE 21–33 dB, preservation 21–31 dB), and the Track 1B real-reciprocal
loop then selected the pure-Rust **AEC3** (`sonora` 0.3.0) as the shipped default
(§3b, [ADR-0030](adr/0030-m3-codecs-and-send-path-budget.md)). `OPENROOM_AEC=off` /
`headset-only` falls back to the headset-only mode **with its warning visible**.
Rows 9–11 below describe a two-device live meeting; the one-machine harness
(§3b) already verified 21.3 dB echo reduction on the send path, so these rows
are the optional live-network follow-up:

| # | Do | Expect | Status |
|---|---|---|---|
| 9 | Speakers on (no headphones), far end talking continuously | no echo returned to them; your own voice is not chopped into syllables | UNVERIFIED |
| 10 | Same, with the speaker volume high and the mic close to it | the canceller holds, or the app falls back to the documented headset-only mode **with its warning visible** | UNVERIFIED |
| 11 | Type while the far end talks | no keyboard clatter reaches them | UNVERIFIED |

## 3a. Noise suppression and the startup fade, by ear (Track 1A)

The suppressor is measured, not assumed: on the real microphone it drops the room
noise 18 dB in the first 500 ms and 43 dB in the loudest 100 ms window
([receipt](perf/raw/windows-native-audio-ns-2026-11-27.txt)), and the unit test
holds synthetic speech within 0.4 dB while the noise-only gaps fall 23–29 dB. The
instrument cannot answer whether the listener stops hearing the hiss; the operator
did, on `8549d31` (Round A/B below). `OPENROOM_NS` is the A/B switch, so the same
meeting can be compared without a rebuild.

| # | Do | Expect | Status |
|---|---|---|---|
| 9a | Join from the desktop client with `OPENROOM_NS=rnnoise`, then rejoin with `OPENROOM_NS=off`; listen at 90–100 % headphone volume in the silent stretches between phrases | with `rnnoise` the hiss is gone or plainly lower; with `off` it returns; your own speech is not hollowed out, lisping, or cut at the start of phrases, and the first half-second after the mic opens is silent rather than a click | **ACCEPTED** (2026-11-27, `8549d31`) |

**Round A vs Round B** (Windows 11, RTX 4050 Vulkan, headphones 90–100 %,
`OPENROOM_PUBLISH=mic`, `OPENROOM_CAMERA=real`):

- **Round A** (`OPENROOM_NS=rnnoise`, default): the mic-open startup transient/buzz/pop
  and the between-phrase hiss are gone; speech natural, not hollowed, not clipped
  at phrase starts. `audio send` after 1 min: `ns=rnnoise ns_us_avg=332.7
  fadein_done=true fadein_remaining_ms=0`, `capture_queue_ms_max_connected=10`,
  `frame_age_ms_max=29.8`, `aec_dev_delay_ms=41.6` (cap 10.0 + out 31.6),
  `rtp_packets=3000 rtp_bytes=177948` (~59.3 B/pkt), `capture_overrun=0`,
  `rtp_dropped=0`, `dev_dropped=181376`.
- **Round B** (`OPENROOM_NS=off`, control, same room and mic): the hiss returns clearly.
  `audio send` after 1 min: `ns=off ns_us_avg=0.0 fadein_done=true
  fadein_remaining_ms=0`, `capture_queue_ms_max_connected=10`,
  `frame_age_ms_max=27.8`, `aec_dev_delay_ms=41.2`, `rtp_packets=1206
  rtp_bytes=93980` (~77.9 B/pkt), `capture_overrun=0`, `rtp_dropped=0`.

Full record in [`status-ledger.md`](status-ledger.md) §"Track 1A".

## 3b. The standalone harness (Track 1B)

Rows 9–11 need real speakers and a real microphone, and the three-terminal +
Chrome DevTools route proved too error-prone to repeat by hand. The media crate
now carries a one-command harness that runs the **product's own send path**
(`SendPath`: resample, startup fade, canceller, RNNoise, framing) on the
default WASAPI devices — once with `NoCanceller`, once with `Aec3Canceller` —
and writes each round's post-suppressor signal as a playable
16-bit WAV, which is the exact frame the encoder would have sent:

```powershell
cargo run -p openroom-client-media --features audio-device --example aec_ear_check -- `
    --wav openroom-ear\repro-speech.wav --out %TEMP%\zr-aec-ear-check
```

Each round is 47 % "stay silent" (the echo window) and 53 % "speak over the
speaker" (double-talk). Unplug headphones and set the speakers to 60–100 %. The
tool prints each window's RMS in dBFS plus the per-frame AEC/NS cost, and the
two WAVs are the A/B you listen to.

**ACCEPTED on `7dc7e7d` (2026-11-27).** Windows 11 MSVC release, headphones
unplugged, speakers 90–100 %, source clip boosted x10.00 so Round A carried loud
echo:

| Round | Echo window 0–7 s | Double-talk 7–15 s | `aec_us_avg` |
|---|---|---|---|
| A (`AEC OFF` + RNNoise) | `-27.2 dBFS` (audible echo) | `-27.1 dBFS` (natural) | `0.0 us` |
| B (`AEC3` + RNNoise) | `-48.4 dBFS` (barely audible) | `-29.5 dBFS` (natural) | `172.1 us` |

**Measured echo reduction A − B = 21.3 dB**, `capture_overrun=0`,
`ring_dropped=0`; combined AEC+NS `289.6 us` / 20 ms frame (1.45 % of one core).
AEC3 is now the shipped default; `OPENROOM_AEC=off`/`headset-only` keeps the old path
and shows the warning. Rows 9–11 remain the **optional** two-device live WebRTC
speakerphone follow-up — this run is the product's own send path on one machine,
not a network call.

## 4. Windows execution (the native compile and the media device path are proven; the desktop app's run is not)

`cargo check --target x86_64-pc-windows-gnu` compiles every client crate
([`perf/m2-closure.md`](perf/m2-closure.md) §4). On 2026-11-26 the native
bring-up built the real thing under **MSVC**: `cargo build --release -p
openroom-desktop --features audio-device,camera-mf --target x86_64-pc-windows-msvc`
finished and `openroom-desktop.exe` (16.0 MB) runs `--version` and printed
`openroom-desktop 0.1.0 (git b9083dd8…) [audio: audio-device]` (the line has since
gained `camera:` and `screen:` markers). The media crate's
`audio_device` example opened the real WASAPI devices: `caps` reported the
machine's `48000 Hz, 2 ch, F32` output and input, `tone` played 440 Hz with
**0 device underruns / 0 backend errors / 0 stalls** and an output delay of
**30.6 ms**, and `mic`/`capture` read the microphone. The `camera_probe` example
also opened this host's camera through the asynchronous MF reader (§1 row 2).
Receipt:
[`perf/raw/windows-native-2026-11-26.txt`](perf/raw/windows-native-2026-11-26.txt).
The device path is proven; the meeting UI below is not — rows 12–13 and 15–20 are
still the operator's run, and row 14 is verified for the device path only.

| # | Do | Expect | Status |
|---|---|---|---|
| 12 | Build the release binary on a Windows machine without the Application Control block, and start it | a window opens; wgpu picks a device; no console window | UNVERIFIED |
| 13 | Join a room and receive one publisher | video decodes and draws; the decode report's `video_frames` climbs | UNVERIFIED |
| 14 | Play audio through WASAPI | sound, and the device's own rate/width is what the mixer runs at | **VERIFIED for the device path** (2026-11-26): the `audio_device` example opened the WASAPI output at the device's 48000 Hz / 2 ch, played the tone with 0 underruns and reported a 30.6 ms output delay; the in-meeting path (row 13) is still UNVERIFIED |
| 15 | Change Windows display scaling 100 % → 150 % → 200 %, and move between two monitors | text and tiles scale without a blurry bitmap stretch; no clipped layout | UNVERIFIED |
| 16 | Vietnamese with a real Windows IME (Telex and VNI): type in the display-name, password and chat fields | preedit underline appears in place; commit composes the word; Backspace removes one composed character, not one scalar; no dropped first letter | UNVERIFIED |
| 17 | Keyboard only: Tab through welcome → pre-join → meeting | focus is visible and ordered; Enter activates; Escape does not strand focus | UNVERIFIED |
| 18 | Sleep the machine mid-meeting, wake it | the documented resilience behaviour (M5) — a reconnect or a clear failure, never a frozen window | UNVERIFIED |
| 19 | Run the installer, then uninstall | installs under the expected path, registers the protocol/tray entry, and uninstall removes both; installer ≤ 30 MB | UNVERIFIED |
| 20 | Launch the signed build with the signature checked by SmartScreen | no "unknown publisher" prompt once signing (ADR-0001) is in place | UNVERIFIED |

## 4a. Reading the `windows.yml` result (only you can dispatch it)

`.github/workflows/windows.yml` is **dispatch-only** and has **never run**. (The
desktop crate and the `camera-mf` build *have* now met MSVC — the 2026-11-26
native bring-up, [receipt](perf/raw/windows-native-2026-11-26.txt) — so the
workflow's value is a clean CI runner and its headless tests, not first contact.)
If you dispatch it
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
| Type with a Windows IME on native Windows (TSF → winit → iced `Ime::Preedit`/`Commit`) | **UNVERIFIED** — not run: the 2026-11-26 bring-up opened no window | row 16 |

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

## 5. Screen sharing (the desktop share path is wired and run live with a synthetic source; rows 21-26 still need a real display)

The Windows adapter (`crates/openroom-client-media/src/screen_wgc.rs`, feature
`screen-wgc`) **opened the primary display of this host on 2026-12-02** through
`examples/screen_probe.rs` ([receipt](perf/raw/screen-wgc-2026-12-02.txt)):
1920x1080, 29/30 frames (one tick had no new frame; the probe does not record
which), pixel luma
16..235 with 219 distinct values, and the written luma plane is the live desktop
with readable text. The pure converter in the same crate
(`crates/openroom-client-media/src/screen.rs`) is in the default build and unit
tested on Linux, so the pixel mapping is checked without a display. The adapter
is now wired to the send path (SH13): the dock's share control claims the
room's presenter slot, the offer carries a `Screen`-tagged m-line, and the capture
thread opens the display and runs `AutoH264Encoder::screen_encoder` (MF hardware
under Auto, OpenH264 fallback). The feature
is off in the default build, so a Windows product build enables it (the desktop
forwards it under its own name):

```powershell
cargo build --release -p openroom-desktop --features audio-device,camera-mf,screen-wgc --target x86_64-pc-windows-msvc
```

On that build with no variable set the meeting opens the real display and draws a
pressable Share control that opens the share picker - the case rows 21-26
exercise; a build without the feature (or the WSL binary) draws it disabled with
`RoomShareUnavailable`; `OPENROOM_SCREEN=synthetic` (or `fault:open` / `fault:mid`)
makes a headless run reproducible or exercises the failure paths, and
`OPENROOM_SCREEN=wgc` names the display explicitly. `OPENROOM_PUBLISH` still selects an
instrument publisher (`tone`/`speech`/`mic`); a share no longer needs it. That
wiring was run live end to end through a real server with
the synthetic source ([receipt](perf/raw/screen-live-2026-12-02.txt)): the client
claimed the presenter slot, a real Chrome decoded its `Screen`-tagged tile, and a
stop released the floor. A local share now draws its own capture on the Stage (a
client cannot subscribe to itself), and pressing Share opens the dock's picker:
every attached monitor and every capturable top-level window, with Refresh and
Cancel, and the chosen one is captured. Rows 21-26 cover both kinds of target and
the closed-window end. They
still need a person on a real display
(the run used the synthetic source, not WGC capture), so they stay UNVERIFIED;
the capture path is what the probe proves.

```powershell
# Windows, in a normal shell on an interactive desktop, MSVC toolchain
cargo run -p openroom-client-media --features screen-wgc --example screen_probe -- 60
# optional second argument: write the last luma plane (P5 PGM) for an eye check
cargo run -p openroom-client-media --features screen-wgc --example screen_probe -- 30 out.pgm
```

**Linux (W2-L8).** The Linux display backend is the XDG Desktop Portal's
`ScreenCast` session over PipeWire (`screen_portal`/`screen_pipewire`/
`screen_dbus`/`screen_backend`, feature `screen-portal` on x86_64 Linux, forwarded
by the desktop under the same name). No variable is needed: on a build with the
feature the Share control is offered and opens the compositor's own picker; a
build without it draws the control disabled with `RoomShareUnavailable`. The whole
portal + PipeWire path is **UNVERIFIED** here (this venue has no portal, no
compositor and no PipeWire daemon), so row 22 is where it is run:

```powershell
# Linux/Wayland, on a desktop with xdg-desktop-portal and a compositor
cargo run -p openroom-desktop --features audio-device,camera-pipewire,screen-portal
```

A service session has no interactive desktop, and WGC is expected to deliver
nothing there: the probe would print the empty count and exit non-zero. A flat
luma range or a single luma value is the warning sign for a frozen or protected
surface.

**System audio (W2-L6).** A product build (`--features audio-device`, Windows)
also offers "Share system audio" in the dock picker and a live cue beside the
share status. Ticking it captures this machine's playback through WASAPI
process loopback - the client's own process tree is excluded, so the room's
voices are not captured - and mixes it into the microphone frame after
AEC/RNNoise and before the encode. Rows 27-29 are the by-ear checks; they need
a browser playing audio and, like rows 21-26, a person on a real Windows
desktop.

**System audio (W2-L9).** The same "Share system audio" control is offered on
x86_64 Linux behind `audio-pipewire` (forwarded by `openroom-desktop`): the backend
`crates/openroom-client-media/src/loopback_pipewire.rs` opens the default sink's
monitor through PipeWire and feeds the same mono-48-kHz mixer. This venue
(WSL2: no PipeWire daemon, no audio device) executes none of it, so row 30 is
where it is run. The simple-stream API captures the sink mix *including* this
client's own playback and exposes no per-process exclusion, so a share that
plays the meeting's own audio back is expected to echo; that caveat is
documented, not prevented.

**Packaging and install (W2-L10).** `scripts/package-linux.sh` produces the
`.deb`, the portable `.tar.gz` and the `AppDir` (plus `SHA256SUMS`);
none of them was installed here, because the WSL2 venue is not a desktoped
package target and the packaging run only builds and extracts. Row 31 is the
install check on a native Ubuntu/Debian desktop; the optional runtime packages
are `libpipewire-0.3-0` and `xdg-desktop-portal`, both `Recommends`, both
reached through `dlopen`.

**GPU frame path (W2-L11).** The tile now uploads NV12 (luma + interleaved
`Rg8` chroma) and packed RGBA/BGRA as well as I420, applies a per-frame
Rec.601/709 matrix, recycles plane buffers through a bounded pool, ships with
MSAA off by default (FIX-L8: live A/B/C proof showed fullscreen/display smooth
on both settings, so None is the safe default; `OPENROOM_MSAA=4`/`1`/`on`/`true` opts in),
and asks for the per-vsync frame clock while the picture moves, continuously
while a live meeting has publishers/presenter, and in a live meeting while
fullscreen (FIX-L6: the Tick no longer marks a new picture presented before the
subscription pass, and fullscreen keeps the pump so a DX12 present that does
not compose on the `Resized` redraw is re-presented per vsync; the lobby never
pumps). Encoding is hardware-accelerated where available (W2-L12: Windows
Media Foundation H.264 MFT under Auto, transparent OpenH264 fallback;
OPENROOM_HW_VIDEO=0 forces software; the MF decoder stays opt-in via
OPENROOM_HW_DECODE=1 because this host's sync decoder MFT blocks in ProcessOutput;
Linux VA-API is probe-only in this turn). The start log and the 10 s
`screen send` / `video send` lines print `backend=mf-hw|openh264` so the
active path is visible live. The two new shader shapes have no live producer yet (the
camera and screen adapters still reduce to I420), so rows 32-33 are where a live
Stage checks the redraw pacing and the MSAA default; the frame-shape branches
themselves are covered by the unit tests and not by a live capture here.

| # | Do | Expect | Status |
|---|---|---|---|
| 21 | Windows, two monitors attached: share one from the dock's picker, then stop and share the other | the far end sees the chosen monitor at a readable resolution, the local Stage shows the same capture, stop restores the camera tile, and the second share opens the monitor just chosen | UNVERIFIED |
| 22 | Linux/Wayland: share through the PipeWire portal | the picker appears once, the chosen surface is shared, and cancelling does not hang the meeting | UNVERIFIED |
| 23 | Share a monitor that is playing video | frame rate and motion are usable; the share does not stall the receive path | UNVERIFIED |
| 24 | Share while a second monitor is attached, then unplug it | the share survives or degrades to a documented fallback, not a black tile | UNVERIFIED |
| 25 | Share a top-level window, then close it from its own title bar | the far end saw only that window (never the sharing client's own Stage), and the dock says `RoomShareWindowClosed` in neutral ink with one Dismiss - no error line | UNVERIFIED |
| 26 | Press Share with two monitors and several windows open, then Refresh | the picker lists a Screens section and a Windows section every time, Refresh re-reads both, and Cancel closes it without starting a share | UNVERIFIED |
| 27 | Windows product build (`audio-device`): share a monitor while Chrome plays a YouTube video, with "share system audio" ticked | the far end hears the video and the presenter's voice, but not an echo of the room's own participants | UNVERIFIED |
| 28 | While sharing with system audio on, mute the microphone | the video's audio keeps playing to the far end; only the voice stops | UNVERIFIED |
| 29 | Toggle "share system audio" off mid-share, then on again | the music fades out and back in without a click, and the dock shows no error line | UNVERIFIED |
| 30 | Linux/PipeWire build (`audio-pipewire`): share a monitor while a player plays audio, with "share system audio" ticked, then toggle it off and back on | the far end hears the machine's playback mixed with the presenter's voice, and the toggle produces no click; the far end is *allowed* to hear this client's own playback echoed (the sink mix has no per-process exclusion), which the docs state rather than prevent | UNVERIFIED |
| 31 | Linux, native Ubuntu or Debian: `sudo apt install ./openroom-desktop_0.1.0_amd64.deb`, launch from the application menu and run `openroom-desktop --version`; then `sudo apt remove openroom-desktop` | the app appears in the menu with its icon (grouped under a single launcher by `StartupWMClass`), launches, and `--version` matches the package's commit and feature set; `apt remove` leaves nothing behind | UNVERIFIED |
| 32 | Fullscreen a Stage (moving YouTube share, then a still picture), move the mouse and drag the window while fullscreen and windowed, then let a new frame arrive on a still picture | entering/exiting fullscreen never freezes on a stale or blank surface (in a meeting the per-vsync pump keeps presenting while fullscreen, FIX-L6, so app CPU at the present cadence while fullscreen is expected); mouse-move/drag/resize never stalls playback; windowed playback presents every arriving frame at full cadence with no mouse input (FIX-L7 continuity pump while publishers/a presenter are live, at the present cadence); with no publishers/presenter (alone, lobby, synthetic) and a still picture the app stops repainting at the monitor rate | UNVERIFIED |
| 33 | Launch the default build on a Stage with rounded panel edges and a 1:1 share, enter Fullscreen, then relaunch with `OPENROOM_MSAA=4` for comparison | the default build runs with MSAA off (live A/B/C proof at FIX-L8: display and Fullscreen smooth on both settings, so None is the safe default) and Fullscreen entry does not freeze; only `OPENROOM_MSAA=4`/`1`/`on`/`true` turns MSAAx4 on | UNVERIFIED |
| 34 | FIX-L12 T1: from Chrome, share a YouTube tab into a room where `openroom-desktop` is also present (default env, then relaunch once with `OPENROOM_HW_DECODE=1`) | the desktop Stage renders the moving shared screen in both runs within seconds; with `OPENROOM_HW_DECODE=1` the log shows the one-time `mf-hw decoder selected` line and, if the hardware decoder wedges, a `timed out; falling back to OpenH264` line — never minutes of black frames with no decode line | UNVERIFIED |
| 35 | FIX-L12 T3: from openroom-desktop share a Chrome window playing YouTube; shrink the window, minimize ~10 s, restore, expand, Maximize, toggle YouTube Fullscreen (`F` then `Esc`), then stop the share | the far end's framing tracks the window at every step (10 s `screen send` lines: `w=`/`h=` follow the window, `recreates` increments on size changes, back to the full box after expand/fullscreen), with `backend=mf-hw`, `dropped=0`, `encode_errors=0`; a stop/restart is not needed to heal the size | UNVERIFIED |
| 36 | W2-L13: join a room with 10+ participants (or spin up bots), then PageDown/PageUp through the gallery and start a screen share | only the active page's tiles decode (10 s `media snapshot` shows `hidden_slots > 0` growing past one page while `hidden_decode_skipped` climbs, audio of off-page peers still audible), pager bar (`Prev` / `Page X / Y` / `Next`) appears only above one page and is absent in a <=9-person room, flipped-to tiles paint within a keyframe or two, and the Stage share never freezes or demotes across page flips | UNVERIFIED |
| 37 | W2-L14: after a clean rebuild, run `.\scripts\kpi-gate.ps1` (Windows release tier) and confirm the KPI ledger prints PASS for every row including `windows_mf_hw_720p_encode_ms_avg <= 15` and both binary ceilings, with a JSON receipt at the `-ReceiptOut` path you pass | exit code 0, no FAIL/MISSING rows, `openroom-desktop.exe`/`openroomd.exe` stamp the current HEAD; any FAIL names the exact KPI to investigate (never edit thresholds to make it pass without a receipt note) | UNVERIFIED |
| 38 | W2-L15: open Settings from Lobby and from an active meeting (incl. while screen sharing); switch mic/speaker, play Test Speaker, toggle RNNoise and AEC3 mid-call, flip Hardware Video Acceleration Auto -> GPU -> CPU; quit, relaunch, and unplug the saved mic/camera | changes apply live with no room drop or fullscreen freeze (screen-share flip lands an IDR within a frame, Chrome never freezes), Test Speaker chimes on the selected output, toggles persist across relaunch, a missing saved device falls back to Default without losing other picks, and Esc closes Settings before exiting Fullscreen; with `OPENROOM_HW_VIDEO=0` exported the badge shows the env override on launch | UNVERIFIED |
| 39 | W2-L16: in a meeting with a second peer, toggle Wi-Fi off for ~10 s then on; repeat with a Wi-Fi<->4G-style network switch if available, then kill connectivity for over a minute and press Leave during Reconnecting | the chip shows Reconnecting (attempt N) without leaving the meeting screen, media resumes within seconds of the network returning (no Lobby bounce, no roster ghost for your name), the badge settles back to Good only after sustained recovery, Leave during Reconnecting exits cleanly at once, and an exhausted budget shows the terminal banner with working Retry/Leave | UNVERIFIED |
| 40 | W2-FnF-1: in a fullscreen meeting (with a second peer), press Esc three times; repeat the first two presses with Settings open; then exit fullscreen manually and press Esc once more in the windowed meeting | Esc #1 exits fullscreen and stays in the meeting, Esc #2/#3 are no-ops (still in the meeting, never thrown to Welcome/Lobby); with Settings open Esc closes Settings first, the next Esc exits fullscreen, and a further Esc does nothing; a windowed-meeting Esc is a no-op — the meeting is left only via the dock Leave button. K5 note (label and meaning from the FnF-2 task brief — no standalone K5 definition found in docs/ or git log when searched for this pass): Prejoin 2nd Esc returning to Welcome accepted as minor/deferred | PASS (Operator Verified on cb681fd) |
| 41 | W2-FnF-2: in a meeting, toggle AEC3 and RNNoise off and on in Settings while watching the log; switch mic and speaker mid-call; press Test Speaker in-meeting; run an echo check with a headset, then with open speakers and Chrome playing | each AEC3/RNNoise flip logs one `audio dsp toggled aec3=<bool> rnnoise=<bool>` line and the periodic `audio send` line flips its `canceller=`/`ns=` labels to `off`/`aec3`/`rnnoise` as appropriate; mic/speaker switches keep audio flowing and log `audio mic switched`/`audio speaker switched`; Test Speaker chimes in-meeting (a failure logs `speaker test failed`); with a headset there is no audible echo of the far end, while open-speaker echo with Chrome playing is the known external loop (Chrome is not in the AEC reference). K3 note (label and meaning from the FnF-3 task brief — no standalone K3 definition found in docs/ when searched for this pass): K3 speaker switch did not refresh selected speaker in Settings (`audio speaker switched` absent in `3bcb4ff` log) — accepted/deferred for future follow-up if needed | PASS (Operator Verified on 3bcb4ff) |
| 42 | W2-FnF-3: in a meeting with the camera ON and a second peer/viewer present, force a Tier-2 rebuild (kill the network longer than the debounce while signaling stays alive, or a publisher-death scenario you can induce); confirm the camera resumes without toggling it; repeat with the camera OFF at rebuild time | the second peer (and a Chrome viewer) sees the camera resume after the rebuild with no camera toggle, and the log shows exactly one `tier2 reconnect camera publisher reattached enabled=true` line for that rebuild; with the camera OFF the video stays off (nothing is sent) and the log shows `tier2 reconnect camera publisher reattached enabled=false`, and a later toggle-on resumes publishing with no second reconnect; FnF-3b update (same live retest, after a network drop long enough that the server evicts the seat — no grace — so the reopen first gets HTTP 401 unknown participant credential): exactly one tier2 reconnect minted fresh credential after HTTP 401 old_id=... new_id=... line (ids only, never tokens), the camera then resumes at the second peer and the Chrome viewer (2 peers) with no camera toggle, the roster/participant list shows a single entry for this desktop (same display name, no stale ghost duplicate), a creator-host reseats as Guest (host powers gone, display name retained), and a host-kicked desktop never reseats (no minted line; terminal Removed); camera-OFF variant: video stays off after the reseat | PASS (Operator Verified on c61c51b; Relay #1/#2) |
| 43 | W2-FnF-4: in a meeting on a clean link, read the header network chip; then degrade the link (phone hotspot / lossy Wi-Fi / throttled network) until the chip changes; then restore the clean link; finally drop the network long enough to enter Reconnecting | on the clean loopback the chip reads Good with a live RTT suffix (for example `Good connection · N ms`, loss omitted while <0.5%); on the degraded link the chip moves to Fair or Poor after a few seconds with metrics shown (RTT ms and/or loss % suffix, never a fake 0); on recovery it returns to Good; while Reconnecting the chip shows the plain Reconnecting word with the attempt count and no metrics suffix; Disconnected likewise stays a plain word. Operator-verified per brief on 222f518: rtt_ms=28.45, localized badge, Reconnecting precedence across Tier-2 Relay, and OPENROOM_NET_STATS=off plain-badge control | PASS (Operator Verified on 222f518) |
| 44 | W2-FnF-5: share your own WGC window/monitor, press F to go fullscreen and F again to come back, then Esc out of fullscreen while still sharing; repeat F/Esc-out with a remote share fullscreen; type f in the focused chat composer, then with the chat panel still open but the composer blurred press F, then close the panel and press F; press Ctrl+F; hold F for ~2 s; finally try to enter/exit fullscreen externally via the OS/window chrome and then use F, Esc and the Stage button | the far end keeps receiving throughout (no share stop/restart needed, frames continue across every toggle); remote-share fullscreen exits on F and on Esc; typing f in the focused composer shows the letter and never toggles, F with the panel open never toggles, and F toggles again once the panel is closed; Ctrl+F does nothing; a held F does not flap the window on and off; the OS-external probe result is recorded (if the OS took the window fullscreen/windowed behind the app flag, note which key/button healed it - that decides any resync follow-up, none shipped) | PASS (Operator Verified on cd65a0f; brief-supplied operator details K1-K4: F/Esc + repeat guard + overlay suppression + WGC mf-hw 30fps dropped=0 + clean Alt+Tab probe) |
| 45 | W2-FnF-6: from Chrome share a window/tab into a room with openroom-desktop present (default env), watch the shared screen for smoothness; then relaunch with `OPENROOM_HW_DECODE=1` and watch again; keep the desktop log open throughout | the Chrome share renders smoothly on the Stage in both runs (no micro-stutter); with `OPENROOM_HW_DECODE=1` the log shows one `video decode backend selected stream=screen slot=.. backend=mf-hw mft=..` line per slot on change and the ~10s `decode receive stream=screen slot=.. backend=.. frames=.. decode_ms_avg=.. backlog=..` lines for the screen slot; stderr stays clean of candidate spam beyond the one step-named NVIDIA rejection line (0xC00D36B2 at ActivateObject, Intel selected thereafter) | PASS (Operator Verified on 94998ae) |
| 46 | W2-FnF-7 + FnF-4b: (a) relaunch the desktop once with `OPENROOM_HW_VIDEO=0` and once with `OPENROOM_HW_VIDEO=0 OPENROOM_HW_DECODE=1` (a meeting with a second peer sending video and sharing a screen), watching stderr; (b) in a clean meeting read the header network chip's `ms` number for ~1 min on localhost, then degrade the link until the tier word changes | (a) no raw `codec_mf:`/`hw_codec:` fallback spam on stderr in either run; the screen-share slot logs one `screen: video encode on OpenH264` INFO line carrying `reason=env_disabled` in both runs, and the decode slot logs its own `hardware decode disabled by OPENROOM_HW_VIDEO=0` INFO line in the `OPENROOM_HW_VIDEO=0 OPENROOM_HW_DECODE=1` run only (with the opt-in unset there is nothing to suppress); openh264 selected for BOTH encode and decode (no MF/MFT codec probe, no `mf-hw`); (b) the displayed `ms` stays calm (no wild second-to-second jumps) while the tier word still flips to the degraded tier on a real change | PASS for (a) env-forcing + clean logs (Operator Verified on 49602ca); (b) UNVERIFIED |
| 47 | W2-FnF-7c live verification (rewritten from the FnF-7b row; the FnF-7b occlusion-banner check is removed - operator ruling: banner clutter, replaced by the auto-restore + bring-to-front in (c)): (a) open the share picker with 5+ applications open, including minimized windows and background windows; (b) with Brave, Chrome, Edge and Firefox windows open (several tabs each, including two tabs with the same title), open the picker, then pick a non-active tab; (c) maximize openroom-desktop with the OS window buttons (not fullscreen), then start a window share from the dock picker; repeat with openroom-desktop fullscreen; (d) share a monitor on this single-monitor machine; (e) relaunch with `OPENROOM_HW_VIDEO=0`, share a moving video (YouTube) for a few minutes and read the 10 s logs throughout; (f) relaunch once with `OPENROOM_SCREEN_MAX_HEIGHT=540` and share a 1080p source, and once with `OPENROOM_SHARE_EXCLUDE_SELF=0` and share this monitor, then restore the defaults | (a) the Windows section lists every open window, minimized ones included and tagged with the Minimized pill, background windows included - nothing missing in the 5+ apps test; (b) the Browser Tabs section lists every tab of the Brave/Chrome/Edge/Firefox windows, the tab each browser is showing tagged with the Active pill; picking a tab switches that browser to it and shares its window; with two same-title tabs, the clicked one is the one activated and shared; (c) the share starts with openroom-desktop auto-restored from OS Maximized and from fullscreen alike, the shared window comes to front and keeps rendering (no OccludedBySelf freeze; Chromium keeps rendering); (d) openroom-desktop is completely invisible in the monitor capture and the WDA readback logs `hwnd=`/`actual=0x11`; Chrome's self-capture mirror on one monitor is expected OS behavior, not a defect; (e) smooth playback, dropped near-0 on real motion at the 2.5M SW tier (RC skips may still occur on extreme synthetic motion; governor transitions must be rare/slow, no flip-flops) - interval transitions land minutes apart with a single INFO line per change; (f) the shared picture's height is capped at 540 in the log (`w`/`h`) and on the far end, and with `OPENROOM_SHARE_EXCLUDE_SELF=0` this window reappears in the monitor capture (negative check) and is gone again after restore | PASS |
| 48 | W2-FnF-7d live verification (tab-lock privacy pause): (a) TH1 on real Chrome/Brave - share a browser tab, then switch to another tab in the same window, switch back, navigate inside the shared tab, press F on a YouTube share and F11 in Chrome, then close the shared tab; confirm the never-leak check from a second (web) client throughout; (b) TH2/TH3 - a Window share follows a tab switch but stays window-locked across an app switch, and a Monitor share is unchanged; (c) relaunch once with `OPENROOM_SHARE_EXCLUDE_SELF=0` and share a monitor, then restore the default; (d) launch isolated Chrome with `--user-data-dir=<temp-zr-chrome-no-occlusion> --disable-features=CalculateNativeWinOcclusion --disable-backgrounding-occluded-windows --disable-renderer-backgrounding`, confirm in `chrome://version` Command Line, then share it at 1080p HW and with `OPENROOM_HW_VIDEO=0` 720p SW | (a) the remote freezes on the last verified frame of the shared tab and never shows the new tab (checked from the second client); the dock shows the paused notice with Return-to-shared-tab, which reactivates the share; in-tab navigation keeps streaming; YouTube F fullscreen and Chrome F11 keep streaming; closing the shared tab ends the share cleanly (TabClosed) with WDA restored; (b) the Window share follows the tab switch and stays on its window across an app switch; the Monitor share is unchanged; (c) the affinity INFO reads `exclude_active=false wda_supported=true`, no auto-restored INFO appears while this window is normal (it appears only after maximizing/fullscreening openroom-desktop then sharing), and the `tab-lock initialized` line appears at INFO on a browser-tab share; (d) `chrome://version` Command Line confirms all 3 flags, and the isolated Chrome renders smoothly at 1080p HW and 720p SW (`OPENROOM_HW_VIDEO=0`) fullscreen in Zoom Web | UNVERIFIED |
| 49 | W2-FnF-7e live verification (ALT+TAB + tab-close): (a) Tab share -> YouTube Fullscreen (F) -> exit Fullscreen verify still Active/streaming -> Ctrl+W close YouTube tab -> verify 0 leaked Zoom Web frames (second client) and TabClosed ends share within ~0.5-0.8s (TargetMissing INFO logs visible); (b) Tab share without fullscreen -> Ctrl+W immediately -> TabClosed stops cleanly; (c) Tab share + Window share, HW mf-hw and SW (OPENROOM_HW_VIDEO=0 relaunch) -> YouTube Fullscreen <-> Zoom Web Fullscreen rapid ALT+TAB >=10 times -> share never drops (logs may show recovered spurious closes / wgc capture recovered via re-attach, no share end); (d) genuine close (Alt+F4 or X on shared window) -> share stops promptly, log reason="hwnd_destroyed" | (a) the share stays Active/streaming after the F exit; after Ctrl+W, 0 leaked frames reach the second client and the share ends (TabClosed) within ~0.5-0.8 s with TargetMissing INFO logs visible; (b) the share ends cleanly with no leak; (c) the share never drops across >=10 rapid ALT+TAB toggles in both HW and SW runs (recovered spurious-close / wgc capture recovered via re-attach logs are allowed; no share end); (d) the share stops promptly and the log carries reason="hwnd_destroyed" | UNVERIFIED |
| 50 | W2 master remediation live verification (audio/camera/codec/desktop, over b205a8b): (a) Windows real MF camera - normal and padded-stride footage correct (not skewed); a negative-stride (bottom-up) driver camera is expected to FAIL to open cleanly with no usable format, never skewed/scrambled rows; toggle camera off/on mid-meeting; (b) QSV/NVENC/AMF smoke - share encode and HW decode of a remote share on each available vendor, watch for stream-change retries / pump stalls in the log; (c) Linux PipeWire desktop - webcam auto-connects on join (WirePlumber), colours/geometry correct for multi-plane formats, camera off/on; (d) Linux V4L2 webcam - switch camera off then on and confirm frames resume (re-queue path), unplug/replug mid-preview; (e) AEC voice check - headset and speakers/laptop mics: far-end echo cancelled on the real acoustic path, own voice not gated or distorted in double-talk | (a) footage upright and unskewed at the negotiated size; negative-stride camera refuses to open cleanly (expected - no row-flip is attempted); off releases the device and the light goes out, on resumes frames; (b) encode/decode run on the HW vendor with no wedged pump (no minutes-long stalls, no silent black share); (c) the PipeWire camera appears without manual routing and the picture is not swapped, tinted or half-height; (d) frames resume after off/on without a restart, and a replug recovers by itself within the supervisor budget or parks at camera unavailable - retry; (e) the far end hears no echo of itself on open speakers, and your voice survives double-talk (not suppressed like echo) | UNVERIFIED |
| 51 | W2 dot3 Row50 fixes live verification (over 5e85539): (a) join cycle on the live server - join, publish, share, leave, rejoin - watching the server log for `Time went backwards` warns (expect none); (b) start a hardware camera/screen share on QSV and watch the first frames - no `E_UNEXPECTED` first-frame warn/drop in the log, picture arrives; (c) confirm the NVIDIA candidate still rejects cleanly at ActivateObject (0xC00D36B2) and falls through to Intel QSV with one rejection line per encoder selection (a second selection after a fallback rejects once more; expected by design, not a failure); (d) close the window cleanly mid-meeting - the desktop log shows the `window close requested` INFO entry line followed by the `iced application exited (normal termination)` INFO line; (e) media-worker panic hook line - do NOT induce a panic in the prod path; verifiable only in a deliberate fault-injection build (owner-verifiable only) | (a) zero `Time went backwards` warns across the join cycle; (b) first frame arrives on QSV with no E_UNEXPECTED warn/drop (a single startup transient retry that self-recovers with no visible stall is acceptable - record what the log actually shows); (c) exactly one clean NVIDIA rejection per encoder selection then QSV selected, no candidate spam; (d) both INFO lines present in order on a clean close, and the meeting leaves cleanly; (e) UNVERIFIED by design in prod - only a fault-injection build may check the hook line. Row51 live run 2026-12-16: A/B1/C PASS, B2 FAIL (QSV first-frame E_UNEXPECTED -> OpenH264 fallback x6, zero steady mf-hw sends) - remains UNVERIFIED, see receipt addendum; row51-run-2 (d0dd6fb): B1/B2/C PASS live, A FAIL - Desktop A heap-corruption exit 0xC0000374 without close chain - remains UNVERIFIED, see receipt S8; row51-run-3 (2026-12-16, d0dd6fb binaries): all 5 gates PASS incl. Auto-mode B2 + trigger stress survival, 0 dumps - VERIFIED, see receipt S9 | VERIFIED |

## 6. What to report back

Failures are worth more than passes. Copy and fill:

```
machine (CPU/GPU/RAM, Windows build):     commit:
rows run: ___-___            date:
camera: model, negotiated WxH @ rate ___   pulled __/60 (empty __), luma __..__
mic: device, level at speech ___          mute/unmute: ok / ___
echo: rows 9-11 pass/fail, headset-only mode shown: y/n
windows: rows 12-13 and 15-20 pass/fail (row 14 verified for the device path); scaling; IME; installer size ___ MB
screen share: rows 21-26 pass/fail; which monitor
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
- **The native Windows audio round was accepted on `1b762cc` (2026-11-27).** The
  operator ran an 8-minute native meeting (`OPENROOM_PUBLISH=mic`, `OPENROOM_CAMERA=real`,
  Chrome's camera and microphone blocked so the native client owns them): the
  `be37b58` "xè xè" buzz is **gone at 0–80 % volume**, the real MF webcam plus the
  `q` <-> `h` simulcast switch ran clean (`lost=0`, `retries=0`), and a 4-tap
  `capture_diag` ear check — the tool's four raw f32 stage taps, each wrapped to
  WAV for playback — shows the residual static only in the **first ~1 s** of each
  capture (the mic-open/AGC transient), clean afterwards in all four stages.
  Row-by-row evidence: [`status-ledger.md`](status-ledger.md) §"Windows-native
  audio acceptance on `1b762cc`". The A3 busy-camera banner was **not**
  re-triggered (row 4c stays the operator's external-app test); rows 9–11 (echo),
  15–20 (Windows UI/IME/installer) and 21–24 (screen share) stay open.
- **Microphone hiss at 90–100 % headphone volume (Track 1A, addressed).** At high
  output volume the unprocessed microphone noise floor was audible ("xì xì",
  continuous, *not* the popping Step 4 fixed and *not* the buzz the MMCSS change
  removed). Track 1A now ships **noise suppression on by default** (the pure-Rust
  RNNoise port behind `OPENROOM_NS`; `off`/`none` is the A/B control) plus the 500 ms
  startup fade; there is still **no noise gate**. The by-ear acceptance is §3a /
  row 9a above; the device-side measurement is
  [`perf/raw/windows-native-audio-ns-2026-11-27.txt`](perf/raw/windows-native-audio-ns-2026-11-27.txt),
  and the roadmap row and ledger section are
  [`feature-roadmap.md`](feature-roadmap.md) Track 1 and
  [`status-ledger.md`](status-ledger.md) §"Track 1A".
