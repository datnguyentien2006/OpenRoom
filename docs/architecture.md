# Architecture: from the APK's module map to the Rust workspace

This document binds every crate in `C:\Zoom-Rust` back to the evidence that
motivated it. The study itself lives in `zoom.cany/` (Craft Anything's evidence
ledger) and is written up in [`craft-anything-report.md`](craft-anything-report.md).

Nothing in this project is copied from the APK. No assets, string resources,
certificates, endpoints, protocol constants or trade dress were taken. What was
taken is *structure*: which engines exist, how the responsibilities are divided,
and which lifecycle a meeting service has. The rebuild speaks its own protocol
and never contacts Zoom.

## 1. What the study established

| # | Finding | Evidence |
|---|---------|----------|
| 1 | One app in three files: `us.zoom.videomeetings` 7.2.5.45052, minSdk 28, targetSdk 36, 15 DEX files, signature schemes v2+v3 verified | `ev_163bd2…`, `ev_6ef9cf…` |
| 2 | 107,609 classes in named subsystems: `com.zipow.videobox` 14,918 · `us.zoom.zphone` 6,114 · `us.zoom.zim` 5,719 · `…businessline.meeting` 4,792 · `us.zoom.zmeetingmsg` 431 · `us.zoom.zclips` 461 · `us.zoom.corekit` 184 | `ev_9a0c7f…`, `ev_337ced…`, `ev_693af4…`, `ev_56c14e…`, `ev_9a8299…` |
| 3 | 128 arm64 native libraries name the engines: `libzVideoApp` video, `libviper` audio, `libmcm` media connection, `libzMsgAppCommon`/`libzChatUI` messaging, `libzPTApp` meeting core, `libzSipSdk` phone, `libzWebService`/`libzUnifyWebViewApp` web, `libZMDB`/`libsqlite3` storage, `libprotoc` serialisation, `libssl_sb`/`libsodium` crypto | `ev_8a62cc…` |
| 4 | 229 manifest components, 20 exported (12 with no permission), 61 permissions | `ev_129820…` |
| 5 | The meeting engine is Service-shaped: `ConfService extends ZMBaseService` with the full Android service lifecycle, plus `ZmMeetingService` in a `:conf` process; the class names show controller + typed-state + per-feature-business | `ev_a8a5a0…`, `ev_528a21…` |
| 6 | Hybrid UI: 13 HTML files and 111 JS bundles under `assets/` alongside the native layer | `ev_4e0866…`, `ev_e71e55…` |
| 7 | One resource package with 266,720 values across 88 locales, 13,428 strings, 5,563 drawables, 2,275 layouts, plus night/tablet/landscape/watch/density variants | `ev_2aafe9…` |

Findings 1 and 2 answer *what to rebuild*; 3 fixes the vocabulary of engines; 4
and 5 explain the shape a meeting server takes (a long-lived service with an
explicit lifecycle, not a request handler); 6 and 7 are the reasons the rebuild
deliberately stops at a signalling core (section 5).

## 2. Crate map

The APK's separation, restated as nine crates and no third-party dependencies
(the rebuild builds offline, with `cargo` only as the build tool):

| Crate | Lines | Mirrors, in the APK | Responsibility |
|-------|------:|--------------------|----------------|
| `zoom-json` | 547 | `libprotoc.so`, the wire serialiser | A JSON value, parser and writer. One frame per line on the wire. |
| `zoom-crypto` | 616 | `libssl_sb.so`, `libsodium.so` | SHA-256, HMAC, PBKDF2 (120,000 rounds, 16-byte salt, 32-byte key), base64, constant-time compare, OS entropy. |
| `zoom-core` | 2,011 | `us.zoom.component.businessline.meeting`, `us.zoom.zim`, `us.zoom.zphone`, `us.zoom.zclips`, `us.zoom.corekit` | The domain model: users, meetings, participants, chat, calls, notes, clips — with every rule and every state transition. |
| `zoom-proto` | 1,075 | `libprotoc.so`, the RPC envelope | Frames (`request`/`reply`/`event`), the 37 method variants, the 10 event variants, error codes. |
| `zoom-transport` | 293 | `libzNet.so`, `libcares.so`, `libcurl.so` | How frames travel: a line codec, a TCP implementation, and an in-process pipe for tests and `--local`. |
| `zoom-store` | 618 | `libZMDB.so`, `libsqlite3.so` | Indexed repository (by id, email, meeting number) plus a JSON file format that round-trips. |
| `zoom-server` | 1,532 | `ConfService`, `ZmMeetingService` | Session lifecycle, dispatch of every method, event fan-out, persistence. |
| `zoom-client` | 503 | the app's own controller threads | A connection that stashes events while a call is in flight, plus typed methods over the raw protocol. |
| `zoom-cli` | 1,475 | `LauncherActivity`, the join-by-URL entry point | `zoomd` (the server) and `zoom` (a REPL and script client). |

