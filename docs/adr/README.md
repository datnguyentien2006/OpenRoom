# ADR index

Numbers are stable identifiers, not an ordering of importance. `0009` keeps the
number used in the phase plan so cross-references there stay valid; the rest were
written when the decisions were made (0011 is recorded from the layering the
crate docs already cite).

| ADR | Title | Status |
|---|---|---|
| [0001](0001-windows-code-signing.md) | Windows code signing | proposed |
| [0002](0002-desktop-shell-pwa-vs-tauri.md) | Desktop shell: Tauri vs installable PWA | proposed (PWA interim accepted) |
| [0009](0009-media-codec.md) | Media codec: H.264 + Opus, one codec per room | accepted (evidence: S1) |
| [0010](0010-media-plane-sharding.md) | Media plane: shard by subscriber, separate ingest | proposed (evidence: S5) |
| [0011](0011-workspace-layering.md) | Workspace layering: domain ← app ← adapters ← binaries | accepted |
| [0012](0012-tls-dev-ca.md) | TLS for the dev deployment: local mkcert CA, key outside the repo | accepted (dev only) |
| [0013](0013-ui-shell-typescript-native-dom.md) | UI shell: TypeScript over native DOM, no framework | accepted (evidence: S2b); amended 2026-11-19 |
| [0014](0014-icons-owned-set.md) | Icons: an owned 24×24 stroke set | accepted |
| [0015](0015-meeting-capacity-fixed-at-creation.md) | Meeting capacity: a property of the meeting, fixed at creation | accepted |
| [0016](0016-seat-is-membership-restart-reattach.md) | A seat is the membership: crash restarts re-attach, leaves give up | accepted |
| [0017](0017-removed-member-rejoin.md) | A removed member may not rejoin; removal is for the meeting's lifetime | accepted |
| [0018](0018-host-mute-mode.md) | A host mute is per-meeting: allow self-unmute by default, strict on request | accepted |
| [0019](0019-anonymous-identity-and-host-chosen-ids.md) | Identity is a participant credential; the host chooses the room ID; anonymous by default | accepted |
| [0020](0020-deployment-limits.md) | Deployment limits: live-room ceiling, idle release, per-address attempt windows | accepted |
| [0021](0021-rune-canvas-web-frontend.md) | Rune WebGPU-canvas frontend: NO-GO, keep the DOM | accepted (evidence: S7) |
| [0022](0022-qr-encoding.md) | QR encoding: the library, not a port of the spike's encoder | accepted |
| [0023](0023-native-desktop-client.md) | A native desktop client: iced, layered, no web runtime (amends 0013) | accepted |
| [0024](0024-yuv-shader-vs-rgba-images.md) | The grid's pixels: RGBA images in M1, an I420 shader before decode | accepted; implemented 2026-11-20; amended 2026-11-20 (this host does reach a hardware renderer) |
| [0025](0025-opus-in-rust-not-libopus.md) | Opus in Rust, not libopus | accepted; implemented 2026-11-20 |
| [0026](0026-audio-out-mixer-now-device-later.md) | Audio out: the mixer now, the device behind the trait | accepted; mixer implemented 2026-11-20, device deferred to M3 |
| [0027](0027-decode-budget-is-the-media-thread.md) | The decode budget is the media thread's CPU, not the process's | accepted; implemented 2026-11-20 |
| [0028](0028-throttling-drops-whole-gops.md) | Throttling drops whole GOPs, not every other frame | accepted; implemented 2026-11-20 |
| [0029](0029-render-pressure-is-a-second-governor-axis.md) | Render pressure is the governor's second axis | accepted; implemented 2026-11-20 |
| [0030](0030-m3-codecs-and-send-path-budget.md) | M3 codecs, licences, and the send-path budget | accepted 2026-11-23 (codecs, deps, budget); echo canceller decided by measurement 2026-11-23 — pure-Rust NLMS, experimental/library-side (no product switch), no package |

Evidence: the SFU numbers behind 0009 are in
[`../perf/s1-sfu-spike.md`](../perf/s1-sfu-spike.md); the per-packet cost and the
single-thread ceiling behind 0010 are in
[`../perf/s5-simulcast.md`](../perf/s5-simulcast.md); the Windows-launch finding
behind the 0001/0002 proposals is in
[`../perf/w0-preflight.md`](../perf/w0-preflight.md); the WASM-vs-JS UI numbers
behind 0013 are in [`../perf/s2-ui.md`](../perf/s2-ui.md); the screen structure
0002 and 0013 assume is in [`../ui/apk-ui-study.md`](../ui/apk-ui-study.md); the
canvas-frontend numbers behind 0021 are in
[`../perf/s7-rune.md`](../perf/s7-rune.md). The browser's measured cost at 20
participants — the bar 0023's desktop client is judged against — is in
[`../perf/client-load.md`](../perf/client-load.md); its own budgets and the
honest state of each one are in
[`../perf/desktop-budgets.md`](../perf/desktop-budgets.md).