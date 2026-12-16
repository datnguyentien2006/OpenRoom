# Phase-1 gate record — TLS, drill on the product SFU, tool gate

Run on 2026-11-17 on the dev machine (Windows 11 + WSL2 `Ubuntu-24.04`, real
Chrome via Playwright). Every number below is copied from a command that was
actually executed in this session; nothing here is projected.

Gate items (the list from the Phase-1 definition):

| # | Item | Verdict |
|---|---|---|
| 1 | TLS via local mkcert CA, login from a non-localhost origin | **PASS** (`https://172.19.217.76:8443`) |
| 2 | Second LAN device | **BLOCKED** — options in `docs/network/second-device.md` |
| 3 | `fmt` / `clippy` / `test` / `deny` + `audit` | **PASS**, warning detail below |
| 4 | Playwright fake-media gate as a repo test with a PowerShell entry point | **PASS** (`scripts/e2e.ps1`, 5 specs in `web/e2e/`; audio gate = §3b) |
| 5 | rid-switch + PLI drill against the product SFU | **PASS**, 10/10 repeats plain, 3/3 over TLS |
| 6 | Manual checklist for real camera/mic | written: `docs/phase1-manual-checklist.md` (updated for the pre-join step) |
| 7 | Audio decoded and played in both directions (added after the manual pass) | **PASS** — but the manual re-run is still owed |
| 8 | UI shell rebuild (side-track: screens, pre-join, i18n, owned icons) | **PASS** — typecheck/build/size green, all browser gates re-run (§3d) |

---

## 1. TLS — mkcert CA, dev machine only, keys outside the repo

**Certificate** (generated with the machine's `mkcert`, never inside the tree):

```
C:\Users\USER\AppData\Local\mkcert\openroom\dev.pem
C:\Users\USER\AppData\Local\mkcert\openroom\dev-key.pem

subject = O=mkcert development certificate, OU=MSI\USER@MSI (Tien Dat)
issuer  = CN=mkcert MSI\USER@MSI (Tien Dat)   (local mkcert CA)
SAN     = DNS:localhost, IP:172.19.217.76, IP:127.0.0.1, IP:::1
dates   = 2026-11-17 .. 2029-02-17
SPKI sha256 (base64) = m7tv0UNXvH/EjvH8YatLkxGqXHCAbIQTQR/3GiGwaaA=
```

`openroomd` reads it from the optional `[tls]` section (`cert`, `key`); absent section
= plain HTTP. TLS is `rustls` + `ring` through `axum-server`, so no openssl and
no `aws-lc-sys` in the build. `scripts/e2e.ps1 -Tls` writes that section into the
ephemeral config in `%TEMP%`, so the key path never moves into the repo.

The CA that signed it lives next to it, also outside the repo:
`%LOCALAPPDATA%\mkcert\rootCA.pem` (+ `rootCA-key.pem`, `rootCA.cer`). Note that
the `mkcert` binary is **not on PATH** on this machine right now — regenerating a
certificate needs it again, or the existing CA can be reused; nothing in the gate
depends on the binary being present.

**Trust:** the mkcert CA is *not* in this machine's Windows root store (installing
it needs an elevated, interactive consent this session cannot give). The gate
therefore pins exactly one public key — the dev leaf's — with
`--ignore-certificate-errors-spki-list=<spki>` (computed by `scripts/spki.sh`),
not `--ignore-certificate-errors`. Every other certificate error still fails the
run. If you want a normal browser to trust the origin without flags, either run
`mkcert -install` once from an elevated prompt, or import
`%LOCALAPPDATA%\mkcert\rootCA.cer` into *Trusted Root Certification Authorities*
for your user — `scripts/install-ca.ps1 -Path <rootCA.cer>` does that import via
Crypt32 without the consent dialog. **It has not been run**: adding a CA to your
trust store is your decision, so ask and I will, or do it yourself. That is the
intended, permanent step, and it is not something done on your behalf here.

**Command and result:**

