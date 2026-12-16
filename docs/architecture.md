# Architecture: from the APK's module map to the Rust workspace

This document binds every crate in `C:\Zoom-Rust` (renamed to `C:\OpenRoom` at the Phase-5 handoff) back to the evidence that
motivated it. The study itself lives in `zoom.cany/` (Craft Anything's evidence
ledger) and is written up in [`craft-anything-report.md`](craft-anything-report.md).
The screen structure the UI models is in [`ui/apk-ui-study.md`](ui/apk-ui-study.md).

Nothing in this project is copied from the APK. No assets, string resources,
certificates, endpoints, protocol constants or trade dress were taken. What was
taken is *structure*: which engines exist, how the responsibilities are divided,
and which lifecycle a meeting service has. The rebuild speaks its own protocol
and never contacts Zoom.

## 1. What the study established

| # | Finding | Evidence |
|---|---------|----------|
| 1 | One app in three files: `us.zoom.videomeetings` 7.2.5.45052, minSdk 28, targetSdk 36, 15 DEX files, signature schemes v2+v3 verified | `ev_163bd2...`, `ev_6ef9cf...` |
| 2 | 107,609 classes in named subsystems: `com.zipow.videobox` 14,918 · `us.zoom.zphone` 6,114 · `us.zoom.zim` 5,719 · `...businessline.meeting` 4,792 · `us.zoom.zmeetingmsg` 431 · `us.zoom.zclips` 461 · `us.zoom.corekit` 184 | `ev_9a0c7f...`, `ev_337ced...`, `ev_693af4...`, `ev_56c14e...`, `ev_9a8299...` |
| 3 | 128 arm64 native libraries name the engines: `libzVideoApp` video, `libviper` audio, `libmcm` media connection, `libzMsgAppCommon`/`libzChatUI` messaging, `libzPTApp` meeting core, `libzSipSdk` phone, `libzWebService`/`libzUnifyWebViewApp` web, `libZMDB`/`libsqlite3` storage, `libprotoc` serialisation, `libssl_sb`/`libsodium` crypto | `ev_8a62cc...` |
| 4 | 229 manifest components, 20 exported (12 with no permission), 61 permissions | `ev_129820...` |
| 5 | The meeting engine is Service-shaped: `ConfService extends ZMBaseService` with the full Android service lifecycle, plus `ZmMeetingService` in a `:conf` process; the class names show controller + typed-state + per-feature-business | `ev_a8a5a0...`, `ev_528a21...` |
| 6 | Hybrid UI: 13 HTML files and 111 JS bundles under `assets/` alongside the native layer | `ev_4e0866...`, `ev_e71e55...` |
| 7 | One resource package with 266,720 values across 88 locales, 13,428 strings, 5,563 drawables, 2,275 layouts, plus night/tablet/landscape/watch/density variants | `ev_2aafe9...` |

Findings 1 and 2 answer *what to rebuild*; 3 fixes the vocabulary of engines; 4
and 5 explain the shape a meeting server takes (a long-lived service with an
explicit lifecycle, not a request handler); 6 and 7 are the reasons the rebuild
keeps a small, deliberate UI surface (section 6).

## 2. What Phase 1 is

A working meeting product: accounts, passcode-protected rooms, a roster with
live media state, a browser UI a person can actually use, and a real SFU that
forwards simulcast H.264 + Opus between those browsers. Two participants on two
machines can see and hear each other; the browser gates in section 8 measure
exactly that.

The Phase-0 signalling rebuild — a flat nine-crate workspace with its own
line-oriented protocol, a TCP transport and an interactive CLI — is kept intact
in [`../legacy/`](../legacy) as its own workspace. It is where the domain rules
were first written; Phase 1 re-cut that model into the layered crates below and
put a media plane and an HTTP surface on top of it.

## 3. Crate map

Six crates, layered downward only (ADR-0011), with tokio/axum/str0m at the
adapters and nothing transport-shaped in the domain. Sizes are deliberately not
repeated here: [`rust-inventory.md`](rust-inventory.md) is the one place that
measures them, and a second copy is a second thing to drift.

