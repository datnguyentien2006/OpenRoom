# Phase-1 E2E gate: two real browsers through the real product stack

Date: 2026-11-17. Driver: `scripts/e2e-room.ps1` (CDP-driven headless Chrome
×2, fake camera/mic). Server: `openroomd` release build under WSL2, configured by
`openroomd.toml` (the checked-in `openroomd.toml.example` with the machine's eth0
advertise address). Commit: `825b0f1`.

## What was exercised

Nothing simulated on the server side. Two real Chrome pages walked the real
product path, clicking the real buttons:

1. register (argon2 → session cookie)
2. create room (entitlement-checked) / join by id over the signalling WS
3. `getUserMedia` → SDP exchange over `POST /api/rooms/{id}/offer`
4. the media thread (one shard, ADR-0010) forwarding H.264 + Opus
5. roster events, roles, mic/cam state over the WS

The pages report through `window.__or` — a read-only hook in the shell
(`web/src/hook.ts`, installed as the last step of `main.ts`); the driver decides
nothing from "no exception".

## Measured result

| page | encoded (rid q) | encoded (rid h) | decoded remote | remote fps | lost |
|------|-----------------|-----------------|----------------|------------|------|
| alice (host) | 251 frames / 538 KB | 249 frames / 691 KB | 227 frames | 22 | 0 / 686 |
| bob (guest)  | 234 frames / 500 KB | 232 frames / 642 KB | 126 frames | 27 | 0 / 402 |

Both galleries rendered exactly 2 tiles (local + remote), both
`1280×720`, `readyState 4` (HAVE_ENOUGH_DATA). Rosters: host/guest correct.
openroomd log across all runs: no warnings, no errors, clean client add/remove.

**PASS.**

## What this gate does not claim

- **No PLI/rid-switch coverage here** — that was S2a's gate against the SFU
  (docs/perf/s2-ui.md §S2a); the product SFU is the same code lineage.
- **Audio was NOT verified here, and the earlier "Opus flowing" reading was
  wrong as a claim about hearing.** This run asserted only that Opus negotiated
  and that the SFU's own `sent_audio` counter moved — a statement about the
  server, not about anyone hearing anything. The manual pass on real hardware
  then found the call silent in both directions (remote audio was received and
  never attached to a playing element), while this gate stayed green. Audio is
  now covered end to end by `web/e2e/audio.spec.ts`, which asserts the
  receiver's decoded `totalSamplesReceived` / `totalAudioEnergy`; see
  `docs/perf/p1-gate.md` §3b. No audio-quality claim (echo, artefacts, codec
  tuning) is made here.
- **Two participants, one machine** — loopback network, fake device (a test
  pattern). Real-network behaviour (loss, congestion, the layer policy's
  estimator) is Phase-2 work, on the ADR-0010 plan.
- **No TLS yet** — plain HTTP on loopback; mkcert TLS is ADR-0012, wired in
  the deployment step.

## Bugs the gate caught (fixed in the same commit)

1. `openroomd` served every asset as `index.html`: the static handler
   prefix-checks canonicalised paths against `web_dir`, but `web_dir` was
   relative — a canonicalised path can never sit under a relative one. The
   SPA fallback then masked it (the shell loaded, assets didn't).
2. The shell's `$("#id")` helper passed selectors to `getElementById` —
   module init threw, so no event listener was ever attached. Silent: the
   page rendered, every click did nothing.
3. Driver race: waiting for "element visible" is not "script live". A click
   before listener-attach is a silent no-op. The barrier is now the shell
   module's last statement (`__or`).

## The shell was rebuilt since (side-track, 2026-11-17)

The single-file `main.ts` this gate drove became a small set of modules
(`screens/`, `components/`, `media.ts`, `signal.ts`, `nav.ts`, `i18n.ts`), and
joining now goes through a real pre-join screen with preview and device choice.
The driver contract did not move: `window.__or` still exposes the same six
probes with the same shapes, and `web/e2e/helpers.ts` traverses the pre-join step
(`#view-prejoin` → `#b-join-now` → `#view-room`) before any assertion runs. The
whole suite was re-run after the rebuild — see
[`p1-gate.md`](p1-gate.md) §3d for the numbers and what is deliberately
unchanged.
