# Status ledger — closure task before M3 and the LAN setup

Reconstructed from the repo, `docs/` and `git log` on 2026-11-22. Status is
**done** only when a path in this tree proves it; anything I could not prove is
**not done** (or **UNVERIFIED** when it ran but left no receipt). The "commit"
column is the commit that carries the evidence, or `step 1` for this pass.

| # | Item | Status | Evidence | Commit |
|---|---|---|---|---|
| 0 | `zr-ear/` ignored, never committed; scan rejects `*.wav`/`*.raw` and the path | done | `.gitignore`; `scripts/sensitive-scan.ps1`; `git rev-list --all -- zr-ear` = 0 | 5003157 |
| 1a-i | TLS gate for the anonymous flow (`-Tls -Repeat 3`), current tree | done | both halves on `6310cc4`: accounts `-Tls -Repeat 3` **3 passed** (Secure+HttpOnly cookie stored, `/api/me` 200, wss roster 1) and anonymous `-Tls -AuthMode anonymous -Spec tls.spec.ts -Repeat 3` **3 passed** (secure context, `getUserMedia`, wss roster, no cookie); `scripts/e2e.ps1` gained `-AuthMode` because one server is one mode | step 7 |
| 1a-ii | `-Audio -Repeat 3`, current tree | done | `gate.ps1 -Full` on `571e98e`: e2e-audio **3 passed** (receipt `docs/perf/gate-latest.txt`) | step 8 |
| 1a-iii | `-Drill -Repeat 3`, current tree | done | `gate.ps1 -Full` on `571e98e`: e2e-drill **3 passed** | step 8 |
| 1a-iv | `-Parity`, current tree | done | `gate.ps1 -Full` on `571e98e`: e2e-parity **4 passed** | step 8 |
| 1a-v | `-Audit` (axe), current tree | done | `gate.ps1 -Full` on `571e98e`: e2e-audit **13 passed** | step 8 |
| 1b-i | Clean-room audit re-run on current CSS/markup | done | `docs/ui/clean-room-audit.md` — REVIEW: 2 phrase-level, 5 colour, 0 identifier overlaps | step 1 |
| 1b-ii | `vi-review --check` | done | `docs/ui/vi-review.md`; `python scripts/gen-vi-review.py --check` rc=0 | step 1 |
| 1b-iii | QR encoder ADR: names, versions, licences, sizes | done | `docs/adr/0022-qr-encoding.md`; `web/package.json` (`qrcode-generator` 1.4.4 MIT, `jsqr` 1.4.0 Apache-2.0) | historic |
| 1b-iv | Bundle size vs the 150 KB gzip budget | done | 34.17 KB gzip total (index 4.6 + CSS 5.1 + JS 25.3), 22.8 % of budget | step 1 |
| 1c-i | Share-screen warnings: anyone with the QR can join; localhost/127.0.0.1/WSL-address warning | done | `web/src/screens/share.ts` (both warnings) + `web/src/net-info.ts` `isLocalOnlyHost`; `web/e2e/share.spec.ts` "the share screen warns that anyone with the code can join and that a loopback link is local-only" | 3edae3b |
| 1c-ii | Password masked by default with reveal | done | `web/src/screens/share.ts` (`MASK`, `revealed`, `b-pass-show`, `aria-pressed`) + `web/src/styles/components.css`; `share.spec.ts` "the passcode is masked by default, can be revealed, and can be generated" | 3edae3b |
| 1c-iii | Room-ID generator uses `crypto.getRandomValues` | done | `web/src/screens/welcome.ts` (`block()` seeds a `Uint32Array`) | historic |
| 1c-iv | Password generator | done | `web/src/screens/welcome.ts` (`b-pass-gen`, `crypto.getRandomValues`); `share.spec.ts` "the passcode is masked by default, can be revealed, and can be generated" | 3edae3b |
| 1c-v | Copy fallback | done | `web/src/clipboard.ts` (`copyText`/`selectText`, legacy `execCommand` path); `web/e2e/share.spec.ts` "copy falls back to a legacy execCommand when the clipboard API is absent" | 3edae3b |
| 1c-vi | `docs/phase1-manual-checklist.md` for the anonymous flow | not done | the checklist is the accounts flow only | — |
| 1d-i | `parity/index.html` with prototype/product diffs | done | `docs/ui/parity/index.html`; `docs/ui/parity.md` | historic |
| 1d-ii | ADR-0021 Accepted; ADR-0013 amended | done | `docs/adr/0021-rune-canvas-web-frontend.md`; `docs/adr/0013-ui-shell-typescript-native-dom.md` | historic |
| 1d-iii | `deny.toml` and the Rune clone cleaned | done | `deny.toml` ignores only `paste`/`ttf-parser`; `Cargo.toml` has `exclude = ["spikes"]` | historic |
| 1d-iv | `docs/rust-inventory.md` and README/architecture wording | done | `docs/rust-inventory.md` exists; no E2EE/P2P claim in `README.md` or `docs/architecture.md` | historic |
| 1e-i | Rate-limiter pruning with the 100,000-address test | done | `crates/zoom-http/src/ratelimit.rs` `a_hundred_thousand_addresses_leave_a_table_that_is_bounded_and_expires` | historic |
| 1e-ii | Capacity defaults: ~20, unlimited; large plan 100/30 h; both auth modes | done | `crates/zoomd/src/main.rs` asserts 20/0 and 100/108000; the gate runs both modes | historic |
| 1f-i | 30-minute churn run | done | `docs/perf/s6-load.md` §4.2; `docs/perf/raw/churn-30min-2026-11-22T09-51-11.json` (+`.jsonl`, `.load`) — 1326 sessions created and closed, stale routes 0, fds/threads restored | step 6 |
| 1f-ii | 1-room vs 2-rooms RSS | done | `docs/perf/s6-load.md` §4.2; `docs/perf/raw/rss-1room-2026-11-22T10-21-14.json` and `rss-2room-2026-11-22T10-31-18.json` - 213 MB vs 397 MB for 2× the streams | step 6 |
| 1g-i | Chat / raise-hand / reactions: status only | done (status) | not implemented; rendered disabled with the "not wired yet" badge in `web/src/screens/room.ts` | historic |
| 1h-i | `docs/m3-plan.md` exists (refresh in step 7a) | done | `docs/m3-plan.md` | historic |
| 1h-ii | `docs/m4-plan.md` exists | done | `docs/m4-plan.md` | historic |
| 1h-iii | `docs/project-memory.md` is canonical; what was merged | done | repo copy is a 7-line strict superset of the Downloads original (`zoom-proto`, the desktop-client bullet, S7/ADR-0021, Next-Step 4); 0 lines missing, nothing merged | step 1 |
| 1h-iv | `.github/workflows/windows.yml` is `workflow_dispatch`-only | done | `.github/workflows/windows.yml` — the `push`/`pull_request` triggers were removed | step 1 |
| 1h-v | `.github/workflows/windows.yml` is **not pushed** | not met | tracked at 10011de and present on `origin/main`; cannot be un-pushed without a history rewrite, which the standing rules forbid | 10011de |
| 1i-i | `docs/desktop-acceptance.md` | done | path exists | historic |
| 1i-ii | `docs/desktop-manual-checklist.md` | done | path exists | historic |
| 1i-iii | `docs/phone-test-checklist.md` | done | path exists | historic |
| 1i-iv | `docs/network/second-device.md` | done | path exists | historic |
| 1j | e2e `moderation.spec.ts` co-host race (was unlisted in every report) | done | 7/20 on d70e8b9, 9/20 on the pre-fix HEAD, 20/20 after; WS regression in `crates/zoom-http/tests/smoke.rs` (fails on the old fan-out); five plain runs green | step 3 |