| Crate | Responsibility |
|-------|----------------|
| `openroom-domain` | The rules, transport-free: accounts (`user`), sessions (`session`), rooms and participants with their lifecycle (`room`), plan limits (`entitle`). Knows nothing about HTTP, WebSockets, tokio or str0m. |
| `openroom-app` | Product policy over the domain: authentication and password hashing (`auth`, `crypto`), plan enforcement (`entitle`), room services (`rooms`), and the signalling hub that fans roster events out to member channels (`hub`). |
| `openroom-media` | The SFU, productised from the S1/S5 spikes: UDP, DTLS/SRTP, simulcast forwarding, rid-scoped PLY/keyframe handling, per-receiver layer policy and stats (`sfu`). |
| `openroom-http` | The adapters a browser talks to: REST (`api`), the signalling WebSocket (`ws`), and static serving of the built UI (`staticfiles`). Thin by design — authenticate, authorise via `openroom-app`, delegate. |
| `openroomd` | The binary: configuration, logging, wiring, TLS (ADR-0012), graceful shutdown. |
| `openroom-proto` | The wire contract itself: every REST body and socket message, with `serde` and `serde_json` as its only dependencies. Moved out of `openroom-http` when the desktop client needed the same JSON (ADR-0023); the server's rules did not move with it. |

```
openroomd
 ├── openroom-http ──┐
 └── openroom-media ─┤
                 ├── openroom-app ── openroom-domain
                 │                  ^
                 └── openroom-proto ────┘  (the wire; depends on serde only)
```

Both adapters ask the same `openroom-app` service whether someone may join, publish
or subscribe. That is what keeps the WebSocket path and the SDP path from
disagreeing — the failure mode the layering exists to prevent.

## 4. The wire

Three surfaces, each doing the job it is good at (the shape proven in the S2a
browser gate):

- **HTTP JSON** for account and room lifecycle: `POST /api/register`,
  `/api/login`, `/api/logout`, `GET /api/me`, `POST /api/rooms`, plus
  `POST /api/rooms/{id}/switch` (host-forced layer) and `GET /api/media/stats`.
  The session rides a `Secure; HttpOnly; SameSite=Lax` cookie.
- **SDP over HTTP**, not over the socket: the browser's `RTCPeerConnection`
  creates the offer, the media thread answers it
  (`POST /api/rooms/{id}/offer`, `kind: "pub" | "sub"`). Two connections per
  client - one publishing simulcast, one subscribing - which is what lets the
  server decide what a receiver gets without renegotiating the publisher.
  A subscriber offer may carry `wanted`: the participants it built m-lines for,
  **in order**. The answer's video m-lines are matched to that list
  positionally, so the server refuses any list it cannot serve exactly rather
  than trimming it — one dropped entry would silently shift every later
  participant onto the wrong tile. Without `wanted` (the browser client) the
  server uses every other member in roster order, as before. An offer may also
  carry `video_kinds`: the kind of each `m=video` section (camera or screen), in
  the offer's own order. The SFU reads it: a subscriber must offer either one
  `Camera` per participant or a `Camera` then a `Screen` per participant (a
  whole number of `[Camera, Screen]` pairs), and any other shape is refused
  rather than allowed to bind a stream to the wrong tile. A publisher's tags bind
  its screen m-line to a screen route, and screen RTP is gated so only the room's
  presenter may have it leave the SFU. The web client tags a `Screen` m-line
  once a share starts, and the desktop adds one whenever it has a screen source
  (an explicit `OPENROOM_SCREEN`, or the real display on a `screen-wgc` build).
- **WebSocket** for presence: `joined`, `peer_joined`, `peer_left`,
  `media_state`, `room_ended`, `error`, `pong`, plus `presenter_changed` and
  `share_policy_changed` for the Stage. The passcode rides the query string
  because a browser socket cannot carry headers, and a failed join never
  upgrades.

Unknown fields are skipped and unknown message types produce a decode error the
adapter reports, so the vocabulary can grow without breaking older clients.

