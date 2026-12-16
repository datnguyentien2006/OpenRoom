# Feature roadmap — the canonical OpenRoom feature set, synced to `1b762cc`

This is the operator's roadmap for the product, written down once so later
rounds can plan against it instead of reconstructing it from the ledger. It is
**synced truthfully to `1b762cc`**: a row is *Shipped* only where a path in this
tree or a gate proves the capability, and the anchors below are real files. Where
the capability is the operator's intent rather than shipped code, the row says so
and it belongs to the planned tracks, not to §1.

Status words mean exactly this: **shipped** — the capability exists in the tree
and is exercised by a gate or a receipt; **present, not wired** — the control is
in the UI and deliberately inert; **planned** — nothing in the tree yet.

## 1. Shipped (Web and/or Desktop)

| Capability | Surface | Anchor |
|---|---|---|
| Accountless rooms with a host-chosen ID + optional passcode | Web + server | [ADR-0019](adr/0019-anonymous-identity-and-host-chosen-ids.md); `crates/openroomd/src/main.rs` |
| Auto QR code + copy ID / passcode / invite link | Web | `web/src/qr.ts`, `web/src/invite-link.ts`, `web/src/screens/share.ts` |
| Join by ID + passcode / link / QR | Web | `web/src/screens/welcome.ts` |
| Custom Unicode display name, duplicates allowed | Web + server | [ADR-0019](adr/0019-anonymous-identity-and-host-chosen-ids.md) |
| Configurable capacity (~20 default, 100 large tier) | Server | [ADR-0015](adr/0015-meeting-capacity-fixed-at-creation.md), [ADR-0020](adr/0020-deployment-limits.md), `openroomd.toml.example` |
| Unlimited meetings, or an optional 30-hour limit with warning + auto-end | Server | [ADR-0020](adr/0020-deployment-limits.md); `crates/openroomd/src/main.rs` |
| Server-synced meeting clock | Web + server | `web/src/screens/room.ts` |
| Idle room auto-close, ID release, room and join rate limits | Server | `crates/openroomd/src/main.rs` |
| Real-time H.264 + Opus over DTLS-SRTP | Both | [ADR-0009](adr/0009-media-codec.md), [ADR-0025](adr/0025-opus-in-rust-not-libopus.md) |
| 2-layer simulcast with per-receiver quality selection | SFU + desktop | `crates/openroom-client-media/src/simulcast.rs`; `docs/perf/s5-simulcast.md` |
| Mic / camera toggle — Web, and a **real MF webcam on Windows Native** as of `1b762cc` | Both | `crates/openroom-desktop/src/camera.rs`, `crates/openroom-client-media/src/camera_mf.rs` |
| Gallery grid + speaker mode | Web | `web/src/screens/room.ts` |
| Pre-join device preview & selection | Web | `web/src/screens/prejoin.ts`, `web/src/devices.ts` |
| Light/dark theme + EN/VI i18n | Web + desktop | `web/src/theme.ts`, `web/src/catalog.en.ts`, `crates/openroom-desktop/src/i18n.rs` |
| Participant roster with host / co-host / guest roles | Web + server | `web/src/screens/room.ts` |
| Host controls: mute, kick/remove, lock/unlock, transfer host, promote/revoke co-host | Web + server | [ADR-0018](adr/0018-host-mute-mode.md); `web/src/screens/room.ts` |
| Room mute modes (`allow` vs `strict`) | Web + server | [ADR-0018](adr/0018-host-mute-mode.md) |
| Kicked-user block + host re-admit | Web + server | [ADR-0017](adr/0017-removed-member-rejoin.md) |
| Automatic quality downgrade on a weak machine | Desktop | `crates/openroom-client-media/src/governor.rs` |
| Headset-only warning while AEC is off | Desktop | [ADR-0030](adr/0030-m3-codecs-and-send-path-budget.md); `crates/openroom-desktop/src/app.rs` |
| Noise suppression on the desktop send path (RNNoise, `OPENROOM_NS`) | Desktop | `crates/openroom-client-media/src/ns.rs`; receipt [`perf/raw/windows-native-audio-ns-2026-11-27.txt`](perf/raw/windows-native-audio-ns-2026-11-27.txt) |
| Echo cancellation **on by default** (pure-Rust AEC3, `OPENROOM_AEC=aec3`) | Desktop | [ADR-0030](adr/0030-m3-codecs-and-send-path-budget.md); `crates/openroom-client-media/src/aec3.rs`; receipt [`perf/raw/track1b-aec3-ear-check-2026-11-27.txt`](perf/raw/track1b-aec3-ear-check-2026-11-27.txt) |

