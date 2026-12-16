# Phone on the LAN — what to run, what it exposes, how to undo it

This is Option A of [`second-device.md`](second-device.md): WSL **mirrored
networking**, so a phone on the same network can reach `openroomd` at this
machine's own LAN address — HTTPS/WSS on **8443** and the SFU's media on
**UDP 7000**. `-AllowPlainHttp` adds plain HTTP on **8080** for the Android
quick path, which is opt-in because it carries the passcode in clear text.

Everything here is a script you run. The elevated steps **have been applied on
this machine** (2026-11-23 — see [`second-device.md`](second-device.md)), so the
commands below are the record of what was run and the way to re-run or undo it.

> **Read this first.** The dev server is **anonymous**: anyone who can reach it
> can create rooms. The rules below are limited to your **local subnet** and the
> **Private** network profile, and that is deliberate. **Never** do this on
> public Wi-Fi, a café, an airport or a hotel network. The phone hotspot counts
> as a network you control; a stranger's Wi-Fi does not.

## What changes on the machine

| Change | Where | Why |
|---|---|---|
| `networkingMode=mirrored` | `%USERPROFILE%\.wslconfig`, under `[wsl2]` | WSL stops hiding behind a NAT address and shares the host's LAN address |
| `hostAddressLoopback=true` | `%USERPROFILE%\.wslconfig`, under `[experimental]` | with mirrored mode, WSL otherwise treats the host's own LAN address as local, so SFU media replies to a browser **on this same PC** loop back inside WSL and ICE never completes (a phone over the real LAN is unaffected) |
| `OpenRoom-LAN-Tcp-8443` | Windows Defender Firewall **and** Hyper-V firewall | inbound HTTPS/WSS, Private profile, local subnet only |
| `OpenRoom-LAN-Tcp-8080` | same | inbound plain HTTP, for the Android-Chrome flag path; **opt-in** via `-AllowPlainHttp` |
| `OpenRoom-LAN-Udp-7000` | same | inbound SFU media |
| `openroomd.local.toml` | repo root, **git-ignored** | the detected LAN address lives here, never in a committed file |

`.wslconfig` is backed up to `.wslconfig.openroom-bak-<timestamp>` before it is
touched; the path is printed. The script does **not** change the Hyper-V
inbound default, the trust store, or any certificate.

## The commands, in order

Run these from the repo root. Steps 1 and 3 need **elevated** PowerShell
(Run as administrator); the others do not.

```powershell
# 1. See the plan; change nothing.
.\scripts\lan-setup.ps1 -WhatIf

# 2. If the plan looks right, apply it.
.\scripts\lan-setup.ps1

# 2b. Optional, only for the Android-Chrome plain-HTTP path: also open 8080.
#     It carries the passcode in clear text on the LAN.
.\scripts\lan-setup.ps1 -AllowPlainHttp

# 3. Put the LAN address into the dev certificate's SAN (no trust store, no
#    `mkcert -install`; the old leaf is backed up).
.\scripts\dev-cert.ps1

# 4. Apply the networking change. This restarts WSL.
wsl --shutdown

# 5. Start openroomd with the generated config, from the repo root.
wsl -d Ubuntu-24.04 -- bash -lc 'cd /mnt/c/<checkout> && ./target/release/openroomd openroomd.local.toml'
```

In another PowerShell window, without elevation:

```powershell
# 6. Prove the LAN side from Windows: /api/mode over HTTPS, media port, candidate.
.\scripts\lan-verify.ps1
```

`lan-verify.ps1` should print the LAN address, `HTTPS : ok`, the two advertised
media candidates (`<LAN-IP>:7000` and `127.0.0.1:7000`), and `media UDP : bound`.
Then open `https://<LAN-IP>:8443/` in this machine's Chrome and, from the phone,
open the invitation link or scan the QR on the share screen.

> If `lan-setup.ps1` refuses with "is on the Public profile", switch that one
> network to Private first (elevated), then re-run it:
> `Set-NetConnectionProfile -InterfaceAlias 'Wi-Fi' -NetworkCategory Private`.
> Set it back when the phone test is done:
> `Set-NetConnectionProfile -InterfaceAlias 'Wi-Fi' -NetworkCategory Public`.