## 5. What each engine became

**Meetings (`openroom-domain::room`).** Finding 5 says the meeting in the APK is a
service with a lifecycle, not a value. The rebuild keeps the lifecycle explicit
— a room has a host (exactly one), participants with a role (`Host`/`Guest`),
per-participant media state, and admission rules that refuse in the states where
they make no sense. The controller/state split appears as `Room` (policy) versus
`Participant` (per-person state); the *rules* live in the domain type, not in
the HTTP handler. The host types the room ID (normalised, bounded, refused when
live); the ID is the product's namespace, so its release and reuse are rules,
not bookkeeping (ADR-0019, ADR-0020).

**Identity (`openroom-domain::participant`).** A participant is a credential pair
minted at join: a public `ParticipantId` that appears in the roster and a secret
`ParticipantToken` that proves the seat. The store keeps only the token's
SHA-256 digest, and the host role is carried by the credential, not by the
public id — a broadcast id cannot be used to impersonate anyone (ADR-0019). The
default deployment is **anonymous**: no account is needed to create or join a
meeting, and the account routes are absent (404), not merely unchecked.

**Accounts and sessions (`openroom-domain::user`, `openroom-app::auth`).** Kept
compiled and tested behind `[meetings] auth_mode = "accounts"`. Passwords are
Argon2 hashes, compared in constant time; a `User::to_public()` style projection
means a peer learns a display name and a user id and nothing else — no email, no
hash. Sessions are server-side and referenced by an opaque cookie token. In
accounts mode the creator's plan and live-room quota apply; in anonymous mode a
deployment default plan applies and the box's own ceiling bounds the process
(ADR-0020).

**Media (`openroom-media::sfu`).** `libzVideoApp`/`libviper`/`libmcm` motivated a real
media plane rather than a state machine. The SFU is payload-level forwarding:
parse, match the receiver's negotiated payload type, rewrite, encrypt, send. Rid
selection per receiver, keyframe requests scoped to the rid, and the policy that
promotes a bounded number of streams to `h` are all measured in S5/ADR-0009/0010.

**Plan limits (`openroom-domain::entitle`).** Finding 4 (61 permissions, 20 exported
components) is a permissions model, and the product form of it is a plan: a
participant cap, a live-room cap, an optional duration cap. Enforcement is in the
app layer, so every entry point inherits it.

**Phone, notes, clips.** These were modelled in the Phase-0 workspace (`legacy/`)
with full state machines; Phase 1 does not ship them. Host tools are visible in
the UI as a disabled, labelled "not wired yet" control rather than as fake
behaviour (section 7); in-meeting chat and a raised hand are wired end to end.

## 6. The UI shell

`web/` is TypeScript over the native DOM, no framework (ADR-0013), with an owned
icon set (ADR-0014). `esbuild` produces three artefacts — `main.js`, `main.css`,
`index.html` — and `openroomd` serves them from `http.web_dir`. Total shipped size is
**20.0 KB gzip** (measured by `npm run size`).

**Where Rust stops.** The backend is Rust — the six crates in §2, ~13 400 lines,
no `unsafe`, no non-Rust source. Two dependencies carry native code:
`openssl-sys` links the **system** OpenSSL 3 (WebRTC DTLS via `str0m`) and `ring`
compiles its own C and assembly (TLS via rustls). The browser bundle is
TypeScript; Node, `esbuild` and Playwright are build and test tooling. The
measured inventory is [`rust-inventory.md`](rust-inventory.md); it is the only
place allowed to state the dependency numbers.

A **desktop client** in Rust is being built beside the browser one: three crates
under `crates/openroom-client-*`, an iced application with no web runtime, whose
crate graph is enforced by a test (ADR-0023,
[`desktop-architecture.md`](desktop-architecture.md)). It is a second client of
the same backend, not a replacement for the web one, and its own budget numbers
are in [`perf/desktop-budgets.md`](perf/desktop-budgets.md) — currently stated as
unmeasured.

