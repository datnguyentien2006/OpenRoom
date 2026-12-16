# Phase-1 manual checklist — real camera, real mic, two windows

For you to run by hand. The automated gate uses fake devices; this is the only
way to know that a real capture path, a real speaker, and a real second
participant behave. **Use headphones** — two windows on one machine with open
speakers will feed back and ruin the audio check.

Everything below runs locally: one `openroomd`, two Chrome windows, one machine.

## 0. Start the server

```powershell
cd <checkout>   # repo root folder (C:\Zoom-Rust until the Phase-5 rename, then C:\OpenRoom)
.\scripts\e2e.ps1 -Serve
```

It builds the web shell, starts `openroomd` from a generated config (accounts in
memory: a restart forgets users), verifies `/healthz`, prints the URL
(`http://localhost:8080`), and waits. `Ctrl+C` stops it.

Optional variant: `.\scripts\e2e.ps1 -Tls -Serve` serves
`https://172.19.217.76:8443` — the non-loopback origin. Chrome will show a
certificate warning unless you ran `mkcert -install` once from an elevated
prompt; "Advanced → Proceed" also works for a manual pass, but the point of that
origin is the gate, not this checklist.

## 1. Two windows that are actually two users

Cookies are per profile, so **two normal windows would share one session**. Use
one of:

- window A: a normal Chrome window;
- window B: an Incognito window (`Ctrl+Shift+N`) — it has its own cookie jar.

(Or two separate Chrome profiles if you prefer the camera permission to stick.)

## 2. Register, then start a meeting

| # | Do | Expect |
|---|---|---|
| 1 | In window A: user id `alice`, display name `Alice`, password ≥ 8 chars → **Create account** | Home appears, "Signed in as Alice" |
| 2 | In **Start a meeting** (leave passcode empty) → **Start** | The **pre-join** screen: a live preview of yourself, microphone/camera toggles, device selects, and the meeting id |
| 3 | Allow camera + microphone when Chrome asks (the prompt appears while the preview starts) | The preview shows live video; the toggles stay enabled. **If another window already holds the camera**, the preview area shows a red banner `No local capture (NotReadableError: …)` and the button says **Join without a camera** — that is the expected behaviour, not a crash; note the message and continue (that window joins as a receiver). |
| 4 | Click **Join now** | The meeting: your own tile plus the room header (id, connection badge, participant count) |

## 3. Join from the second window

| # | Do | Expect |
|---|---|---|
| 5 | Window B: register `bob` → home | Home appears |
| 6 | Paste the room id → **Join** | Same pre-join screen, with Alice's room id |
| 7 | **Join now** | Meeting; two tiles: yours and Alice's |
| 8 | Window A | Alice's gallery grows to two tiles; the participants panel lists both, Alice `host`, Bob `guest` |
| 9 | **Headphones on**, talk | Both windows: audio in both directions, no echo, no robotic artefacts |
| 10 | Wave / move | Motion in both remote tiles, roughly 1/4 s behind the local preview or better |

Record what you see:

- resolution of the remote tile (Chrome: `chrome://webrtc-internals` →
  `inbound-rtp` → `frameWidth` × `frameHeight`): ______
- `framesPerSecond` on that inbound stream: ______
- mouth-to-ear delay, roughly (`frameDecoded` vs `framesEncoded` timing, or just
  your impression): ______

## 4. Controls and roster state

| # | Do | Expect |
|---|---|---|
| 11 | Window A: **Mute** | The button turns red and says **Unmute**; B's participant panel shows Alice's mute flag within a second; B hears nothing from Alice |
| 12 | **Unmute**, then **Stop video** | The flag flips to camera-off, A's own tile hides the picture; B's Alice tile freezes on the last frame (no renegotiation) and recovers on **Start video** |
| 13 | Window B: **Leave** → confirm **Leave** in the dialog | B returns home; A's count drops to 1. B joins the same id again and media resumes without a stuck tile |
| 14 | Window A: **Leave** → confirm | Returns home; reopening the meeting works |

## 5. Refusals (these must fail cleanly, not quietly)