The operator's list also has **end meeting**. At `1b762cc` that is a
server capability only, not a wired control: the host-only `RoomService::end`
exists (`crates/openroom-app/src/rooms.rs`) and the domain records `EndReason::Host`
(`crates/openroom-domain/src/room.rs`), but no HTTP route or UI button reaches it —
the shipped routes are lock, mute, release, remove, allow-back, host and co-host
(`crates/openroom-http/src/api.rs`). A meeting today ends by the server deadline or by
the idle timeout once it empties; wiring the button is Track 2.

## 2. UI present, not wired yet

The meeting overflow menu builds one `disabled` row per unimplemented tool, each
carrying the visible label and a `notWired` badge, so the control is inert in the
DOM as well as on screen (`web/src/screens/room.ts`, `buildMoreMenu`). It now
holds **Reactions**, **Polls**, **Whiteboard**, **Host tools** and **Dialpad**.
**Chat** and **Raise hand** are wired end to end and moved onto the control bar:
public chat over the room socket (`chat_send`/`chat`/`chat_history`) with an unread
badge, and a raise-hand toggle (`set_hand`/`hand_raised`) that badges the tile and
the roster; the side drawer holds Participants and Chat faces and the tiles carry
an active-speaker ring. **Screen sharing** was already wired. (The overflow's
`Host tools` row is inert, but the real host actions are reachable from the roster
panel — see §1.)

## 3. Planned roadmap — four tracks

### Track 1 — Audio DSP

**1A is shipped (2026-11-27).** The two things the `1b762cc` acceptance left open
(§"Windows-native audio acceptance" in [status-ledger.md](status-ledger.md)) are
now in every desktop send path:

- **Noise suppression** for the 90–100 % headphone-volume hiss, via the pure-Rust
  RNNoise port `nnnoiseless` 0.5.2 (BSD-3, 48 kHz / 480-sample frames, no C, no
  `build.rs`, no system package) behind `crates/openroom-client-media/src/ns.rs`.
  It runs **after** AEC and **before** the recorder tap and encoder; `OPENROOM_NS`
  selects it (`rnnoise` by default, `off`/`none` as the A/B control). On the real
  microphone it dropped the noise floor 18 dB in the first 500 ms and 43 dB in
  the loudest 100 ms window at **702.7 µs per 20 ms frame**
  ([receipt](perf/raw/windows-native-audio-ns-2026-11-27.txt)).
- **Startup fade** for the ~1 s WASAPI transient, in
  `crates/openroom-client-media/src/fade.rs`, applied on the capture side of
  `SendPath::drain_capture`, plus a 10 ms ramp after a mute. It holds **500 ms**
  (250 ms silent + 250 ms ramp) rather than the ~300 ms this list first named:
  the measured transient is ~1 s, so 500 ms removes its loud half without muting
  the caller for a whole second.

The device receipt is not an ear test; the operator's listener check
(`OPENROOM_NS=rnnoise` against `OPENROOM_NS=off` on one meeting) **passed on `8549d31`**
([checklist row 9a](desktop-manual-checklist.md)): the mic-open transient and the
between-phrase hiss are gone with RNNoise on, and the hiss returns with it off.

**1B is COMPLETE (2026-11-27).** Real AEC, off the old `headset-only` default: the
pure-Rust `sonora` 0.3.0 AEC3 (`crates/openroom-client-media/src/aec3.rs`, selected in
`crates/openroom-desktop/src/media.rs`) is now the **shipped default** (`OPENROOM_AEC`
unset); `OPENROOM_AEC=off`/`headset-only` opts back to `NoCanceller` with the dock
warning, and `OPENROOM_AEC=nlms` is unchanged. The operator's real-speech Windows
speakerphone ear check **passed** on `7dc7e7d`: **21.3 dB** measured echo
reduction (Round A `-27.2` vs Round B `-48.4 dBFS`), voice natural, at
`172.1 us` per 20 ms frame (~0.86 % of one core) — receipt
[`perf/raw/track1b-aec3-ear-check-2026-11-27.txt`](perf/raw/track1b-aec3-ear-check-2026-11-27.txt). `Nlms` in `crates/openroom-client-media/src/aec.rs` still fails 13 of 16
held-out perturbation cases (`docs/perf/raw/m3-aec-heldout-2026-11-23.txt`). The
research corrected
[ADR-0030](adr/0030-m3-codecs-and-send-path-budget.md): its "AEC3 is a system
package either way" conclusion covered only the C++ `webrtc-audio-processing`
crate, while pure-Rust AEC3 ports — `aec3` 0.4.0 and `sonora-aec3` 0.3.0 — exist
and build with no package.