Screens: sign-in (`screens/auth`), home with start/join (`screens/home`), a real
pre-join step with preview and device choice (`screens/prejoin`), the meeting
(`screens/room`), and settings (`screens/settings`) — the screen set the UI study
found, with this product's visuals, palette, iconography and copy. The product
name is not hardcoded: the build reads `IDENTITY.toml` and generates the module
the bundle imports.

Two languages ship (English and Vietnamese), selected per browser and persisted;
every user-visible string is a catalog key. In-meeting controls the server cannot
yet honour are present, disabled, and labelled "not wired yet".

## 7. Deliberate divergences

These are scope decisions, not omissions by accident:

- **Reactions, polls, whiteboard, host controls, dial pad: not wired yet.** The
  layout models where they go; the buttons are disabled and labelled. Nothing is
  faked. In-meeting **chat** and **raise hand** are wired end to end — a
  `chat_send`/`chat`/`chat_history` and `set_hand`/`hand_raised` fan-out over the
  room socket — with the participants panel showing the live roster (mic, camera,
  hand, speaking) and an active-speaker ring on the tiles.
- **Screen sharing: built end to end in the web client, and built in the
  desktop** — watching a share is verified live (SH11), and the desktop's
  *start* path has been run live end to end through a real server with the
  synthetic source (SH13, [receipt](perf/raw/screen-live-2026-12-02.txt)). The
  SFU routes a `Screen`-tagged m-line as its own stream and gates it to the
  presenter; the web client captures a display with `getDisplayMedia`, sends the
  screen as a second encoded track, and draws the Stage. The desktop client
  subscribes to a publisher's camera-then-screen pair and draws the same Stage
  (contain / 1:1 with a pan / fullscreen; `Cover` stays the grid tile's fit). A
  Windows display-capture backend now exists
  (`crates/openroom-client-media/src/screen_wgc.rs`, feature `screen-wgc`, WGC over
  D3D11) and produced a real 1920x1080 frame from this host's primary monitor on
  2026-12-02 ([receipt](perf/raw/screen-wgc-2026-12-02.txt)). The desktop can
  now also **start** a share: it has a screen source when launched with
  `OPENROOM_SCREEN` (a synthetic or fault source, or `wgc`) and, with no variable
  set, opens the real display on a build that has the `screen-wgc` feature. WGC
  now captures a chosen **top-level window** as well as a monitor: a window share
  reads that window's own surface, so the sharing client's Stage is never inside
  the picture. Pressing Share **always opens a picker** in the dock — a
  **Screens** section and a **Windows** section, with Refresh and Cancel — so a
  one-monitor laptop is never silently locked into sharing its only display;
  choosing a row starts that exact monitor or window, and the dock's status line
  names it. A local share draws its own capture
  on the Stage: a client cannot subscribe to itself, so the capture thread's own
  frame is the picture, not a decode round trip. The dock's share control
  claims the room's presenter slot over `POST /share`, offers a `Screen`-tagged
  m-line beside the camera's, opens the display on its own capture thread, and encodes
  it with `OpenH264Encoder::screen_encoder` into the same SFU route the web
  client uses. The capture loop is paced to an absolute deadline, so it holds the
  24 fps screen tier instead of work-plus-sleep, and each access unit is stamped
  with the wall clock read when its picture arrived. That start path is unit-tested
  (the claim, the offer shape, the state machine, the encoder thread, the picker,
  the local preview and the pacing) and the core of it has been run end to end
  against a live server with the synthetic source; the picker, the local preview
  and the pacing postdate that run and are unit-tested only. WGC capture through
  the wire, window (as opposed to monitor) capture through the wire, and the
  manual screen-share rows (a person on a real display) stay
  UNVERIFIED. The
  Wayland portal remains the gap.
- **No Zoom compatibility.** Different protocol, different identifiers,
  different storage. A client of this project cannot talk to Zoom, by design.
- **Two locales, not 88.** Finding 7 is a statement about shipping strategy; this
  build ships English and Vietnamese and says so.
- **One media thread per process.** ADR-0010's sharding is the scale-out path; it
  is not built yet, and the cost model below is why it will be needed.

## 8. Verification

- **The whole Rust suite, twice** (`cargo test --workspace` in each of
  `OPENROOM_AUTH_MODE=anonymous` and `OPENROOM_AUTH_MODE=accounts`, `failed=0` in both):
  domain rules and room lifecycle, authentication, plans, rooms and hub fan-out,
  the media plane, and HTTP smoke tests that drive the real router. The passed
  count is not repeated here: `perf/gate-latest.txt` records it for the run that
  authorised the commit, and the gate rewrites that file every time, which is how
  a number copied into prose goes stale.
- **Browser gates** in real Chrome with fake media devices
  (`scripts/e2e.ps1`, spec files in `web/e2e/`): two participants both encoding
  two simulcast rids and decoding each other's video; forced `q`↔`h` switches
  reaching the encoder as keyframes and moving the decoded picture 1280→320→1280;
  audio decoded in **both** directions with the receiver's `totalAudioEnergy`
  rising; a window whose camera is busy reporting `NotReadableError`, staying in
  the meeting and still receiving; and the cookie/TLS storage rules.
  See [`perf/p1-gate.md`](perf/p1-gate.md) for the gate table.
- **A measured UI budget**: `npm run size` prints raw and gzip bytes per artefact
  against the 150 KB gzip ceiling.
- **A UI audit** over the same build, kept out of the pass/fail gate because it is
  slow and writes artefacts (`npm run audit`, spec files in `web/e2e/audit/`):
  every screen and state in three viewports and both themes, captured as
  screenshots ([`ui/index.md`](ui/index.md)) and analysed with axe-core
  ([`ui/a11y.md`](ui/a11y.md), currently **no WCAG A/AA violations**), plus the
  render cost of the tile path ([`perf/ui-render.md`](perf/ui-render.md)).

Every verdict above comes from numbers the page or the server reports
(`getStats`, SFU counters, decoded energy) — never from "no exception was
thrown".

## 9. The media plane, and what a full meeting costs to serve

This section records the number that drives infrastructure cost, because it is a
product decision, not an implementation detail. The measurements behind it are in
[`perf/s1-sfu-spike.md`](perf/s1-sfu-spike.md),
[`perf/s5-simulcast.md`](perf/s5-simulcast.md) and
[`perf/s6-load.md`](perf/s6-load.md).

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
one media thread forwards **~100 kpps / ~429 Mbps measured** (§3 of S6), at the
low end of the 110–135 kpps S5 predicted per datagram.

S6 also says where the single thread ends. It drove the shipped SFU with
20/30/40/60 synthetic participants at the rates above:

| Participants | Media-thread cores | Egress | Frames forwarded vs nominal |
|---|---|---|---|
| 20 (the shipped default) | **0.24** | 145 Mbps | 98 % |
| 30 | 0.59 | 316 Mbps | 98 % |
| 40 | **0.99** | 429 Mbps | 80 % — the thread is the limit |
| 60 | 1.00 | 301 Mbps | 18 %, up to 36 of 120 sessions lost |

*(median of three 60 s runs per point; the 20-participant point also held
0.23 cores for a 30-minute soak with zero gaps.)*

One thread carries the shipped 20-person meeting with roughly **4× headroom**,
and carries two of them; a 100-person room needs the sharded design before the
egress bill is even reachable.

For scale, one hour of such a meeting moves ~450 GB of egress (1 Gbps × 3600 s);
at a representative $0.08/GB that is ~$36 per meeting-hour — an assumption to
replace with your actual cloud pricing, but the volume is arithmetic, not a
guess. Everything downstream of it (per-room caps, "active speaker" gallery
sizes, simulcast layer counts) is a lever on that number: capping the gallery at
4 promoted streams instead of 6 saves ~1.4 Mbps per receiver, ~140 Mbps per
100-person meeting.
## 10. Meeting rules the server owns (Phase 2a)

Three rules decide what happens inside a meeting. They live in `openroom-domain`
(`room`) and `openroom-app` (`rooms`); the adapters only authenticate, call, and map
the answer to a status. Every number below is configuration, never a constant in
code.

**Capacity is entitlement-driven, and belongs to the meeting.** The creator's
plan fixes the seat cap at creation (`max_room_participants`); it is never
recomputed, and a joiner's own plan has no say in admission — `Room::join`
takes no limits at all, so no adapter can leak them back in
([ADR-0015](adr/0015-meeting-capacity-fixed-at-creation.md)). The shipped
default plan opens a 20-person meeting and a host holding the large-meeting
add-on opens a 100-person one. An add-on is a grant naming another configured
plan (`grants = { "alice" = "large-meeting-100" }`), not a code path: the
shipped default is 20 and the code knows neither number. Host transfer does not
change the cap — the room keeps the size it was opened with. Tests: a host's
room refuses the seat past its cap even to a member of a larger plan, a
larger-plan host's room admits it, a small-plan guest joins a large room while
seats remain, and a transfer leaves the cap alone.

**A meeting's deadline comes from the creator's plan.** The shipped default
plan sets `max_meeting_duration_secs = 0`, so a default meeting has no time
limit; the large-meeting plan sets 30 hours. When the plan sets a duration the
deadline is fixed at creation and never recomputed, so a plan change
mid-meeting cannot retroactively shorten or extend it. A ticker (`[meetings]
tick_period_secs`) warns the room once (`expiry_warning_secs`), then ends it; the
admission path checks the deadline too, so a join arriving between ticks cannot
slip into an overdue room. `now` is a parameter throughout, which is why the rule
is tested with a fake clock rather than by waiting. When `[meetings] rooms` names
a file, room state (including `created_at`) is restored at start, so a meeting
that ran out while the process was down is ended by the first tick instead of
silently restarting its clock.

**Moderation is a matrix, not a set of flags.** Roles are host (one), co-host
(any), guest. The permission rule is in one function in the domain:

| actor \ target | host | co-host | guest |
|---|---|---|---|
| host | no (self) | yes | yes |
| co-host | no | no | yes |
| guest | no | no | no |

Lock, mute and remove use it; host transfer and co-host appointment are host-only
on top of it. Transferring the meeting demotes the previous host to co-host, so
there is always exactly one host and no one loses their controls mid-handover.
The HTTP surface (`/lock`, `/mute`, `/release`, `/remove`, `/host`, `/co-host`,
`/state`) delegates, so the refusal a browser sees is the domain's own
`not permitted: <action>`; the integration test drives each allowed and each
forbidden case through real HTTP and a real WebSocket, including the removed
member's socket closing.

**Screen share is one slot and one policy.** At most one participant presents
at a time: a second start is refused with the holder's name
(`RoomError::PresenterBusy { name }`), and the slot is a domain rule, so
`leave`, `remove` and `end` all clear it and no Stage outlives its presenter.
Who may open it is a room policy — `all` by default, `host_only` when the host
or a co-host narrows it (they keep the right themselves, mirroring
lock/unlock), and a moderator may stop another's share through the same
moderation matrix. The HTTP surface (`/share`, `/stop-share`, `/share-policy`)
delegates; a change fans out as `presenter_changed` / `share_policy_changed` and
rides `joined` for a client that arrives mid-share. The presenter transition and
its fan-out are serialised under a single gate, so a concurrent start, stop,
removal or socket leave reaches every client in the order it was applied rather
than letting an older `presenter_changed` land last.

**The same rule holds on the RTP.** The SFU forwards a publisher's screen stream
only while that publisher's label is the authorized presenter (nobody by
default), and a stage start, stop, removal or leave grants or revokes the
forwarding alongside the fan-out, so a client that keeps sending screen RTP
after losing the stage has it dropped at the media plane rather than merely asked
to stop. The screen is a single stream with no simulcast layers, so the camera's
layer policy never clamps it, and it is forwarded after audio in the same pass
like every other stream.