## How to revert

```powershell
# 1. Remove the rules and restore the .wslconfig backup (elevated).
.\scripts\lan-revert.ps1

# 2. Apply it.
wsl --shutdown
```

`lan-revert.ps1` removes exactly the rules whose name starts with `OpenRoom-LAN`
from both firewall stores and restores the backup it recorded. It leaves
`openroomd.local.toml` in place (it is git-ignored); delete it if you no longer want
it. If setup found the `.wslconfig` keys already present, it made no backup and
revert leaves your settings alone.

## If the phone cannot connect

Check in this order — each one explains a real failure mode:

| Symptom | Likely cause | What to check |
|---|---|---|
| Link opens, then "site can't be reached" | guest Wi-Fi / AP isolation | the phone and this PC must be on the **same** subnet; many guest networks block client-to-client traffic |
| Worked yesterday, not today | DHCP gave this machine a new address | re-run `lan-verify.ps1`; if the address changed, re-run `lan-setup.ps1` and `dev-cert.ps1` (the config and SAN follow the detected address) |
| HTTPS times out, `lan-verify` says FAILED | a firewall rule did not apply | confirm the network is **Private**; `Get-NetFirewallRule -DisplayName 'OpenRoom-LAN*'` and `Get-NetFirewallHyperVRule -DisplayName 'OpenRoom-LAN*'` should list two each (three with `-AllowPlainHttp`) |
| Browser warns about the certificate | the leaf's SAN lacks the LAN address | run `.\scripts\dev-cert.ps1` again, then `wsl --shutdown`; `lan-verify.ps1` prints what `/api/mode` advertises |
| Video but no audio, or the call never connects | UDP 7000 blocked | the UDP rule must exist in **both** firewalls; some networks block UDP entirely |
| The call never connects in this PC's **own** Chrome, while the phone works | `hostAddressLoopback` missing | SFU media replies to this host's LAN address loop back inside WSL; re-run `lan-setup.ps1` and `wsl --shutdown`. Inside WSL, `ip route get <LAN-IP>` must not answer `local ... dev lo` |
| `wsl --shutdown` then nothing answers | openroomd not started, or started before the switch | start it again (step 5); check `lan-verify.ps1` |

## The phone side

**Android Chrome (quick path, no certificate):** Chrome refuses `getUserMedia` on
a plain-HTTP origin unless the origin is `localhost`. For a one-off test you can
allow an insecure origin for the LAN address:

1. `chrome://flags/#unsafely-treat-insecure-origin-as-secure`
2. add `http://<LAN-IP>:8080`
3. relaunch Chrome, open `http://<LAN-IP>:8080/`

This is a test-only switch: the passcode and the participant token travel in
clear text on that origin. Prefer HTTPS when the certificate is in place.

**iOS Safari:** Safari has no such flag, so HTTPS is required. Install **only**
the mkcert root certificate — `%LOCALAPPDATA%\mkcert\rootCA.pem` — as a
profile, then trust it under *Settings → General → About → Certificate Trust
Settings*. **Never copy `rootCA-key.pem` to a phone**: the key can mint
certificates for anything, and the phone does not need it.

To remove it afterwards: *Settings → General → VPN & Device Management →*
delete the mkcert profile, then *Settings → General → About → Certificate Trust
Settings* to confirm it is gone. On Android, remove it under *Settings →
Security → Encryption & credentials → User credentials*.

## What this does and does not claim

- It makes the dev server **reachable on your LAN**. It does not make it
  internet-facing, and it is not a TURN server: a phone on mobile data (not the
  same Wi-Fi) still cannot reach it.
- It is not end-to-end encryption. Media is DTLS-SRTP between each client and
  the SFU, which is encrypted **in transit**, not end to end.
- The certificate is a local dev CA. It is trusted only where you install
  `rootCA.pem`; nothing about it is valid on the public internet.