**Counts: 35 rows — 32 done, 1 not done, 0 UNVERIFIED, 1 not met, 1 done (status).**
(Re-verified 2026-11-23: rows `1c-i`/`1c-ii`/`1c-iv`/`1c-v` moved to **done** on
the evidence of `3edae3b`, which shipped the share warnings, the mask/reveal
control, the passcode generator and the clipboard fallback.)

Open P0/P1: none. The single not-done row is `1c-vi` (a phase-1 anonymous-flow
manual checklist), **P2**; the `windows.yml` "not pushed" clause is a P2 history
fact, not an open defect: the workflow is dispatch-only, so it cannot run on its
own.

## LAN round (2026-11-23) — automated gates accepted, manual phone test not run

The LAN trial's host-side protocol passed under mirrored networking and is
**accepted at `0589362`** (`perf/p1-gate.md` §8): `e2e plain` 30 passed / 6
skipped, `-Audio`/`-Drill` 3 passed each, `-Tls` both halves 3 passed each,
`-Lan` 1 passed, native-interop 1 passed, `audio-latency` PASS (drift +0.130 s).
`clientload` passed but read above the recorded baseline (cause unattributed).
The operator then **reverted** the setup (`lan-revert.ps1` + `wsl --shutdown`;
`.wslconfig` back to no `networkingMode`, WSL on NAT). The **manual phone test was
not run on hardware** (`phone-test-checklist.md`), and the revert left two
desktop-side items: the standard firewall store still holds `ZoomRS LAN TCP 8443`
and `ZoomRS LAN UDP 7000` (elevated removal; the Hyper-V store is clear), and the
dev leaf `%LOCALAPPDATA%\mkcert\zoomrs\dev.pem` still carries `172.20.10.3` in
its SAN (pre-LAN backup present).
The clean-room result is REVIEW, not PASS: the second phrase-level overlap is
`crates/zoom-desktop/src/i18n.rs` "Start or join a meeting" (also in the APK and
already in `web/src/catalog.en.ts`). It is generic UI vocabulary, not copied
prose — recorded as P2.