**The two client halves.** The web client captures a display with
`getDisplayMedia` (`contentHint: "text"`: the Step 6 A/B, run at that step's
60 fps ceiling, put it at the lowest encoder target of the four hints — ~3.2
against ~4.8-5.9 Mbit/s. That A/B was not re-run at the 30 fps ceiling, so the
ordering is carried over rather than re-measured, but `"text"` stays the
cheapest hint at the lower bitrate and keeps text crisp). It sends the track as a
second `m=video` m-line tagged `Screen` after
its camera, asks the sender for `maintain-resolution` degradation at up to 6
Mbps and 30 fps with a 1080p default, and walks a three-rung hysteretic ladder
(`1080p30 -> 720p30 -> 720p15`, and back) on sustained weak bandwidth
(`web/src/screen-tier.ts`). It draws the presenter's screen on the
Stage with the camera tiles in a strip. The desktop client subscribes to a
publisher's camera-then-screen pair (`Subscriber::connect_with_screen`) and draws
the same Stage, with a fit choice — contain, or 1:1 with a pan — plus a
fullscreen toggle, and it
re-ranks decode priorities so a Stage demotes cameras first. That desktop path is
built and unit-tested, and it now also starts a share through the same
`Screen`-tagged route (a synthetic, fault or WGC source, chosen by `OPENROOM_SCREEN`
or, unset, the real display on a `screen-wgc` build; pressing Share always opens
a picker (a Screens section and a Windows section, with Refresh and Cancel)
listing the shareable targets - on a Windows capture build every attached monitor
and every capturable top-level window, elsewhere the whole screen - and the
chosen one is captured: the control claims the presenter slot, and the capture
thread opens that monitor or window and runs the screen encoder, with the local
presenter's own frame drawn on the Stage). The start path is unit-tested and its
core was run live end to end through a real server with the synthetic source
([receipt](perf/raw/screen-live-2026-12-02.txt)); the picker (screens and
windows), the local preview and the pacing postdate that run and are
unit-tested only. The
`screen.spec.ts` browser gate runs a real capture
track through the real SFU against a real `openroomd` (the browser's display chooser
is stubbed to a canvas, but every encode, route and decode hop is real), so the
authorized screen route and decode path is now proven end to end on a real track
through a real SFU. The drop side of the RTP gate — an unauthorized publisher's screen RTP
never leaving the SFU — remains proven by the synthetic-publisher tests in
`crates/openroom-media/tests/screen.rs`.

**What paces the desktop's share.** One media thread reads the socket, decodes
every video slot and mixes audio, so one `Pipeline::step` may not hold it for a
frame period: the step has a 10 ms wall budget (`STEP_DECODE_BUDGET`) shared by
all slots, with the unit count as a backstop, and the first unit a slot offers in
a step is always admitted. A unit the budget cannot fit waits in
that slot's queue, bounded at 60 units (`MAX_VIDEO_BACKLOG`) — one second of a
60 fps stream, two at the 30 fps the web client's share ran in that window — and
drained in order, so the chain survives the deferral and the picture still
arrives; only a queue past that
bound is dropped and resynced on a keyframe. On this host
(Step 6B, `.opencode/zr-cua-loop/step6b-smooth/diag-after.md`) that held the media
thread's 500 ms snapshot cadence across a 60 s 1080p30 window with the screen
slot at 29.5 fps and no skipped or frozen pictures, while the audio ring stayed
at `device_ms 10` with no catchups. The present tick is a separate clock: the
probe's `frame_gaps` measures the interval between new pictures and showed p50
33.33 ms, but it also showed 100–1400 ms gaps in some runs with a healthy media
thread underneath them. Step 6C split that clock
(`.opencode/zr-cua-loop/step6c-all3-smooth/diag.md`): `tick_gaps` between ticks
held p50 16.67 ms with an 18 ms worst case and none past 100 ms, and the handler
body (`tick_work`) ran at p50 0.10 ms, so the UI thread never stopped — the gaps
are the spacing of the decoded pictures the media thread publishes, 8–29 of them
past 100 ms in a 60 s window depending on the run. That is the open tail this
change does not close. Step 6D traced one run at every hop
(`.opencode/zr-cua-loop/step6d-corridor/diag.md`, with the seam in
`crates/openroom-media/src/trace.rs` and `crates/openroom-client-media/src/trace.rs`
behind `OPENROOM_HOP_TRACE`): the gaps are already present at `openroomd`'s ingress, the
relay forwards each to within a millisecond, and the subscriber's depacketizer
hold (≤ 35 ms) and decode (≤ 62 ms) add none of their own — the publisher's own
capture loop kept a 33–35 ms cadence inside a 1243 ms ingress gap, so the
spacing is set before the first packet reaches the SFU.

**Step 6E tested the publisher's allocation directly.** Eight 60 s arms changed only the
sender's live parameters — camera `q`/`h` layers on and off, the screen ceiling 6 vs
8 Mbit/s, `priority`/`networkPriority` high, `contentHint` text vs motion,
`degradationPreference` maintain-resolution vs balanced
(`.opencode/zr-cua-loop/step6e-publisher/`). None moved the corridor: every arm kept the
screen on the D3D12 hardware encoder at 1920x1080/29–30 fps and ~2.6–3.1 Mbit/s with
`qualityLimitationReason` `none`, and every arm still showed an ingress gap up to
0.8–1.2 s; the camera's upper `h` layer encoded zero frames in every arm. What the trace
shows instead is a keyframe-transmit effect. Screen access units on this content reach
732 KB — 0.98 s at the 6 Mbit/s ceiling, up to 1.16 s on the wire once pacing is counted —
and the largest keyframe is 732 KB. The SFU re-asked on the camera's 250 ms relay / 300 ms
retry cadence; the 250 ms sampler caught two screen keyframes on consecutive samples in six
of the eight arms, so Chromium answered a second ask with an IDR queued behind the first.
`SCREEN_KF_HOLD` (1.2 s) now holds the screen's relay and retry for the largest measured
keyframe's transmit time, while the camera keeps its 250/300 ms cadence because its
keyframe is a few KB
(`sfu::tests::a_screen_keyframe_is_not_re_asked_inside_one_keyframes_transmit`). A post-fix
corridor window at the shipped defaults — three 60 s runs,
`.opencode/zr-cua-loop/step6e-publisher/diag-after.md` — shows the hold's scope: screen PLIs
to the publisher read 3–5 against 9 in the pre-fix Step 6D window, and keyframe pairs closer
than 1.2 s read 1–2 against 3, while the ≥100 ms corridor does not close. Its worst gap in
every run is the share-start keyframe itself — 707–714 KB in `r2`/`r3` and the Step 6D
window, 468 KB in the slower `r1` start — about one second on the wire. The capture loop
keeps firing through it, so what remains is one large access unit's transmit time at the
ceiling, not a stacked ask.

**Step 6F tested whether the sender can shrink that startup keyframe, and it cannot**
(`.opencode/zr-cua-loop/step6f-ceiling/diag-ab.md`). The levers were measured over 60 s `1080p30`
`-NativeServer` runs reading `openroomd`'s ingress trace directly. Raising both the client tier and
the server `screen_bps` to 12 Mbit/s left the share-start keyframe at 704 KB — the pacer runs at
the send-side bandwidth estimate, not the configured `maxBitrate`. Every run whose capture
`contentHint` was a named value — the shipped `"text"` (five runs) plus the `12 Mbit/s`, `detail`
and `balanced`-degradation variants (three runs) — opened with a 700–713 KB keyframe. Leaving the
hint unset was unstable rather than better: its six runs split 3/3 between 163–394 KB and
680–709 KB, and neither build moved the viewer's worst stall (text 1.06–2.18 s, mean 1.5 s; unset
0.78–2.64 s, mean 1.4 s), because the stall is dominated by connection and decode setup, not the
keyframe's transmit time. The steady-state encoder target is the same either way (~4.3 Mbit/s for
`"text"`, ~4.2 for unset). `contentHint: "text"` stays: with no measured benefit to the alternative
and its keyframe size unstable, the existing deterministic default is what ships.