Dependencies flow one way, and only downward:

```
        zoom-cli  (zoomd, zoom)
         /     \
   zoom-client  zoom-server
        \        /     \
         zoom-store      zoom-core
              \           |
               zoom-proto |
                    \     |
                 zoom-transport  zoom-crypto  zoom-json
```

`zoom-core` depends on nothing but `zoom-json`; that is what keeps the domain
testable without sockets, threads or files.

## 3. What each engine became

**Meetings (`zoom-core::meeting`, `participant`).** Finding 5 says the meeting
in the APK is a service with a lifecycle, not a value. The rebuild keeps the
lifecycle as an explicit state machine — `Waiting → Active → Ended`, with
`start`, `end` and `check_join` refusing in the states where they make no sense
— and keeps the controller/state split by separating `Meeting` (policy and
lifecycle) from `Participant` (per-person media state and admission). The class
names `ZmMeetingCtrl`, `IZmMeetingState` and the per-feature `business.*`
packages motivated putting the *rules* in the domain type rather than in the
server's request handler.

The same idea appears one level up in the CLI: `start`, `open` and `join` set a
*current* meeting, so the following `say`, `roster` or `end` can omit the
number, and `leave` or `end` clears it. That is a typing convenience only — the
server still decides whether the caller is actually in the meeting, and an
explicit number always wins.

**Phone (`zoom-core::call`).** `us.zoom.zphone` (6,114 classes, 4,777 of them
`zpbx`) is a SIP/PBX subsystem. A faithful signalling shape is a call record
with direction, a state machine (`Ringing → Connected → Ended`, plus `Declined`,
`Missed`, `Transferred`), and transfer to another extension. That is what
`Call` is. The rebuild does not do SIP.

**Messaging (`zoom-core::chat`).** `us.zoom.zim` and `us.zoom.zmeetingmsg` split
into out-of-meeting messaging and in-meeting chat; the rebuild models the
in-meeting case, where a message belongs to a meeting, has a sender, and is
either for everyone or for one participant (`ChatTarget::Direct`) — and
visibility is decided by `ChatMessage::visible_to`, so a direct message is not
merely hidden by the UI.

**Clips (`zoom-core::clip`).** `us.zoom.zclips` (461 classes) records, processes
and delivers. `Clip` follows those three stages (`Recording → Processing →
Ready`) so a clip cannot be fetched before it exists as a finished artefact.

**Notes (`zoom-core::note`).** `us.zoom.corekit` carries the notes bridge. A
note is owned by a user and optionally attached to a meeting, and only its owner
may read, edit or delete it.

**Storage (`zoom-store`).** `libZMDB.so` + `libsqlite3.so` say the app keeps a
local indexed database. The rebuild keeps the same access shape — lookups by id,
by email (case-insensitive), by meeting number, by owner — over in-memory maps,
and writes the whole store as one JSON document. A restart reloads it; the
scripted demo proves it.

**Serialisation and crypto.** `libprotoc.so` motivated a compact single-line
encoding; `libssl_sb.so`/`libsodium.so` motivated doing password and passcode
hashing properly rather than storing anything reversible. Passwords are
PBKDF2-HMAC-SHA256, salted per record, compared in constant time. A
`User::to_public()` projection means a peer can learn a display name and a
personal meeting number and nothing else — no email, no hash.

## 4. The wire protocol

One JSON object per line, in both directions. Three frame kinds:

```json
{"frame":"request","id":7,"method":{"name":"join_meeting","number":32857268938,"passcode":"abcd"}}
{"frame":"reply","id":7,"ok":true,"result":{"participant":{…},"waiting":false}}
{"frame":"reply","id":7,"ok":false,"error":{"code":"forbidden","message":"the passcode is incorrect"}}
{"frame":"event","name":"chat_received","message":{…}}
```

The split matters: a reply answers the request you sent, an event arrives
whenever something happens to you. That is how a client learns that someone
joined, that a chat message arrived, or that its meeting was ended — while it is
idle, and without polling. `zoom-client` keeps a reader thread and queues any
event that arrives while a call is in flight, so no event is lost between the
request and its reply.

The 36 methods — plus a `goodbye` — cover accounts (5), meetings (8),
moderation and self-media (7), in-meeting chat (2), phone (6), notes (4) and
clips (4). Every one is implemented in `zoom-server/src/dispatch.rs`, the only
place that both mutates the store and decides which events follow.

## 5. Deliberate divergences

