# Phase-1 manual checklist — real camera, real mic, two windows

For you to run by hand. The automated gate uses fake devices; this is the only
way to know that a real capture path, a real speaker, and a real second
participant behave. **Use headphones** — two windows on one machine with open
speakers will feed back and ruin the audio check.

Everything below runs locally: one `zoomd`, two Chrome windows, one machine.

## 0. Start the server

```powershell
cd C:\Zoom-Rust
.\scripts\e2e.ps1 -Serve
```

It builds the web shell, starts `zoomd` from a generated config (accounts in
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

## 2. Register and create

| # | Do | Expect |
|---|---|---|
| 1 | In window A: user id `alice`, display name `Alice`, password ≥ 8 chars → **Create account** | Lobby appears, "Alice" top-left |
| 2 | **New room** (leave passcode empty) | Room view, a room id like `4f2a1-9c0e3-b71d`, camera preview tile of yourself |
| 3 | Allow camera + microphone when Chrome asks | Your tile shows live video and its meter/level moves when you talk. **If the camera is already held by the other window**, Chrome refuses with `NotReadableError` and the room shows a red line `no local capture (...)` — that is the expected behaviour, not a crash; note the message and continue (that window is a receiver). |

## 3. Join from the second window

| # | Do | Expect |
|---|---|---|
| 4 | Window B: register `bob` → lobby | Lobby appears |
| 5 | Paste the room id → **Join** | Room view; two tiles: yours and Alice's |
| 6 | Window A | Alice's gallery grows to two tiles; roster lists both, Alice `host`, Bob `guest` |
| 7 | **Headphones on**, talk | Both windows: audio in both directions, no echo, no robotic artefacts |
| 8 | Wave / move | Motion in both remote tiles, roughly 1/4 s behind the local preview or better |

Record what you see:

- resolution of the remote tile (Chrome: `chrome://webrtc-internals` →
  `inbound-rtp` → `frameWidth` × `frameHeight`): ______
- `framesPerSecond` on that inbound stream: ______
- mouth-to-ear delay, roughly (`frameDecoded` vs `framesEncoded` timing, or just
  your impression): ______

## 4. Controls and roster state

| # | Do | Expect |
|---|---|---|
| 9 | Window A: **Mic off** | B's roster shows Alice `muted` within a second; B hears nothing from Alice |
| 10 | **Mic on**, then **Cam off** | Roster flag flips to `cam off`; B's Alice tile freezes on the last frame (no renegotiation) and recovers on **Cam on** |
| 11 | Window B: **Leave**, then join the same room id again | A sees the roster drop to one and come back; media resumes without a stuck tile |
| 12 | Window A: **Leave** | Both return to the lobby; reopening the room works |

## 5. Refusals (these must fail cleanly, not quietly)

| # | Do | Expect |
|---|---|---|
| 13 | Window B: join a non-existent room id | An error line in the room view, no tiles, no spinner forever |
| 14 | Window A: create a room **with a passcode**, B joins without it | Refused with an error; B stays out |
| 15 | B joins with the passcode | Joins normally |
| 16 | Window B: register a name that already exists (`alice`) | "user already exists" style refusal, stays on the auth view |
| 17 | Window B: log in as `alice` with a wrong password | Refusal — and it must look the same as an unknown user (same status/message shape) |

## 6. Optional: watch the SFU switch layers live

With both windows in the room, in window A's DevTools console:

```js
const room = document.getElementById('room-id').textContent;
const me = window.__zr.roster().find(p => p.role === 'host').user_id;
await fetch(`/api/rooms/${room}/switch`, {
  method: 'POST',
  headers: { 'content-type': 'application/json' },
  body: JSON.stringify({ user_id: me, to: 'q' }),
}).then(r => r.text());
window.__zr.tiles();
```

Expect the **remote** tile (not your own preview) to drop to roughly a quarter
width within a second or two and stay there — the layer is pinned, the 5 s rank
tick must not undo it. Then `to: 'h'` and expect it back at full size. If you
want the numbers behind it, `await window.__zr.subStats()` shows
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
per window: tiles seen, capture error (if any), `window.__zr.capture()`:
anything that felt wrong:
```

For the audio and tile questions, the page exposes the exact numbers — open each
window's DevTools console and paste:

```js
JSON.stringify(await window.__zr.audioStats(), null, 1)  // inbound-rtp: totalSamplesReceived, totalAudioEnergy, concealedSamples
JSON.stringify(window.__zr.capture())                    // {error, video, audio} for THIS window
window.__zr.tiles()                                      // [{id, ready, w, h}] — which tiles this window rendered
```

`totalSamplesReceived` and `totalAudioEnergy` are the only "I actually heard
it" signals on the receiving side: if they stay at `0` while `packetsReceived`
climbs, the audio arrived but nothing is decoding/playing it — say so with both
numbers.

Known limits going in, so you do not spend time re-finding them:

- **One machine, two windows.** PC speakers/headphones and a single camera; this
  says nothing about two physical endpoints (see `docs/network/second-device.md`).
- **No TURN, no ICE restart, no reconnect UI.** A network change mid-call drops
  the socket and the page says "socket closed".
- **No recording, no screen share, no chat** — all out of Phase 1.
- **The second window's audio is what your microphone hears**, so the far end of
  a real call is untested here; loopback latency is not network latency.