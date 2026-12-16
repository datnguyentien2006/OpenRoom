# Desktop client — architecture and milestone plan

**Status:** M0 done (commit `a547ce0`). M1 done (commit `fa79b9f`, gate PASS:
235 tests in each auth mode, clippy `-D warnings`, deny, audit) with two
measured misses, both reported rather than relaxed: idle RSS is over its 120 MiB
target on a machine whose renderer is software, and the 25-tile frame budget is
met in most runs and missed in some on the same commit. The numbers and the
causes are in [`perf/desktop-budgets.md`](perf/desktop-budgets.md); the
accessibility gaps are in [`desktop-a11y.md`](desktop-a11y.md); the
image-vs-shader decision is
[`adr/0024`](adr/0024-yuv-shader-vs-rgba-images.md). M2 is in progress.

**Since M1:** ADR-0024's shader landed (`crates/openroom-desktop/src/tile.rs`) and
closed the frame miss — 3.19–3.68 ms p95 with 0.00 % of frames over budget, grid
RSS down to 173 MiB from 460–542. Idle RSS is unchanged at 129.2 MiB, which is
its named cause and not the grid.

**M2 so far:** the receive path exists and is tested end to end. A subscriber
session (`openroom-client-media::session`) offers one video and one audio m-line per
participant it names, exchanges SDP through a `Signaller` the app implements,
then pumps a real UDP socket. The SFU answers in the *client's* order — the offer
carries the participant list (`OfferBody::wanted`) and the server refuses a list
it cannot serve exactly, because the answer's m-lines map to people positionally.
Software H.264 decode (`openroom-client-media::decode`) turns the forwarded Annex-B
access units into `YuvFrame`s through Cisco's OpenH264, reporting
`DecodePath::Software` so the milestone's software/hardware split has a place to
count from. Audio decode (`openroom-client-media::audio`) does the same for Opus
through the pure-Rust `opus-pure` — no system library to find
([ADR-0025](adr/0025-opus-in-rust-not-libopus.md)) — decoding into the `Pcm`
shape `Playback` takes and concealing a lost packet rather than failing. The
tests that tie these together publish an encoded picture and an encoded tone,
send them through the real SFU over loopback UDP, and decode both back.
Audio *out* is half done: the policy half is the mixer
(`openroom-client-media::mixer`) — sum every participant, silence rather than a
stall, bounded latency, a counted rail — and it is tested without a device; the
device half landed at M2 behind the default-off `audio-device` feature — cpal's
ALSA host through WSLg's PulseAudio, 20 streams for ten minutes with 3 device
underruns ([ADR-0026](adr/0026-audio-out-mixer-now-device-later.md)'s amendment)
— so `playback::NullDevice` is what the default build links and the real speaker
is one feature flag away.
The decode report the milestone's gate names also exists, as a value
(`openroom-client-media::report`): units, frames and errors per codec per path, plus
the gaps and keyframe requests around them, with the split asserted on real
pictures in the SFU-backed test.
The pieces are held together by `openroom-client-media::pipeline` — one
`session → decoders → mixer` unit with the slot index as the join key, so a
participant's id, decoder, mixer stream and policy priority cannot drift apart —
and the meeting screen now runs it. `openroom-desktop::media` owns a thread that
reads the room's roster, subscribes to it, decodes what arrives, fills a device
buffer every tick, and publishes a `Stats` snapshot (the decode report, the
mixer's counters and the governor's decision) to the UI while the newest decoded
picture per slot travels through a shared buffer rather than a message per
frame. The meeting screen draws those pictures once they arrive (`grid.live.*`)
and shows the report and the governor's pressure in its header; the synthetic
grid stays the fallback when there is no credential to subscribe with, so the M1
budget still measures the renderer alone. The layer policy
(`openroom-client-media::policy`) is a pure, hysteresis-driven governor — hidden
tiles are throttled and skipped before visible ones, visible before focused, and
a throttled stream drops whole GOPs rather than every other frame
([ADR-0028](adr/0028-throttling-drops-whole-gops.md)), so a degraded stream never
loses its reference chain — and
the app feeds it the *media thread's* own measured CPU
([ADR-0027](adr/0027-decode-budget-is-the-media-thread.md)), so a pipeline that
outruns its one-core budget degrades instead of stuttering, while a renderer bill
it cannot influence no longer demotes tiles.
**Measured:** the CPU/RSS half of the gate, against
[`perf/client-load.md`](perf/client-load.md) — a 19-publisher room with one
native receiver, 120 s runs on each of this host's two renderers. On the
**software** renderer (wgpu's default here, Vulkan → lavapipe) it reads
**98.5–109.0 % of one core in five of the six (55.9 % once)** — a **miss** against
the 0.82-core bar. On the **hardware** renderer this host also has
(`WGPU_BACKEND=gl GALLIUM_DRIVER=d3d12`, drawing on the Intel UHD) the same
client, same load, reads **28.9–30.5 %** — **inside the bar**, while still
decoding in software (`hardware_share` is 0.0 in every run; there is no VA-API
device). The bar was itself taken on hardware graphics, so the pair is
comparable, and the software miss is the rasteriser's bill rather than the
receive path's. Both runs, and the cause, are in
[`perf/desktop-budgets.md`](perf/desktop-budgets.md#the-same-client-on-the-hardware-renderer-inside-the-bar).
**Attributed, and the governor fixed:** the probe's per-thread split puts
**79 % of the software run's CPU in the software rasteriser** (16 llvmpipe
threads) and **14 % in the media thread** — and on hardware the rasteriser term
leaves the total entirely (the media thread reads 24.5 vs 26.7 %, with no
llvmpipe threads at all), which is the direct proof. The governor had been
reading the whole process, so it demoted every tile to protect a cost it could
not touch — 14 fps per slot and 1 162–1 222 decode errors. With ADR-0027's
thread-scoped input, `pressure` is 0, all 20 tiles are `Full`, decode runs at
28 fps/slot with **zero** errors, and the pipeline costs 0.26 of its 1.0-core
budget. See
[Where the CPU goes](perf/desktop-budgets.md#where-the-cpu-goes-the-process-split-by-thread).
**Carried out 2026-11-26:** the Windows halves now build and ran on this host's
native MSVC venue. The WASAPI audio backend opened the machine's real devices
(`48000 Hz, 2 ch, F32`), played a tone with 0 underruns and read the microphone,
and the Media Foundation camera adapter opened this host's camera through its
asynchronous reader ([receipt](perf/raw/windows-native-2026-11-26.txt)). What is
still **not done**: no meeting was joined (the in-meeting path stays
`desktop-manual-checklist.md` rows 12–13 and 15–20 — row 14's device path did
run), and a hardware decode path, which
this host cannot supply: it has no `/dev/dri` render node for VA-API, so
`hardware_share` is 0.0
for lack of a device. Hardware *rendering* is
no longer on this list: Mesa's D3D12 driver reaches the WSLg UHD through a window
under `GALLIUM_DRIVER=d3d12` (the default Vulkan path is lavapipe, which is why
the miss first appeared). See
[budgets](perf/desktop-budgets.md#the-hardware-renderer-this-host-has-and-the-two-ways-in).
**Client:** `crates/openroom-desktop`, iced 0.14.0, WSL2/WSLg for development. On
Windows the binary asks wgpu for DX12 unless `WGPU_BACKEND` names a backend, so a
`vulkan` run stays a one-variable comparison (the Vulkan run ended a Share click
in a hang that 2A-2.4B traced to a media-thread NVIDIA driver fault, not the
picker; the DX12 run shared for six minutes clean).
**Server:** unchanged, except that wire types move to `crates/openroom-proto`.

## 1. Crates and the arrows between them

| Crate | Holds | Must not hold |
|---|---|---|
| `openroom-proto` | every type that crosses the wire, `serde` only | rules, business logic, `tokio` |
| `openroom-client-core` | join/leave state machine, reconnect, roster, chat/hand, signalling client over injected transports | UI, iced, winit, wgpu, OS APIs, a window |
| `openroom-client-media` | str0m client against our ICE-lite SFU, layer policy, `Capture`/`Playback`/`Decoder`/`Encoder` traits, per-OS adapters behind `cfg` | iced, window handles, a mandatory camera |
| `openroom-desktop` | iced app, theme, screens, the 25-tile grid, binary | network protocol knowledge, raw str0m |

The graph is enforced by `crates/openroom-client-core/tests/layering.rs`, which reads
every member's `Cargo.toml`, builds the actual dependency graph and fails on a
forbidden edge — in either direction, including `[target.'cfg(..)'.dependencies]`.
The table is an allow-list, so a new crate or edge has to be added deliberately.

M0 status: the crates exist and the graph is enforced, but the arrows from
`openroom-desktop` are drawn when there is code travelling on them. Cargo warns on an
unused dependency and the gate turns warnings into errors, so M1 adds
`openroom-client-core` and `openroom-client-media` to the app's manifest with the first
screen that reads a join phase and the first tile that reads a frame.

**No async runtime.** Core is blocking, media is sans-io (`str0m`), iced owns the
main loop, and the app talks to both through channels. Rationale: start-up and
idle cost, and every layer stays testable without an executor.

## 2. Screens (M1)

```
welcome ──create──> share ──join (QR / code)──> pre-join ──> meeting (M2+)
   └────join (code)─────────────────────────────┘
```

- **welcome** — create a meeting, or join by code. Room-ID rules read from
  `/api/mode`, not hard-coded (`require_all_classes`, min/max length).
- **share** — the meeting code as QR (iced's `qr_code` widget) plus Copy buttons
  (link, code). One copy button per thing, feedback in the button label for 2 s.
- **pre-join** — display name, camera/mic state, "join as receiver" path. In M1
  there is no camera device yet, so the toggle exists and says so.
- **meeting** — M2. M1 builds the **25-tile grid** as a component and feeds it
  synthetic animated frames, so the grid's frame budget is measurable before any
  decoder exists.

Identity: anonymous mode only in M1 (`/api/mode` → `auth_mode: "anonymous"`).
The participant token lives in memory, never on disk; the password field (accounts
mode, later) is never logged.

## 3. Threads

| Thread | Owns | Talks to the UI by |
|---|---|---|
| iced main | model, view, theme | — |
| signalling | HTTP + WebSocket (core) | `mpsc` events, UI sends commands |
| media (M2) | str0m, sockets, decode, playback | frame handles + stats snapshots |

A stalled socket must not stall a frame: the UI never blocks on either worker.

## 4. Milestones

| Milestone | Content | Gate |
|---|---|---|
| **M0** | ADR-0023, workspace, `openroom-proto` extraction, layering test, gate wiring, deny/audit, budgets doc + scripts | `gate.ps1` green with the new crates. The Windows half (`cargo check` for `x86_64-pc-windows-gnu`) is **not done at M0**: the host's Application Control policy refuses every freshly built build script (os error 4551). Closed at M2 by a cross-check from WSL — all four client crates now compile for the target; see [ADR-0023 §Amendment](adr/0023-native-desktop-client.md) and [`perf/m2-closure.md`](perf/m2-closure.md) §4 |
| **M1** | iced shell: theme, welcome, share+QR, pre-join, 25-tile grid on synthetic frames, image-vs-shader decision, iced_test snapshots, one e2e flow, keyboard nav, Vietnamese, a11y gap | budgets measured on welcome + grid; **STOP** — done at `fa79b9f`: grid inside in 5 of 6 runs and 1 miss, welcome RSS over target and under the hard limit, causes in [`perf/desktop-budgets.md`](perf/desktop-budgets.md). The frame miss was closed immediately afterwards by ADR-0024's shader — 3.2–3.7 ms p95, 0 % over |
| **M2** | receive path: str0m client vs the ICE-lite SFU, H.264/Opus decode, audio out, layer policy, CPU/RSS against `perf/client-load.md` | decode-report split (software vs hardware). **Done so far:** the I420 shader (ADR-0024), the str0m receive session (`openroom-client-media::session`, tested against the real SFU over loopback UDP), software H.264 decode (`openroom-client-media::decode`, OpenH264), software Opus decode (`openroom-client-media::audio`, pure-Rust `opus-pure` per ADR-0025) — both codecs round-tripped through the live SFU — and the audio mixer (`openroom-client-media::mixer`, ADR-0026) with a device-less `playback::NullDevice`, plus the decode report (`openroom-client-media::report`) whose software/hardware split is asserted against the live SFU, the receive pipeline (`openroom-client-media::pipeline`) that holds session, decoders and mixer together, the decode-budget governor (`openroom-client-media::policy`), and the app's media thread (`openroom-desktop::media`) that runs the pipeline against a real room, publishes the report and the governor's decision to the meeting screen, and draws decoded pictures in place of the synthetic grid. **Measured, and the miss resolved:** the CPU/RSS measurement against [`perf/client-load.md`](perf/client-load.md) — a 19-publisher room, 120 s runs on both renderers. **Software** (Vulkan → lavapipe, the default): **98.5–109.0 % of one core in five of six (55.9 % once), a MISS against the 0.82-core bar. Hardware** (`WGPU_BACKEND=gl GALLIUM_DRIVER=d3d12`, the UHD through `/dev/dxg`): **28.9–30.5 %, inside the bar** — while still decoding in software; see [`perf/desktop-budgets.md`](perf/desktop-budgets.md#the-same-client-on-the-hardware-renderer-inside-the-bar). **Attributed:** the probe splits a window's CPU by thread — **79 % of the software run is the software rasteriser** (16 llvmpipe threads), **14 % the media thread** (decode + mix), and on hardware the rasteriser term leaves the total entirely — so the miss was the software renderer, not the receive path; see [`perf/desktop-budgets.md`](perf/desktop-budgets.md#where-the-cpu-goes-the-process-split-by-thread). **Fixed:** the governor was fed the whole process's CPU, so the rasteriser consumed its budget and it demoted every tile; [ADR-0027](adr/0027-decode-budget-is-the-media-thread.md) points it at the media thread's own CPU — `pressure` 0, all tiles `Full`, 28 fps/slot, zero decode errors, 0.26 of the 1.0-core budget. **Closed:** the OS audio device (ADR-0026 amendment, behind `audio-device`) and the M2 gate list — interop, long-run audio, the acceptance protocol and the Windows cross-check ([`perf/m2-closure.md`](perf/m2-closure.md)). **Still open:** a hardware decode path (no `/dev/dri` for VA-API) |
| **M3** | send path: capture traits, v4l2 + Media Foundation, simulcast q/h, mute/camera, PLI, host-mute, reconnect, AEC decision | Steps 1–3 done: ADR-0030 (codecs, budget, **AEC by measurement — pure-Rust NLMS, no package**), the synthetic sources + both camera adapters, the canceller and its receipt; manual checklist written, Windows parts UNVERIFIED |
| **M4** | roster, host controls, chat/hand/reactions (server side checked first), meeting clock | — |
| **M5** | long-meeting resilience: WebSocket reconnect, ICE restart, network change, OS sleep/resume, log rotation, mixed native+web rooms, the 20-participant soak, a11y status, docs | soak report in `docs/perf/`; the protocol is [`desktop-acceptance.md`](desktop-acceptance.md) |
| **M6** | Windows: cross-build, installer, signing per ADR-0001, tray/notifications | installer ≤ 30 MB |

The last two numbers follow the directive that closed M2: **M5 is resilience,
M6 is Windows**. The M0 plan had them the other way round (Windows as M5,
hardening as M6), and [ADR-0023](adr/0023-native-desktop-client.md) and
[ADR-0025](adr/0025-opus-in-rust-not-libopus.md) still read that way — those are
decision records and are not rewritten, so where either says M5 for packaging,
read M6.

Stop rules: a missed budget or a failed gate stops the milestone and is reported
with the number; no toolkit change, no silent workaround.

## 5. Design tokens

`docs/ui/design.md` is the source. The desktop theme is a translation of its
tokens (colour ramp, radii, type scale, spacing) into an iced `Theme`, not a
second design. One module, `theme.rs`, holds the tokens; screens reference
semantic names (`theme::surface`, `theme::text_muted`), never raw hex.

## 6. What M1 deliberately does not do

No real camera, no microphone, no echo cancellation, no remote video, no
recording, no E2EE (never claimed), no packaging. The grid is fed synthetic
frames on purpose: it isolates the renderer's budget from the codec's, which is
exactly what M2 then adds.

## 7. Text fields and names

A name is an identity, so `DisplayName` decides its stored form: NFC, counted in
grapheme clusters, with bidi controls and Unicode Cf format characters refused
([`openroom-domain`](../crates/openroom-domain/src/user.rs) `user.rs`). The web form mirrors the same rule before it posts, so the label in
the window and the server's roster agree on the composed form.

The input path is not the same claim. Rendering and paste of Vietnamese are
VERIFIED; typing with the Windows IME under WSLg FAILS (the first accented letter
is lost, pointing at WSLg's input forwarding, unconfirmed); the native Windows
TSF → winit → iced `Ime::Preedit`/`Commit` path is UNVERIFIED. The venue and the
exact checklist rows are in [`desktop-manual-checklist.md`](desktop-manual-checklist.md)
§4b. Never describe Vietnamese *typing* as working until row 16 is filled in.