The candidates were then measured on that set
([receipt](perf/raw/track1b-aec-candidates-2026-11-27.txt); harness
`docs/perf/raw/track1b-harness/`): `sonora` 0.3.0 and `aec3` 0.4.0 both cancel
echo (sonora clears the ERLE half on 11 of the 13 rows that carry an echo, aec3 on
6, against NLMS failing every perturbation) and both fail the preservation half on
every row (sonora −1.3 to −0.0 dB, aec3 as low as −22.2 dB against the +20 dB bar).
That is the set, not the canceller:
the AEC3 residual-echo suppressor removes the *synthetic* near end while the far
end is active, and NLMS — which has no suppressor — preserves it; aec3's drift and
200 ms-tail rows additionally keep residual echo. **So the
held-out set cannot gate an AEC3-class candidate**, and the trigger is now a
**real-speech Windows loop** — the headset-only vs speakerphone ear check — with
preservation measured against a real near-end talker. On the measurements to date
`sonora` 0.3.0 is the candidate to take into it; `aec3` 0.4.0 is the leaner
fallback. Offline harnesses stay
`crates/openroom-client-media/examples/aec_heldout.rs`,
`examples/aec_measure.rs` and `examples/capture_diag.rs`, plus the research-only
`docs/perf/raw/track1b-harness/`.

**Still open:** auto-reconnect after a network drop or system sleep.

### Track 2 — High-Sharpness Screen Sharing & Core Meeting Features (NEXT)

**This is the next milestone.** Public & private chat, Raise hand, Screen sharing,
Reactions, a Waiting room, and Request to unmute (the host asks a participant to
unmute). These fill §2's inert menu with real controls. Screen sharing is
sequenced first and held to a crisp-text + smooth-motion bar.

**Progress.** Screen sharing, in-meeting chat and Raise hand have landed (§2);
private chat, Reactions, the Waiting room and Request to unmute are still open.