```
PS> .\scripts\e2e.ps1 -Tls -Repeat 3
base url: https://172.19.217.76:8443   (media advertised at 172.19.217.76:7000)
chrome trusts the dev cert by SPKI: m7tv0UNXvH/EjvH8YatLkxGqXHCAbIQTQR/3GiGwaaA=
...
9 passed (1.2m)
```

Nine tests = `tls.spec.ts` ×3, `room.spec.ts` ×3, `ridswitch.spec.ts` ×3 — so the
media path and the drill are green over TLS, not just the login probe.

`tls.spec.ts` asserts, from a **non-loopback** origin:

1. `POST /api/auth/register` → `200`, and `GET /api/me` → `200` with the same
   user id: the `Secure` cookie was stored by the browser and sent back;
2. the cookie in the browser jar has `secure: true`, `httpOnly: true`,
   `sameSite: "Lax"`;
3. `document.cookie` does not contain the token (HttpOnly is real);
4. the signalling socket upgrades on the same origin — a room is created and the
   `wss://` roster arrives with that participant.

The premise is real, and it is measured rather than assumed:
`web/e2e/http-cookie.spec.ts`, run as `scripts/e2e.ps1 -Lan
-Spec http-cookie.spec.ts` against the same address over plain HTTP —

```
PASS: http://172.19.217.76:8080 — register 200, Set-Cookie dropped
      (no or_session in the jar), /api/me 401; this is why the gate runs over TLS
```

So the same credentials get `200` from `POST /api/login` on that origin while
`GET /api/me` is `401` — the failure is transport, not auth. That contrast is
the reason the TLS origin is a gate and not a nicety.

Not done (deliberately): HTTP→HTTPS redirect, HSTS, OCSP stapling, rotation,
client certificates, and install the CA for you.

## 2. rid-switch + PLI drill against the product SFU

`web/e2e/ridswitch.spec.ts`, run by `scripts/e2e.ps1 -Drill`. Two real Chrome
pages (fake *devices*, real encoders/decoders) through the real UI against live
`openroomd` with the shipped policy (rank tick 5 s, budget from config), forced with
the host action `POST /api/rooms/:id/switch`.

Each run proves all five legs: the SFU route switched, a rid-scoped PLI left for
the encoder, the encoder produced keyframes on that rid, the decoder's picture
changed resolution and kept decoding, and the pinned layer survived a full rank
tick (6.5 s) before switching back.

```
PS> .\scripts\e2e.ps1 -Drill -Repeat 10
10 passed (3.1m)
```

The entry point's three modes, all run in this session:

| command | result |
|---|---|
| `.\scripts\e2e.ps1` (localhost http) | `4 passed, 2 skipped` (27.7 s) — TLS and LAN specs self-skip |
| `.\scripts\e2e.ps1 -Tls -Repeat 3` | `9 passed` (1.2 m) |
| `.\scripts\e2e.ps1 -Lan -Spec http-cookie.spec.ts` | `1 passed` (1.6 s) |

The localhost row was re-measured after the UI rebuild (§3d); the TLS and LAN
rows are from the run recorded above.

Representative numbers (repeat 1 → repeat 10):

| leg | value |
|---|---|
| baseline picture | 1280 px, ~40-100 frames already decoded |
| after forced `q` | 320×180 at 20-39 fps, +21…+95 frames forwarded by the SFU |
| PLIs per run | 4-6 |
| encoder keyframes, rid q | 3→4, 4→5, 3→5 (increased in every run) |
| encoder keyframes, rid h | 2→4, 3→7, 4→8 on the switch back |
| hold (6.5 s, one rank tick) | picture stayed 320×180; per-subscriber `switches` unchanged |
| switch back | 1280×720 again, decoding continues, packets lost < 50 |

### Two real bugs the drill found (both fixed)

