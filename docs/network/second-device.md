# Second device on the LAN — options and trade-offs (Phase 1, item 2)

**Status: BLOCKED.** No option can be executed from this session without one of
three things only you can give: approval to edit `%USERPROFILE%\.wslconfig`,
elevation for a firewall rule, or the MSVC toolchain you deferred. Nothing was
changed. Details below so the decision is yours, not a guess.

## What the machine actually looks like (measured)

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

### A. WSL mirrored networking (`networkingMode=mirrored`) — recommended for a dev test

Add to `%USERPROFILE%\.wslconfig`:

```ini
[wsl2]
memory=10GB
networkingMode=mirrored
```

then `wsl --shutdown` (this kills every running WSL process, including the
build tree's open handles — the next build re-opens them).

- **Fixes both planes:** TCP 8443/8080 *and* UDP 7000, because WSL then shares
  the host's interfaces; `advertise` becomes `192.168.100.189:7000`.
- **Still needs** an inbound allow rule for TCP 8443 + UDP 7000 (admin, one
  time) — the firewall profile blocks inbound by default here.
- **Risks on this box:** VMware's `VMnet1`/`VMnet8` adapters are present and
  mirrored mode has a history of misbehaving alongside third-party virtual
  adapters. If it breaks, it breaks networking, not just the app.
- **Not run:** needs your approval (you asked to be asked) and it restarts WSL.

### B. `netsh interface portproxy` — insufficient

`portproxy` forwards **TCP only**. HTTP + WebSocket would reach the WSL server
from the LAN; **UDP 7000 cannot be forwarded**, so calls would connect, show a
roster, and never carry media. Also needs admin. Useful only to prove the UI is
reachable, which is not the gate.

### C. Native Windows build of `zoomd` — the shape production needs anyway

Build `zoomd` for `x86_64-pc-windows-msvc`, run it on the host: TCP 8443 and UDP
7000 bind directly, one firewall rule, no WSL networking in the path.

- **Blocked on:** VS Build Tools (MSVC), which you deferred. The tree is also
  currently configured with `OPENSSL_LIB_DIR`/`OPENSSL_INCLUDE_DIR` for WSL
  (`crates/zoom-media` pulls openssl through str0m), so the Windows build needs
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

Pick one and I will do it:

1. **A** — you approve the two-line `.wslconfig` change; I make it, restart WSL,
   add the firewall rules (needs an elevated prompt from you), re-run gates 1–3
   with `advertise` set to the LAN address, and report.
2. **C** — you un-defer VS Build Tools; I build the native binary, run it, and
   the LAN test becomes the packaging test.
3. **B** — accept a TCP-only reachability demo, explicitly *not* a call.

Until then this item is **BLOCKED**, and the Phase-1 claim stays: two
participants on **this** machine, real browsers, real encoders.