**Screen-sharing progress (2026-11-28).** **Built end to end in the web client.**
The server side is the control plane (single presenter + policy, HTTP and
WebSocket fan-out) and the media plane (a dedicated OpenH264 screen profile, SFU
routing of a `Screen`-tagged m-line, and an RTP gate that admits only the
presenter's screen), with a measured crisp-text receipt —
[`perf/raw/track2a1-screen-codec-2026-11-28.txt`](perf/raw/track2a1-screen-codec-2026-11-28.txt).
The web client captures a display (`getDisplayMedia`, `contentHint: "text"`),
sends it as a second encoded track tagged `Screen` on a 1080p30 default with a 6
Mbit/s ceiling and a hysteretic automatic ladder (`1080p30 -> 720p30 -> 720p15`,
and back one rung at a time) on a weak path, and
draws the Stage; the browser gate `web/e2e/screen.spec.ts` shares through a real
`openroomd` and asserts the far side decodes it. The desktop client receives a shared screen and draws
the Stage (contain / 1:1 with a pan / fullscreen; `Cover` stays the grid tile's
fit), and its Windows display-capture backend
(`screen_wgc.rs`, feature `screen-wgc`, WGC over D3D11) opened this host's
primary display on 2026-12-02. The desktop **now starts a share too**: it has a
screen source when `OPENROOM_SCREEN` names one and, unset, opens the real display on
a build with the `screen-wgc` feature; pressing Share always opens a dock picker
listing the shareable targets - every attached monitor and every capturable
top-level window on a Windows capture build, the whole screen elsewhere - with
Refresh and Cancel, and the chosen one is captured; it offers a `Screen`-tagged
m-line, claims the room's presenter slot, opens that monitor or window on its own
capture thread and encodes it with the screen profile, and the presenter's own
frame draws on the Stage (a client cannot subscribe to itself). A window share
whose window closes ends as its own notice, not a failure. The capture loop is
paced to an absolute deadline, so it holds the 24 fps screen tier, and stamps
each access unit with the wall clock read when its picture arrived. The
always-open picker (screens and windows) and the closed-window end landed
2026-12-03. The state machine, offer shape, encoder thread, picker (screens and
windows), local preview and pacing are unit-tested, and the start path has been run end to end against a
live server with the synthetic source
([receipt](perf/raw/screen-live-2026-12-02.txt)); the picker, self-preview and
pacing postdate that run and are unit-tested only.

**System audio on a share (W2-L6).** The Windows desktop client can carry the
machine's own speaker output with a share. "Share system audio" in the dock
picker starts a WASAPI **process-loopback** capture of this machine's playback
- the client's own process tree is excluded, so the room's voices are never
re-captured - downmixes and resamples it to mono 48 kHz, and sums it into the
microphone frame **after** echo cancellation and noise suppression and
**before** the Opus encode. Music therefore never passes AEC/RNNoise, a
microphone mute silences the voice without muting the share, and a strict
host mute silences both. The capture runs only while a share is actually up,
the participant opted in and the platform has a backend; other builds draw the
control disabled with a localized notice. The ring, the mixer, the limiter,
the downmix and the format classifier are unit-tested on Linux, and the
Windows backend is type-checked on the MSVC host
(`cargo clippy -p openroom-client-media --features audio-device`, rc=0). **No live
Windows run with a real browser playing audio has been made**, so the by-ear
checks are on the manual checklist (rows 27-29) and stay UNVERIFIED.

**Remaining:** a live run from a real display (WGC through the wire, a monitor and
a top-level window, on Windows and Wayland), the Wayland PipeWire portal, and the
by-eye sharpness check on a real desktop (the codec bar is measured on synthetic
text, SH9). See
[`status-ledger.md`](status-ledger.md#screen-share--the-media-plane-and-the-two-client-halves-2026-11-28).

### Track 3 — Advanced meeting features

Meeting recording + video management (channels, 25 unique viewers, MP4 download),
Polls, Breakout rooms, Whiteboard, and live captions / subtitles.

### Track 4 — Packaging & ops

Accounts & login (deferred), a Windows installer, code signing
([ADR-0001](adr/0001-windows-code-signing.md)), a system tray, and desktop
notifications.

## 4. Honesty

- **Verified:** every path in §1 exists in this tree at `1b762cc` plus the Track 1A
  commit `8549d31` (`python3 scripts/claims-check.py` resolves them); the shipped
  rows are anchored to an ADR, a source file or a receipt, and the hardware/ear
  claims (`1b762cc` native audio, the real MF webcam, and Track 1A) are the
  operator's accepted runs recorded in [status-ledger.md](status-ledger.md). The
  Track 1A noise-suppression row is anchored to a receipt measured on the real
  microphone **and** the operator's accepted
  [row 9a](desktop-manual-checklist.md) ear check — not to prose. Track 1B's AEC3
  default (`sonora` 0.3.0) is anchored to the acceptance receipt
  ([`perf/raw/track1b-aec3-ear-check-2026-11-27.txt`](perf/raw/track1b-aec3-ear-check-2026-11-27.txt)),
  and the `build.rs` stale-stamp fix to the audit receipt
  ([`perf/raw/track1b-sonora-audit-2026-11-27.txt`](perf/raw/track1b-sonora-audit-2026-11-27.txt)).
- **Unverified / mock:** §2's controls are deliberately inert shells, not features.
  Track 1A's *listener* acceptance has now been run (`8549d31`): the receipt is a
  silent-room measurement of the noise floor, and the by-ear check is
  [`desktop-manual-checklist.md`](desktop-manual-checklist.md) row 9a, now
  **ACCEPTED**. Track 1B's AEC3 is now **verified on one machine's real acoustics**
  (the harness at `7dc7e7d`: 21.3 dB echo reduction); a 2-device live WebRTC
  speakerphone call is the only remaining optional follow-up.
- **Not done / blocked:** AEC is **no longer blocked** — AEC3 was promoted to the
  default after the operator's ear check (`7dc7e7d`). The optional remaining item
  is a 2-device live WebRTC speakerphone call. Auto-reconnect (§3, Track 1) still
  has no code in the tree.