These are scope decisions, not omissions by accident:

- **No media plane.** The rebuild carries signalling only. Audio and video would
  need `libviper`/`libzVideoApp` equivalents and an RTP stack; `Participant`
  records the *state* of a microphone, camera and screen share, which is what a
  controller needs, without pretending to move frames. The media plane has since
  been measured in spikes and is designed in ADR-0010; §7 records its cost.
- **No web-view layer.** Finding 6 describes 13 HTML bundles for calendar,
  billing and pairing. Those are product surfaces around the core, and
  reproducing them would mean reproducing product, not architecture.
- **No i18n.** Finding 7 is a statement about shipping strategy (one build, 88
  locales). The rebuild is English-only and says so.
- **No Zoom compatibility.** Different protocol, different identifiers,
  different storage. A client of this project cannot talk to Zoom, by design.
- **No third-party crates.** Hashing, JSON, framing and the argument parser are
  written here, which keeps the build reproducible offline and makes each
  mechanism inspectable.

## 6. Verification

- **119 tests**, `cargo test --workspace`, all green:
  domain rules and state machines (`zoom-core`, 36), JSON round-trips and
  malformed input (`zoom-json`, 5), published PBKDF2 vectors and password
  behaviour (`zoom-crypto`, 15), frame and method round-trips and error mapping
  (`zoom-proto`, 10), line framing and a real socket (`zoom-transport`, 6),
  store indexing and file round-trip (`zoom-store`, 9), client event stashing
  (`zoom-client`, 2), CLI tokenizer, options, rendering and current-meeting
  handling (`zoom-cli`, 25), and 11 end-to-end tests that drive a real `Client`
  against a real `Server` (`zoom-server/tests/end_to_end.rs`).
- **Clippy clean**: `cargo clippy --workspace --all-targets` reports nothing, as
  does a fresh `cargo build --release`.
- **A two-process conversation over TCP**: `scripts/demo.sh` starts `zoomd`,
  has the host create a meeting and disconnect, has a *second* client process
  join, chat, raise a hand and leave, brings the host back to read the history
  and end the meeting, checks that a wrong passcode is refused, restarts the
  daemon and confirms that accounts, meetings and notes came back from disk.

Two bugs were found by that verification and fixed rather than papered over: the
end-of-meeting event was broadcast after membership was cleared (so nobody
received it), and a re-joining participant who had left kept a stale roster
entry.

## 7. The media plane, and what a full meeting costs to serve

The signalling workspace above carries no media. The media plane has since been
spiked and measured end to end (`docs/perf/s1-sfu-spike.md`,
`docs/perf/s5-simulcast.md`); this section records the number that drives
infrastructure cost, because it is a product decision, not an implementation
detail.

**A full 100-person meeting costs the server ~1 Gbps of egress.** The per-layer
bitrates are fixed by the codec decision (ADR-0009): an active speaker at the
`h` layer is ~700 kbps of video, every participant's base layer is ~250 kbps,
audio is 32 kbps. With the per-receiver policy of S5 (6 high streams maximum,
everything else at base), a receiver in a 100-person meeting pulls:

| What | Rate |
|---|---|
| 6 promoted video streams (`h`) | 6 × 700 kbps = 4.2 Mbps |
| 94 base video streams (`q`) | 94 × 250 kbps = 23.5 Mbps |
| 99 audio streams | 99 × 32 kbps ≈ 3.2 Mbps |
| **per receiver, total** | **~10 Mbps** (measured: 9.96 Mbps, S5 run 4) |
| **× 100 receivers** | **~1 Gbps server egress** (plus ~25 Mbps of publisher ingress) |

The measured per-subscriber egress was 9.96 Mbps at the 20,000 kbps budget —
the budget knob sits above what a 100-person gallery needs, so **~10 Mbps per
receiver is the real number, and the server figure is `receivers × 10 Mbps`**.
That is the cost line a meeting product runs on, and it is why ADR-0010 exists:
one media thread forwards at most 110–135 kpps (~430–620 Mbps), so a full room
needs the sharded design before the egress bill is even reachable.

For scale, one hour of such a meeting moves ~450 GB of egress (1 Gbps × 3600 s);
at a representative $0.08/GB that is ~$36 per meeting-hour — an assumption to
replace with your actual cloud pricing, but the volume is arithmetic, not a
guess. Everything downstream of it (per-room caps, "active speaker" gallery
sizes, simulcast layer counts) is a lever on that number: capping the gallery at
4 promoted streams instead of 6 saves ~1.4 Mbps per receiver, ~140 Mbps per
100-person meeting.

The media plane is not yet part of this workspace (§5, first bullet); it lives
in the spikes until the sharded build from ADR-0010 lands.