| # | Do | Expect |
|---|---|---|
| 15 | Window B: join a non-existent room id | The meeting view opens, the error line says the join failed, no tiles, no spinner forever |
| 16 | Window A: start a room **with a passcode**, B joins without it | Refused with an error; B stays out |
| 17 | B joins with the passcode | Pre-join, then the meeting |
| 18 | Window B: register a name that already exists (`alice`) | "user already exists" style refusal, stays on the auth view |
| 19 | Window B: log in as `alice` with a wrong password | Refusal — and it must look the same as an unknown user (same status/message shape) |

## 6. Optional: watch the SFU switch layers live

With both windows in the room, in window A's DevTools console:

```js
// The switch is addressed to *your own* participant id (the subscriber whose
// picture you are watching) and needs the tab's bearer credential - the same
// token the socket uses. Without the header the endpoint answers 401 and the
// picture never moves, which is exactly how the Step 4 manual check failed.
const room = document.getElementById('room-id').textContent;
const held = JSON.parse(sessionStorage.getItem('zr.participant') ?? '{}');
const me = window.__or.roster().find((p) => p.role === 'host')?.participant_id;
// The decoded picture, not the tile's CSS box: the wrapper keeps its layout
// size while `videoWidth`/`videoHeight` follow the layer.
const size = () =>
  window.__or
    .tiles()
    .filter((t) => t.id.startsWith('tile-remote'))
    .map((t) => `${t.w}x${t.h}`)
    .join(',');
const sw = async (to) => {
  const before = size();
  const r = await fetch(`/api/rooms/${room}/switch`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: `Bearer ${held.token}` },
    body: JSON.stringify({ participant_id: me, to }),
  });
  const body = await r.text();
  // The switch waits for a keyframe; 2 s covers the 300 ms debounce plus the
  // encode (`q` avg 1.82 ms / `h` avg 4.13 ms,
  // docs/perf/raw/send-latency-under-video-2026-11-25T04-37-04-837Z.txt).
  await new Promise((done) => setTimeout(done, 2000));
  console.log(`sw("${to}") ${r.status} ${body} | ${before} -> ${size()}`);
};
await sw('q');
await sw('h');
await sw('q');
```

Expect the **remote** tile (not your own preview) to drop to roughly a quarter
width within a second or two and stay there — the layer is pinned, the 5 s rank
tick must not undo it. Then `to: 'h'` and expect it back at full size. If you
want the numbers behind it, `await window.__or.subStats()` shows
`frames`/`keyFrames` climbing across the switch.

## 7. What to report back

Copy this and fill it in — the failures are worth more than the passes:

```
start mode (plain/TLS):            alice/bob browsers + profiles:
camera + mic permission:           remote resolution @ fps:
audio both ways (headphones):      echo/artefacts:
mic/cam toggle propagation:        leave/rejoin:
passcode + bad-credentials refusals:
layer switch (optional step 6):    remote tile 1280 -> ___ -> ___
per window: tiles seen, capture error (if any), `window.__or.capture()`:
anything that felt wrong:
```

For the audio and tile questions, the page exposes the exact numbers — open each
window's DevTools console and paste:

```js
JSON.stringify(await window.__or.audioStats(), null, 1)  // inbound-rtp: totalSamplesReceived, totalAudioEnergy, concealedSamples
JSON.stringify(window.__or.capture())                    // {error, video, audio} for THIS window
window.__or.tiles()                                      // [{id, ready, w, h}] — which tiles this window rendered
```

`totalSamplesReceived` and `totalAudioEnergy` are the only "I actually heard
it" signals on the receiving side: if they stay at `0` while `packetsReceived`
climbs, the audio arrived but nothing is decoding/playing it — say so with both
numbers.

Known limits going in, so you do not spend time re-finding them:

- **One machine, two windows.** PC speakers/headphones and a single camera; this
  says nothing about two physical endpoints (see `docs/network/second-device.md`).
- **No TURN, no ICE restart, no reconnect UI.** A network change mid-call drops
  the socket, the badge turns red and a banner says the connection to the server
  closed; rejoining creates a new session.
- **No recording, no screen share, no chat** — all out of Phase 1.
- **The second window's audio is what your microphone hears**, so the far end of
  a real call is untested here; loopback latency is not network latency.