1. **A keyframe request was fire-and-forget.** `waiting_kf` gates the route, so a
   PLI that is lost, or that reaches Chrome before the new rid is ready, means the
   receiver gets *nothing* — permanently. Reproduced as 1 failure in 6: packets
   still arriving, `framesDecoded` frozen at 45, picture stuck at 1280 px.
   Fix: while a route is `waiting_kf`, re-issue the PLI every 300 ms
   (`Sfu::retry_keyframes`). Observed effect: the same 1-in-6 stall disappeared
   (10/10 after the fix).
2. **Subscriber keyframe requests were counted but never relayed.** The
   `Event::KeyframeRequest` arm was empty, so a decoder asking for a keyframe
   (rather than the host switching layers) never reached the publisher. Now
   relayed to the route's current rid, throttled to 250 ms per route, and counted
   in `keyframe_relayed`.

### Measurement honesty — what is *not* asserted, and why

- **`keyFramesDecoded` from Chrome's `getStats` is not a gate signal.** One clean
  run switched 1280→320 px and decoded 553 frames at 18 fps while that counter
  stayed frozen at 3. The gate instead uses (a) the SFU's own per-route
  `sent_frames` resuming only after the awaited keyframe and (b) the resolution
  change actually rendering. The browser counter is logged for the record.
- **`stalls` is not asserted.** When Chrome answers the PLI before its next frame,
  the first frame after the switch is already a keyframe and the route withholds
  nothing (0 stalls, the good case). It is logged.
- **Global `switches_total` is not used for the pin assertion.** It is a
  process-wide counter and sessions reaped late from earlier tests flip their own
  routes during the hold. The assertion uses the per-subscriber `switches`
  counter, which is the route under test.
- Still loopback (172.19.x is not a LAN address), one machine, fake devices. No
  claim about loss/congestion behaviour — that is Phase 2 (ADR-0010).

## 3. Static and dependency gate — real output

Run in WSL2 through `scripts/gate.sh` (same flags the gate names):

| command | result |
|---|---|
| `cargo fmt --all -- --check` | `RC=0`, no output |
| `cargo clippy --workspace --all-targets -- -D warnings` | `RC=0`, `Finished dev profile … in 0.44s` |
| `cargo test --workspace` | `RC=0` — **38 tests**: 23 `openroom-app`, 13 `openroom-domain`, 2 `openroom-http` integration; 0 failed, 0 ignored |
| `cargo deny --workspace check` | `RC=0` — `advisories ok, bans ok, licenses ok, sources ok` |
| `cargo audit` | `RC=0` — 1509 advisories loaded, **222 crate dependencies scanned, no vulnerabilities reported** |

Both tools are present; neither was skipped. `cargo-deny` still prints, by
design:

- 7 `duplicate` warnings (`base64`, `getrandom`, `rand_core`, `socket2`, `syn`,
  `windows-sys`, `winnow`) — the policy is `multiple-versions = "warn"`; the
  duplicates come from the ecosystem, not from two versions we chose;
- 16 `wildcard` warnings, all `workspace = true` path dependencies. Those carry
  no version by construction; `deny.toml` documents that they are the only
  accepted kind, and keeps the setting at `warn` so a real wildcard (git dep,
  `"*"`) shows up as growth in this count.

