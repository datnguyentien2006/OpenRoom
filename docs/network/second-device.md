# Second device on the LAN — options and trade-offs (Phase 1, item 2)

**Status: APPLIED then REVERTED on this machine (2026-11-23); automated gates
accepted, no phone test run.** The operator chose Option A (WSL mirrored
networking). The scripts and documentation are written and committed
(`scripts/lan-setup.ps1`, `scripts/lan-revert.ps1`, `scripts/lan-verify.ps1`,
`scripts/dev-cert.ps1`, [`lan-setup-howto.md`](lan-setup-howto.md)), and it was
applied and exercised: under mirrored mode the host-browser gate was green —
`.\scripts\e2e.ps1` **30 passed, 6 skipped, 0 failed** (57.1 s) — after fixing
two defects the slower path exposed: the publisher raced the seat (pub offer sent
before the socket's `attach` → `403`), and `pidOf` read the roster before
`peer_joined` arrived. The rest of the host-side protocol was green too —
`-Audio`, `-Drill`, `-Tls` (both halves) and `-Lan`, the native-client meeting,
and the real mouth-to-ear latency drill (**PASS**, drift +0.130 s) — every
receipt in [`perf/p1-gate.md`](../perf/p1-gate.md) §8; the shipped fixes are
`ddc195a`, `1441550`, `7482e5a`. The operator then **reverted** the setup
(`scripts/lan-revert.ps1` + `wsl --shutdown`), returning the machine to NAT;
`lan-setup.ps1` must be re-run to test a phone. **No phone test has been run**,
and the revert itself left two desktop-side gaps recorded in
[`../phone-test-checklist.md`](../phone-test-checklist.md) (elevated removal of
the `OpenRoom LAN` firewall rules; the dev leaf's SAN still on the LAN address).

## What the machine looked like when the option was chosen (measured)

| Thing | Value |
|---|---|
| Host LAN address | `192.168.100.189/24` (Wi-Fi) |
| WSL virtual switch | `vEthernet (WSL)` `172.19.208.1/20` |
| WSL eth0 | `172.19.217.76/20` |
| `.wslconfig` | `[wsl2] memory=10GB`, `[experimental] autoMemoryReclaim=gradual` — **no `networkingMode`** |
| `netsh interface portproxy` | empty |
| Firewall | Domain/Private/Public all enabled, inbound default **block** (NotConfigured) |
| WSL | 3.0.5.0, kernel 6.18.58.1 |

Two facts follow, and they are the whole problem:

1. WSL2 is in **NAT** mode. Its `172.19.217.76` lives on a host-only Hyper-V
   switch. Another machine on `192.168.100.0/24` has no route to it. This is not
   a firewall question — nothing on the LAN can address that subnet.
2. The media plane puts the WSL eth0 address into SDP answers (`http.advertise`).
   A LAN browser could be served the page and even complete signalling, then
   ICE would try to reach an unroutable address.

## The options

### A. WSL mirrored networking (`networkingMode=mirrored`) — chosen

Add to `%USERPROFILE%\.wslconfig`:

```ini
[wsl2]
memory=10GB
networkingMode=mirrored

[experimental]
hostAddressLoopback=true
```

then `wsl --shutdown` (this kills every running WSL process, including the
build tree's open handles — the next build re-opens them).

`hostAddressLoopback` is for a browser **on this machine**. Mirrored mode
otherwise makes WSL treat the host's own LAN address as local (`ip route get
<lan>` -> `local ... dev lo`), so the SFU's media replies to that address loop
back inside WSL and ICE never completes; the host-browser gate and the "open the
LAN URL in this PC's Chrome" step both depend on it. A phone over the real LAN
does not.

- **Fixes both planes:** TCP 8443 and UDP 7000 *and* plain HTTP 8080 (opt-in),
  because WSL then shares
  the host's interfaces; `advertise` becomes the host's LAN address.
- **Still needs** an inbound allow rule for TCP 8443 + UDP 7000 (admin, one
  time) — `-AllowPlainHttp` adds TCP 8080 for the Android-Chrome quick path.
  The firewall profile blocks inbound by default here.
- **Implemented as scripts:** `scripts/lan-setup.ps1` (idempotent, `-WhatIf`)
  writes the `.wslconfig` keys, the narrow rules on **both** the Windows and
  Hyper-V firewalls, and a git-ignored `openroomd.local.toml`. `scripts/dev-cert.ps1`
  adds the LAN address to the dev leaf's SAN. `scripts/lan-revert.ps1` undoes it.
- **Risks on this box:** VMware's `VMnet1`/`VMnet8` adapters are present and
  mirrored mode has a history of misbehaving alongside third-party virtual
  adapters. If it breaks, it breaks networking, not just the app.
- **Not run:** needs elevation and your `wsl --shutdown`.

### B. `netsh interface portproxy` — insufficient

`portproxy` forwards **TCP only**. HTTP + WebSocket would reach the WSL server
from the LAN; **UDP 7000 cannot be forwarded**, so calls would connect, show a
roster, and never carry media. Also needs admin. Useful only to prove the UI is
reachable, which is not the gate.

### C. Native Windows build of `openroomd` — the shape production needs anyway

Build `openroomd` for `x86_64-pc-windows-msvc`, run it on the host: TCP 8443 and UDP
7000 bind directly, one firewall rule, no WSL networking in the path.

- **Blocked on:** VS Build Tools (MSVC), which you deferred. The tree is also
  currently configured with `OPENSSL_LIB_DIR`/`OPENSSL_INCLUDE_DIR` for WSL
  (`crates/openroom-media` pulls openssl through str0m), so the Windows build needs
  its own dependency story (vendored openssl or the rustls/ring path).
- **Why it matters:** this is not a workaround, it is the real packaging path
  (ADR-0001/0002 work). A dev-mode proxy would be thrown away; this would not.

### D. Userspace UDP relay on the host — not for a gate

A small relay binding `192.168.100.189:7000` and forwarding to
`172.19.217.76:7000` with a per-client flow table, plus `advertise =
192.168.100.189:7000`.

- **Works in principle** without touching `.wslconfig`, but still needs an
  inbound UDP firewall rule (admin), adds a hop and a failure mode that exists
  only on the dev box, and is unverified code in the packet path.
- **Wrong shape:** that is a NAT-traversal problem, and Phase 2's answer is TURN,
  not a hand-rolled relay. Building it now would be the throwaway kind of work.

## What would unblock it

**Chosen: A.** The scripts and docs are in place; the operator runs the elevated
parts (`lan-setup.ps1`, `dev-cert.ps1`, `wsl --shutdown`) and then the trial
protocol. See [`lan-setup-howto.md`](lan-setup-howto.md).

The LAN address is no longer a constant anywhere: `lan-setup.ps1` detects it
from the interface with the default route (today that is the phone-hotspot
Wi-Fi, `172.20.10.3/28`), writes it into the git-ignored `openroomd.local.toml`, and
`dev-cert.ps1` adds it to the certificate. **B** (TCP-only) and **D** (a
hand-rolled relay) remain rejected for the reasons above. **C** stays the
production path, deferred with MSVC.