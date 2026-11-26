# Feature roadmap — the canonical Zoom-Rust feature set, synced to `1b762cc`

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
| Accountless rooms with a host-chosen ID + optional passcode | Web + server | [ADR-0019](adr/0019-anonymous-identity-and-host-chosen-ids.md); `crates/zoomd/src/main.rs` |
| Auto QR code + copy ID / passcode / invite link | Web | `web/src/qr.ts`, `web/src/invite-link.ts`, `web/src/screens/share.ts` |
| Join by ID + passcode / link / QR | Web | `web/src/screens/welcome.ts` |
| Custom Unicode display name, duplicates allowed | Web + server | [ADR-0019](adr/0019-anonymous-identity-and-host-chosen-ids.md) |
| Configurable capacity (~20 default, 100 large tier) | Server | [ADR-0015](adr/0015-meeting-capacity-fixed-at-creation.md), [ADR-0020](adr/0020-deployment-limits.md), `zoomd.toml.example` |
| Unlimited meetings, or an optional 30-hour limit with warning + auto-end | Server | [ADR-0020](adr/0020-deployment-limits.md); `crates/zoomd/src/main.rs` |
| Server-synced meeting clock | Web + server | `web/src/screens/room.ts` |
| Idle room auto-close, ID release, room and join rate limits | Server | `crates/zoomd/src/main.rs` |
| Real-time H.264 + Opus over DTLS-SRTP | Both | [ADR-0009](adr/0009-media-codec.md), [ADR-0025](adr/0025-opus-in-rust-not-libopus.md) |
| 2-layer simulcast with per-receiver quality selection | SFU + desktop | `crates/zoom-client-media/src/simulcast.rs`; `docs/perf/s5-simulcast.md` |
| Mic / camera toggle — Web, and a **real MF webcam on Windows Native** as of `1b762cc` | Both | `crates/zoom-desktop/src/camera.rs`, `crates/zoom-client-media/src/camera_mf.rs` |
| Gallery grid + speaker mode | Web | `web/src/screens/room.ts` |
| Pre-join device preview & selection | Web | `web/src/screens/prejoin.ts`, `web/src/devices.ts` |
| Light/dark theme + EN/VI i18n | Web + desktop | `web/src/theme.ts`, `web/src/catalog.en.ts`, `crates/zoom-desktop/src/i18n.rs` |
| Participant roster with host / co-host / guest roles | Web + server | `web/src/screens/room.ts` |
| Host controls: mute, kick/remove, lock/unlock, transfer host, promote/revoke co-host | Web + server | [ADR-0018](adr/0018-host-mute-mode.md); `web/src/screens/room.ts` |
| Room mute modes (`allow` vs `strict`) | Web + server | [ADR-0018](adr/0018-host-mute-mode.md) |
| Kicked-user block + host re-admit | Web + server | [ADR-0017](adr/0017-removed-member-rejoin.md) |
| Automatic quality downgrade on a weak machine | Desktop | `crates/zoom-client-media/src/governor.rs` |
| Headset-only warning while AEC is off | Desktop | [ADR-0030](adr/0030-m3-codecs-and-send-path-budget.md); `crates/zoom-desktop/src/app.rs` |

The operator's list also has **end meeting**. At `1b762cc` that is a
server capability only, not a wired control: the host-only `RoomService::end`
exists (`crates/zoom-app/src/rooms.rs`) and the domain records `EndReason::Host`
(`crates/zoom-domain/src/room.rs`), but no HTTP route or UI button reaches it —
the shipped routes are lock, mute, release, remove, allow-back, host and co-host
(`crates/zoom-http/src/api.rs`). A meeting today ends by the server deadline or by
the idle timeout once it empties; wiring the button is Track 2.

## 2. UI present, not wired yet

The meeting overflow menu builds one `disabled` row per unimplemented tool, each
carrying the visible label and a `notWired` badge, so the control is inert in the
DOM as well as on screen (`web/src/screens/room.ts`, `buildMoreMenu`). The
operator's headline three are **Chat**, **Screen sharing** and **Reactions**; the
same menu also holds Raise hand, Polls, Whiteboard, Host tools and Dialpad. (The
overflow's `Host tools` row is inert, but the real host actions are reachable from
the roster panel — see §1.)

## 3. Planned roadmap — four tracks

### Track 1 (NEXT) — Audio DSP

The next turn's work. Target the two things the `1b762cc` acceptance still leaves
(§"Windows-native audio acceptance" in [status-ledger.md](status-ledger.md)) and
move AEC off the headset-only default:

- **Noise suppression / noise gate** for the 90–100 % headphone-volume hiss. No
  NS crate is in the tree today (`Cargo.toml` audio deps are `openh264`,
  `opus-pure`, `cpal`); the leading candidate is the pure-Rust RNNoise port
  `nnnoiseless` (BSD-3, 48 kHz / 480-sample frames — matching the 10 ms capture
  period — no C or `build.rs`), with a hand-written spectral-subtraction / VAD
  gate as the dependency-free fallback.
- **~300 ms mic-open fade-in** for the ~1 s WASAPI startup transient (the 4-tap
  `capture_diag` check localises it to the first second of capture). The ramp
  belongs on the capture side of `SendPath::drain_capture`
  (`crates/zoom-client-media/src/send.rs`), armed at mic-open.
- **Real Acoustic Echo Cancellation**, moving off the `headset-only` default. The
  canceller is `crates/zoom-client-media/src/aec.rs` (`Nlms`, `NoCanceller`,
  `DelayEstimator`); the `ZR_AEC` switch and the once-a-minute counters are in
  `crates/zoom-desktop/src/media.rs`. `Nlms` is opt-in because the held-out set
  fails 13/16 perturbation cases (`docs/perf/raw/m3-aec-heldout-2026-11-23.txt`),
  so a real default needs more than flipping the switch.
- **Auto-reconnect** after a network drop or system sleep.

Insertion point and wiring for all four are in the `zr-work-research` brief for
this turn; offline testability is via `crates/zoom-client-media/examples/aec_heldout.rs`,
`crates/zoom-client-media/examples/aec_measure.rs` and
`crates/zoom-client-media/examples/capture_diag.rs`.

### Track 2 — Core meeting collaboration

Public & private chat, Raise hand, Screen sharing, Reactions, a Waiting room, and
Request to unmute (the host asks a participant to unmute). These fill §2's inert
menu with real controls.

### Track 3 — Advanced meeting features

Meeting recording + video management (channels, 25 unique viewers, MP4 download),
Polls, Breakout rooms, Whiteboard, and live captions / subtitles.

### Track 4 — Packaging & ops

Accounts & login (deferred), a Windows installer, code signing
([ADR-0001](adr/0001-windows-code-signing.md)), a system tray, and desktop
notifications.

## 4. Honesty

- **Verified:** every path in §1 exists in this tree at `1b762cc`
  (`python3 scripts/claims-check.py` resolves them); the shipped rows are anchored
  to an ADR or a source file, and the two hardware/ear claims (`1b762cc` native
  audio, the real MF webcam) are the operator's accepted run recorded in
  [status-ledger.md](status-ledger.md).
- **Unverified / mock:** §2's controls are deliberately inert shells, not features;
  §3 is the operator's plan, with no code in the tree.
- **Not done / blocked:** all of Track 1 is future work — the hiss and the ~1 s
  transient ship today.