`deny.toml` previously allowed three licences nothing in the tree uses
(`MIT-0`, `Zlib`, `CDLA-Permissive-2.0`); they were removed so the allowance
list stays exactly the set in use (`MIT`, `Apache-2.0`, `Apache-2.0 WITH
LLVM-exception`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Unicode-3.0`). A future
dependency outside that set fails the gate until someone adds a deliberate entry.

## 3b. Audio — the bug the manual pass found, and the gate that now covers it

**The manual run on real hardware: no audio in either direction.** Video, tile
counts, roster, refusals and camera on/off were all fine. The call was silent.

### Root cause (measured, not inferred)

The subscriber's offer adds one `recvonly` transceiver per track with **no stream
id**, so the answer carries no `msid` and `RTCTrackEvent.streams` is empty for
every track. The shell's `ontrack` handled only video, and gave the video tile
`e.streams[0] ?? new MediaStream([e.track])` — a stream that contains the video
track and nothing else (measured: `kinds: ["video"]`). **The remote audio track
was received and then dropped: no element ever held it.**

Controlled experiment, identical build except that the audio attach is removed
(the pre-fix behaviour):

| observation | audio dropped (before) | audio attached (after) |
|---|---|---|
| publisher `outbound-rtp` audio | 1485 / 1482 packets sent | sending |
| SFU `per_pub.audio_frames` | 1470 / 1466 | receives both |
| SFU `per_sub.sent_audio` | 1469 / 1466 | forwards to both |
| subscriber receiver track | `{kind: audio, mid: "1", muted: false, readyState: "live"}` | same |
| subscriber `inbound-rtp` `packetsReceived` | > 0 (RTP arriving) | > 0 |
| subscriber `totalSamplesReceived` | **0** | +40 800 in 0.8 s |
| subscriber `totalAudioEnergy` | **0.00e+0** | 9.7e-2 / 1.6e-1 |
| element playing the audio | **none** (only the muted local tile and a video-only remote tile) | `audio-<trackid>`, live, unmuted, playing |

So the transport was correct end to end the whole time — publisher → SFU →
subscriber receiver — and the failure was purely local playback wiring. Extra
fact worth recording: **with no element holding the track, Chrome does not decode
at all** (samples and energy stay at exactly 0 while packets keep arriving), so
"packets received" is not evidence of audio and only energy is.

### Why the old gate was blind to it

`room.spec.ts` and `ridswitch.spec.ts` asserted video only — encoded rids,
decoded frames, tile geometry — plus the SFU's own counters. The Phase-1 report's
"Opus flowing" line was the SFU's `sent_audio`, which was true and irrelevant: the
server was handing audio to the browser correctly. No assertion touched the
receiver's audio stats, and none could: the page had no audio hook to read. The
new gate exists because the assertion set, not the product, was the gap.

### The gate

`web/e2e/audio.spec.ts`, run by `scripts/e2e.ps1 -Audio`. Chrome's fake capture
device plays a checked-in 440 Hz tone (`web/e2e/fixtures/tone.wav`, regenerated by
`fixtures/make-tone.mjs`) via `--use-file-for-fake-audio-capture`. Both windows run
the real UI against live `openroomd`, and both directions are asserted:

1. **publisher** — `outbound-rtp` audio `packetsSent > 0`;
2. **SFU** — `per_pub.audio_frames > 0` for both publishers and `per_sub.sent_audio`
   growing for both subscribers (summed per label: a rebuilt subscriber leaves a
   stale SFU session behind, so reading the first match can measure a corpse — that
   false failure is why the gate settles before it baselines);
3. **subscriber** — `inbound-rtp` audio `packetsReceived > 0`,
   `totalSamplesReceived` growing by ≥ 0.5 s, `totalAudioEnergy` strictly growing,
   concealed-sample share < 25 %;
4. **playback** — a live, unmuted, unpaused, non-zero-volume element holding the
   remote audio track, and every audio receiver track `live` and not muted.

```
PS> .\scripts\e2e.ps1 -Audio -Repeat 5
5 passed (24.8s)

PASS: both directions — alice decoded 41280 samples (0.9s) with energy 1.10e-1,
      bob decoded 41280 samples with energy 3.02e-1; SFU wrote +25 / +25 audio
      frames; both play via a live unmuted element
```

### Fixes that came with it

- Remote audio gets its own `<audio autoplay>` element (the video element keeps
  the video track). A `play()` rejection is surfaced in the room view instead of
  being swallowed.
- The **subscriber session is no longer rebuilt on every roster message** — only
  when the set of remote member ids actually changes. Each rebuild was a new ICE
  session and a new SFU client (leaving a lingering one behind); a mute-flag or
  display-name update no longer costs a media gap.
- `getUserMedia` failure is no longer a silent unhandled rejection: the window
  says `no local capture (...)`, stays in the room as a receiver, and
  `__or.capture()` reports the error (see gate 6b below).

## 3c. The "guest sees fewer tiles" question

`room.spec.ts` already asserted `tiles.length === 2` on both sides under fake
devices, and it passes — so the tile gallery logic is not the cause. On real
hardware the asymmetry is a **capture** question: two windows on one machine, one
physical camera. Chrome fails the second `getUserMedia` with `NotReadableError`,
and that used to be invisible (see below). What the code did with a failed
capture is now covered by a test:

`room.spec.ts` test 2 injects exactly that failure (`getUserMedia` rejects with
`NotReadableError`) and asserts the degraded window says `no local capture
(NotReadableError: …)`, keeps a usable room, still shows the peer's video and
still decodes the peer's audio, while the peer sees its own picture plus an empty
placeholder for the silent m-line (a recvonly m-line has a live track even when
the peer publishes nothing — the invariant is that no *picture* appears).

```
PS> .\scripts\e2e.ps1 -Spec room.spec.ts
PASS: degraded window reports "NotReadableError: Could not start video source",
      keeps 1 remote tile, decodes alice's audio; alice sees her own picture and
      bob's empty placeholder
```

Which of the two windows lost its tile in your run is therefore still **open**: the
manual report left that field blank, and the automated gate cannot reproduce a
one-camera machine. The next manual run answers it in one look — the window that
failed capture now prints the reason on screen, and `__or.capture()` reports
`{error, video, audio}`.

## 3d. The UI shell rebuild (side-track, 2026-11-17)

The Phase-1 shell was one 620-line `main.ts` that wired six screens by id and
hardcoded every English string — enough to pass the gates, not enough to carry a
pre-join step, two languages, settings, a participants panel or a leave
confirmation. It was rebuilt within the same behaviour contract.

**What changed**

- `src/screens/{auth,home,prejoin,room,settings}.ts`, `src/components/{tile,
  dialog,panel,banner,button}.ts`, `src/{media,signal,api,session,nav,i18n,
  devices,theme,hook,a11y}.ts` — no framework (ADR-0013).
- **Pre-join is a real screen** between "join this id" and being in the meeting:
  preview, mic/camera toggles, device choice persisted per browser, and a
  capture failure that says what happened while still letting you join as a
  receiver.
- **Two catalogs** (`catalog.en.ts`, `catalog.vi.ts`); every user-visible string
  is a key, and a missing key falls back to English rather than showing the key.
- **Owned icons** (ADR-0014): 24×24 stroke glyphs in `icons.ts`, inherited
  colour, `[data-icon]` slots hydrated once.
- **Identity from file**: `web/scripts/build.mjs` reads `IDENTITY.toml` and generates
  `src/identity.gen.ts`; `index.html` no longer hardcodes the product name.
- **Build**: one command (`node web/scripts/build.mjs`) writes `dist/index.html`,
  `dist/main.js`, `dist/main.css`; `npm run typecheck` builds then type-checks.

**Measured**

```
$ npm run size
index.html      15747 raw    3454 gzip
main.css        13256 raw    3470 gzip
main.js         38534 raw   12883 gzip
TOTAL           67537 raw   19807 gzip      (budget: 150 KB gzip)
```

```
$ .\scripts\e2e.ps1           # after the rebuild
4 passed, 2 skipped (27.7s)
```

All four runnable specs are green through the new UI: the audio gate (both
directions, `totalAudioEnergy` 6.98e-2 / 4.48e-2, `+41280` / `+40800` samples
decoded in 0.9 s), the rid drill (2 forced switches, 4 PLIs, encoder keyframes
q 3→4 and h 2→4, picture 1280→320→1280, 195 frames forwarded), the
two-participant video gate (both windows: 2 tiles, both rids, remote picture
decoded), and the degraded capture gate (the window says `No local capture
(NotReadableError: …)`, keeps one remote tile, and still decodes the peer's
audio). `cargo test --workspace` stays at 38 green; nothing server-side changed
in this pass.

**What did not move**

- The E2E contract: `window.__or` still exposes `tiles/roster/capture/
  audioStats/pubStats/subStats` with the same shapes, installed as the last step
  of boot so its presence still proves the listeners exist. Only the helpers
  changed — they now walk `#view-prejoin` → `#b-join-now` → `#view-room`.
- Server surface, SDP shape, rid vocabulary and layer policy: untouched.
- Controls the server cannot honour (chat, reactions, polls, whiteboard, host
  tools, dial pad, share) are present, `disabled`, and labelled **not wired yet**
  in both the control bar and the overflow menu.

**What this pass does not claim**

- **No user study.** The screen structure follows
  [`../ui/apk-ui-study.md`](../ui/apk-ui-study.md); the visuals, palette, icons
  and copy are this project's own and have not been tested with people.
- **The Vietnamese catalog is agent-authored** and needs a native review; the
  build and runtime only prove that no key is missing, not that the wording is
  right.
- **"Your meetings" is a labelled empty shell** — the list needs a backend
  endpoint, which is out of scope for this pass.
- Accessibility was built in (`aria-pressed`, live regions, focus moves,
  dialog semantics, skip link) but **not audited** with a screen reader.

## 4. Second device — BLOCKED
Full analysis in `docs/network/second-device.md`. Summary of the trade-offs:

| option | gets signalling | gets UDP media | needs | verdict |
|---|---|---|---|---|
| A. WSL mirrored networking | yes | yes | `.wslconfig` edit + firewall rule, WSL restart | recommended, needs your approval |
| B. `netsh portproxy` | yes | **no** (TCP only) | admin | insufficient, demo only |
| C. native Windows `openroomd` (MSVC) | yes | yes | VS Build Tools (you deferred) | the real packaging path |
| D. userspace UDP relay on host | yes | yes | admin rule + unverified relay | wrong shape; Phase 2 is TURN |

Nothing was changed: `.wslconfig` is untouched, no firewall rule was added.
Unblocking needs one of: your OK for A, un-deferring VS Build Tools for C, or
accepting B as a reachability-only demo.

## 5. What this gate does **not** claim

- **"Audio works" is now a gate claim, not a report claim — with one gap.**
  §3b asserts the full path (publisher → SFU → subscriber decode → playing
  element) with Chrome's *fake* capture device playing a tone. Real microphones,
  real speakers, echo/artefacts, and the manual re-run of the checklist are
  still yours to run; until then the honest line is "audio is gated in the
  automated path, real-hardware re-run owed".
- Real hardware capture, real speakers, two physical machines, and network
  conditions are untested here — that is `docs/phase1-manual-checklist.md`
  (yours to run) and Phase 2.
- The browser E2E has no CI story yet; it needs a desktop session with Chrome
  installed and WSL2 running.
- `Secure` is unconditional and there is no insecure-cookie switch: plain HTTP
  outside loopback is a supported *failure*, not a mode.

## 6. Re-run on the committed tree (2026-11-20)

The media path changed (SFU route binding, the SDP-bound work, the GOP throttle),
so the suite was re-run against `openroomd` built from `1097671`, real Chrome 158 on
the host via `scripts/e2e.ps1`. Receipts, in the order the decision owner asked
for them:

| Command | Result | Time |
|---|---|---|
| `.\scripts\e2e.ps1` | **25 passed, 4 skipped** (the 2 TLS and 2 LAN specs self-skip on plain loopback) | 50.7 s |
| `.\scripts\e2e.ps1 -Audio -Repeat 3` | **3 passed** (both directions each run: ~40 800 samples decoded per receiver in ~0.9 s, energy 3–7e-2, both playing via a live unmuted element) | 18.4 s |
| `.\scripts\e2e.ps1 -Drill -Repeat 3` | **flaky: 4 of 6 passed over two invocations** (run A: 1 passed, 2 failed; run B: 3 passed) | 1.9 m + 1.2 m |

**The drill is flaky, and the failure is named.** Both failures timed out at the
**up-switch** (`q -> h`): the route stayed gated on `waiting_kf`, the tile stayed
320×180, and `sent_frames` stopped advancing for the full 25 s. The SFU's own
counters show the shape — `keyframe_requests` climbing into the hundreds
(retries churning, one dump read 104) while almost no `h` frames arrived
(`skips.stalled` stayed ~0), i.e. a rid-scoped PLI was issued repeatedly and the
encoder produced no fresh `h` keyframe in time. The down-switch and the baseline
never failed; only the return to the high layer did, and only in some runs.

This is the same *class* of stall ADR/p1-gate §2.1 fixed (a route gated on a
keyframe that did not arrive) reappearing intermittently, now on the up-switch.
It is **not** masked with a retry or a longer timeout, and no product change is
made for it here: the observed frequency is 2 in 6 on a loaded host, the failing
stage is one of five, and the fix needs its own root cause. It is reported, not
papered over.

**What this re-run does not claim**

- No audio-quality claim (echo, artefacts, codec tuning) — the gate is the
  decoded-energy assertion documented in §3b.
- One machine, loopback, fake devices; no loss/congestion claim (Phase 2,
  ADR-0010).
- The `-Repeat` invocations share one `openroomd`, so leftover sessions from an
  earlier repeat are present during a later one; the failure rate is quoted as
  measured under that condition.

## 7. Re-run on the closure tree (2026-11-22) - the TLS gate, both modes

The TLS gate has **two halves with contradictory needs in one spec file**: the
cookie proof needs **accounts** mode (the only mode with a session cookie), and
the anonymous-flow proof (secure context, `getUserMedia`, `wss`) needs the
**anonymous** default. One `openroomd` is one mode, so the file cannot be green in
one server. The gate on `6310cc4` runs each half in its own mode.

Two bugs surfaced while wiring this, both in the gate rather than the product:

1. **`-Tls` alone ran the whole anonymous suite in accounts mode.** The flag
   booted accounts (correct for the cookie), but the default spec list was every
   spec, so every anonymous spec failed by construction. Each flag now defaults
   to **its own spec** (`-Tls` -> `tls.spec.ts`, `-Lan` ->
   `http-cookie.spec.ts`), exactly as `-Drill`/`-Audio` already did, and a new
   **`-AuthMode anonymous`** runs the anonymous half of `tls.spec.ts`.
2. **The TLS/LAN specs probed with a relative `fetch` on a blank tab.** `apiJson`
   fetches `/api/mode` from inside the page; on the fresh `about:blank` a new tab
   starts on, a relative URL cannot resolve (`TypeError: Failed to parse URL from
   /api/mode`). `tls.spec.ts` and `http-cookie.spec.ts` now `page.goto(origin)`
   before the first probe.

```
PS> .\scripts\e2e.ps1 -Tls -Repeat 3
PASS: https://172.19.217.76:8443 (room ...) - Secure+HttpOnly cookie stored, /api/me 200, wss roster 1
3 passed, 3 skipped (10.7s)   exit 0

PS> .\scripts\e2e.ps1 -Tls -AuthMode anonymous -Spec tls.spec.ts -Repeat 3
PASS: https://172.19.217.76:8443 (room ...) - secure context, capture, wss roster 1, no cookie
3 passed, 3 skipped (11.3s)   exit 0
```

Both halves green on `6310cc4`. The `3 skipped` in each row is the other half,
which self-skips on the mode it is not in.

## 8. Re-run under mirrored networking (2026-11-23) - the LAN trial's first gate

The LAN trial runs the same browser gate with `.wslconfig` switched to
`networkingMode=mirrored` + `hostAddressLoopback=true` (Option A of
[`../network/second-device.md`](../network/second-device.md)). The first attempt
failed **11 of 36**; both causes were real, and both were exposed by the slower
path rather than caused by it:

1. **The publisher raced its seat.** `enterRoom` sent the pub SDP offer straight
   away, but the server seats a credential only in `ws_handler`'s `attach` — which
   runs *before* the upgrade. On this slower path the offer outran the seat and
   was refused `403 {"error":"not a member of this room"}`. The client never
   retried, so the second joiner published nothing and the host had no stream to
   subscribe to (`room.spec` timed out with `sub.video: []` on the host). The
   publisher now starts on `onOpen`, which is the seat by construction.
2. **`pidOf` read an eventually-consistent roster once.** `peer_joined` reaches
   the other page only after that side's socket attached; `twoPersonRoom` read it
   immediately and threw `no roster entry named ...` — ten of the run's eleven
   failures (the eleventh is `room.spec`, above). `pidOf` now waits for the entry.

```
PS> .\scripts\e2e.ps1
30 passed, 6 skipped (57.1s)   exit 0
```

The six skips are exactly the opt-in and self-skipping specs (`audio-latency`,
`clientload`, `http-cookie`, `native-interop`, and both halves of `tls`), and every
other test passes; `room.spec` now proves **both** sides encode two rids and
decode the other's video.

For comparison, the last full run on plain (NAT) loopback is
`e2e-plain-repeat5.log` (2026-11-22, five repeats, media at the NAT address
`172.19.217.76:7000`): **25 passed, 6 skipped** per repeat, the same six skips. The
five tests between that count and this one are the ones `3edae3b` added — three
share-screen tests and two `net-info` tests — so nothing that passed then fails
under mirrored mode.

The rest of the trial's gates, each against the same tree, all green:

| Command | Result |
|---|---|
| `.\scripts\e2e.ps1 -Audio -Repeat 3` | **3 passed** — both directions each run (~40 000 samples decoded per receiver in ~0.8 s, energy 5e-3 to 1.7e-2, both playing through a live unmuted element) |
| `.\scripts\e2e.ps1 -Drill -Repeat 3` | **3 passed** — 2 forced switches and 4-5 PLIs each run, picture 1280 -> 320 -> 1280; the drill that was flaky on plain loopback (§6, `1097671`) was 3/3 here |
| `.\scripts\e2e.ps1 -Tls -Repeat 3` | **3 passed, 3 skipped** — accounts half: `https://172.20.10.3:8443`, Secure+HttpOnly cookie stored, `/api/me` 200, wss roster 1 |
| `.\scripts\e2e.ps1 -Tls -AuthMode anonymous -Spec tls.spec.ts -Repeat 3` | **3 passed, 3 skipped** — anonymous half: secure context, capture, wss roster 1, no cookie |
| `.\scripts\e2e.ps1 -Lan` | **1 passed** — `http://172.20.10.3:8080` drops the Secure cookie (register 200, `/api/me` 401), which is why the gate runs over TLS |
| `OPENROOM_INTEROP=1 .\scripts\e2e.ps1 -Spec native-interop.spec.ts` | **1 passed** (1.1 m) — the WSL client decoded the real Chrome publisher: 1209 video frames / 0 errors, 3020 Opus frames / 0 errors, 0 PLIs, 0 gaps, 1->4 SFU switches |
| `.\scripts\audio-latency-real.ps1 -Label lan-trial` | **PASS** (10.3 m) — the real mouth-to-ear path on the mirrored network: drift **+0.130 s**, largest step 0.030 s, click **14.8 % FS**, 40/40 onsets; the client reads `mouth_to_ear_ms` 137-207 (probe 190.1), 0 decode errors, 0 gaps |
| `OPENROOM_CLIENTLOAD=1 .\scripts\e2e.ps1 -Spec clientload.spec.ts` (twice) | **1 passed** each (10.2 m) — the 20-tile meeting reads **1.029** and **0.974** browser cores, above the 11-19 baseline's 0.819; recorded in `perf/raw/`, cause unattributed (installed Chrome moved 157 -> 158 and the media path is now mirrored) |

That is every gate and every self-skipped spec of the trial's host-side protocol.
The phone side (`docs/phone-test-checklist.md`) is the operator's, and nothing
automated substitutes for it.
