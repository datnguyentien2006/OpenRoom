# S1 — SFU spike: measurements and verdict

**Status:** complete. Pass criterion met, with the caveats listed in §6.
**Date:** 2026-11-17
**Code:** `spikes/s1-sfu/` (throwaway; ~1,000 lines of Rust, not product code)
**Environment:** WSL2 Ubuntu 24.04, rustc 1.100.0, release profile, host i7-13620H / 16 vCPU visible to WSL / 10 GB RAM

## 1. What the spike is

A minimal but real SFU on [`str0m`](https://crates.io/crates/str0m) 0.15 (a sans-IO
WebRTC implementation — no libwebrtc, no C++). It terminates real browser
sessions over real UDP, receives media on one peer connection and forwards the
same payloads to every other subscriber.

| Piece | File | Role |
|---|---|---|
| SFU | `src/sfu.rs` | Per-client `Rtc`, UDP demux, slot mapping, fan-out, counters |
| Server | `src/bin/sfu.rs` | axum HTTP (page, `/offer`, `/stats`, `/reports`), media loop |
| Synthetic peers | `src/peer.rs`, `src/bin/loadgen.rs` | N real str0m endpoints, real DTLS/SRTP, synthetic payloads |
| Browser client | `web/index.html` | `getUserMedia` publisher / receiver, posts its own `getStats()` back |

### Track model — a spike simplification, not a design

Every client offers the same ordered media set. A **slot** is
`(kind, ordinal-within-kind)`, so the publisher's `video0` maps to every
subscriber's `video0` with no renegotiation. That is what made the spike small
enough to finish in a day. It is *not* what Phase 1 should ship: a real product
needs explicit track ids, server-initiated offers for late subscribers, and a
per-receiver layer policy. Recorded here so it is not mistaken for architecture.

## 2. What was verified, and how

### 2.1 Real browsers (Windows Chrome 157.0.8103.52, headless, fake camera)

Page served over `http://localhost:8080` (a secure context, so `getUserMedia`
works without TLS), media over UDP to the WSL2 address `172.19.217.76:9000`.

| Claim | Measured |
|---|---|
| 1 publisher + 3 subscribers, all `ice: connected` | 4/4 connected |
| Video codec negotiated end-to-end | **H.264**, `profile-level-id=42001f`, `packetization-mode=1`; audio Opus |
| Publisher encoded | 496 frames / 968 KB |
| Subscriber 0 decoded | 419 frames / 784 KB, **0 packets lost** |
| Subscriber 1 decoded | 406 frames / 777 KB, **0 packets lost** |
| Subscriber 2 decoded | 418 frames / 774 KB, **0 packets lost** |
| RTT on the candidate pair | 0–1 ms |

Synthetic H.264 Annex-B payloads were used by the load generator; the browser
test above used Chrome's own camera-free encoder, i.e. real encoded video.

### 2.2 Codec preference (relevant to ADR-0009)

With str0m's default codec config, Chrome negotiated **VP8** even though the page
called `setCodecPreferences(H.264)`. The payload-type order in the *answer* is
what Chrome follows. Ordering the config (`clear_codecs` → `enable_h264` →
`enable_opus` → `enable_vp8` as fallback) switched the same page to H.264 with no
client change. Headless Chrome on this machine does have an H.264 encoder, so
H.264-only rooms are viable for the browser leg.

### 2.3 Load — 1 publisher → N subscribers, all in one process, loopback UDP

`--bitrate 1500000 --fps 30`, 30 s per point, publisher sends 30 video frames/s
(6,250 B each ≈ 6 RTP packets) + 30 audio packets/s (80 B). Receivers never
decode; nothing is transcoded.

| Point | Receivers | Source bitrate | Egress | Frames delivered (min/median/max) | Gaps | SFU CPU | SFU RSS (VmHWM) | UDP send drops |
|---|---|---|---|---|---|---|---|---|
| A | 100 | 1.5 Mbps | **151.8 Mbps** | 1800 / 1800 / 1800 | **0** | **0.21 cores** | **158 MB** | 0 |
| B | 100 | 2.5 Mbps | **251.7 Mbps** | 1800 / 1800 / 1800 | **0** | **0.27 cores** | **248 MB** | 0 |

Notes on the numbers:

- "Frames delivered 1800/1800/1800" means every receiver got exactly the same
  count over 30 s (60 frames/s × 30 s). Zero jitter in delivery *count*, and
  `gaps = 0` means no receiver ever saw a sequence discontinuity, i.e. **no
  packet loss at all** across 638,318 (A) and 993,475 (B) outgoing datagrams.
- Signalling for all 101 peers: 0.25 s. Full ICE+DTLS connect for 101 peers:
  0.85 s. First received frame: ~42 ms after the run started.
- SFU CPU is the difference in `/proc/<pid>/stat` over the 30 s window (100 Hz
  ticks). Load generator CPU was 5.4 s and 6.7 s respectively — i.e. the 100
  synthetic endpoints together cost ~0.2 cores, so they are not starving the SFU.
- UDP send buffer was raised to 4 MB (`SO_SNDBUF` read back as 8 MB after kernel
  doubling, `SO_RCVBUF` 2 MB). Without that the measurement would be about the
  kernel's 200 KB default, not about the SFU.
- Egress scales ~linearly with bitrate; RSS does not stay flat, because str0m
  sizes per-stream send buffers from the stream bitrate (158 MB → 248 MB for
  1.67× the bytes). Budget ~2–3 MB of SFU RSS per session at these rates.

**Verdict on the user's 100-participant budget (single publisher):** 100 × 1.5 Mbps
is met with ~4 % of one core on loopback and zero loss. See §6 for why that is not
the whole budget question.

### 2.4 WSL2 networking: NAT (default) vs `networkingMode=mirrored`

Requested explicitly, so both were measured.

| | NAT (default) | `networkingMode=mirrored` |
|---|---|---|
| WSL2 address | `172.19.217.76` on `eth0` | host's own IP (`192.168.100.189` on `eth3`) |
| Page over `http://localhost:8080` | works | works |
| WSL service via the host's LAN IP from the host | n/a | **fails** (`192.168.100.189:8080` refused) |
| WebRTC from Windows Chrome to WSL2 SFU | **connects in <1 s, stable, 0 loss** | **ICE stuck in `checking`; 0 frames encoded; session dropped by 21 s** |
| Port bind immediately after `wsl --shutdown` | fine | one transient `EADDRINUSE` on 8080 |
| Config | left as found | **reverted byte-for-byte** (`.wslconfig.bak-nat`) |

Mirrored-mode timeline (3 s sampling, 7 samples): `clients` goes 0→1→2, `pub_ice`
stays `checking` throughout, publisher `framesEncoded` stays 0, then
`disconnected` at t=18 s and both clients reaped by t=21 s. NAT under the same
sampler: `connected` from t=3 s, 60 frames/s forwarded, 0 loss, 1210 frames in 18 s.

The most likely cause is inbound filtering on the mirrored stack (mirrored mode
routes inbound through the Hyper-V firewall) — that is a hypothesis, not a
measurement. Testing it would mean adding a `New-NetFirewallHyperVRule`, which is
a system change and was not made.

**Decision:** development stays on NAT. Page over `localhost` (secure context),
media over the WSL2 IP. A second LAN device (the phone) therefore still cannot
reach the SFU; that needs either mirrored mode fixed or a port proxy, and neither
was done.

## 3. Bugs found by running it (not by reading it)

1. **Killing clients on the first ICE `Disconnected`** — with ICE-lite the agent
   prunes the candidate pair until the peer's first binding request arrives, so
   `New → Checking → Disconnected → Checking → Connected` is the normal sequence.
   My code treated `Disconnected` as terminal and dropped every client ~1 ms after
   signalling, i.e. the SFU accepted offers and immediately forgot them. Fixed
   with a grace period (15 s before first connect, 30 s after).
2. **`MediaAdded` never fires for locally added media** — the load generator
   offered its own m-lines, waited for events that could never come, and so had no
   slot to write into: 101 connected peers, zero frames. Fixed by recording mids at
   offer time.
3. **Wrong slot ordinal** — audio was being assigned ordinal 1 instead of 0 by
   using the m-line index instead of the per-kind counter. Would have silently
   broken audio as soon as the second video track (screen share) existed.
4. **VP8 instead of H.264** despite client preference — see §2.2.

## 4. Honesty lists

### (a) DONE AND VERIFIED

- SFU terminates real browser WebRTC sessions (ICE + DTLS + SRTP) with H.264 and Opus.
- Forwarding is payload-level (no transcode): 1 publisher → 100 subscribers,
  151.8 Mbps, zero loss, 0.21 cores, 158 MB RSS, 0 send drops.
- 251.7 Mbps variant: zero loss, 0.27 cores, 248 MB RSS.
- 4 real browsers simultaneously (1 pub + 3 subs), each decoded video with zero loss.
- Late-join keyframe request: the SFU sends FIR to the publisher when a subscriber
  appears (implemented; observed as `frames_in` resuming on join).
- Purge of dead clients, per-client counters, `/stats` and `/reports` endpoints.
- Mirrored-vs-NAT comparison, with the mirrored config reverted exactly.

### (b) IMPLEMENTED BUT UNVERIFIED

- **Multiple publishers / multiple tracks per kind.** The slot model supports the
  second video slot by construction, but nothing exercised it: `owners` is
  first-writer-wins per slot and two publishers on one slot would interleave
  SSRCs. Not tested, so not claimed.
- **Keyframe-request forwarding from a subscriber to the publisher's rid** —
  only the initial FIR is exercised; rid-scoped PLI for simulcast is not.
- **Simulcast.** str0m supports it and the code carries `rid` through, but the
  spike publishes one layer. No layer selection.
- **Congestion control / BWE.** TWCC feedback is negotiated (Chrome sends it), but
  no BWE and no per-receiver layer policy: the SFU forwards whatever arrives.
  An over-subscribed receiver cannot be throttled yet.
- **Browser reconnect after ICE failure.** The grace logic disconnects; there is
  no re-signalling path.
- **Playwright.** The browser gate uses headless Chrome launched directly plus the
  page's own `getStats()` POSTed to the server, not Playwright. Equivalent
  evidence; the Playwright harness still does not exist.

### (c) NOT DONE / BLOCKED

- **The real 100×25 budget.** 25 subscriptions per participant means 2,500
  receiver-streams, not 100. At the measured per-stream cost (~1.5 Mbps × 2,500 =
  ~3.75 Gbps, ~2.5 MB RSS × 2,500) this laptop cannot host it and the measurement
  says nothing about it. It needs the track model, the layer policy and probably a
  different machine.
- **Real network paths.** Every number above is loopback: no NIC, no Wi-Fi, no
  MTU/checksum/fragmentation cost, no real jitter. A LAN or WAN egress test is
  Phase 2 work, and the egress figure will fall.
- **TURN / NAT traversal.** No TURN server, no relay candidates: only host
  candidates on the local network. Nothing behind NAT was tested.
- **TLS on signalling.** Plain HTTP (`localhost` only), no mkcert CA yet.
- **Second LAN device / phone.** Not tested. NAT mode cannot reach it (see §2.4).
- **Production crypto provider.** Built with `rust-crypto` (the provider str0m's
  own test suite uses) because `cmake` is absent for `aws-lc-sys`. A production
  build should compare `aws-lc-rs`/`openssl`; CPU figures may move.
- **Windows-native SFU.** This is a Linux binary in WSL2. Nothing here says the
  SFU runs as a Windows process (Smart App Control still blocks our binaries).

## 5. Reproducing it

```bash
# in WSL2, from /mnt/c/<checkout>/spikes/s1-sfu
export CARGO_TARGET_DIR=$HOME/s1-target
cargo build --release

# 1 publisher -> N subscribers over loopback
bash run-test.sh 100 30 ~/s1-runs/load100.json
bash run-test.sh 100 30 ~/s1-runs/load100b.json --bitrate 2500000

# real browsers (Windows side), SFU must be started first
pwsh -File start-sfu.ps1 -Advertise <wsl-ip>
pwsh -File browser-test.ps1 -Seconds 15 -Subscribers 3
pwsh -File sample.ps1 -Samples 7 -Every 3      # mirrored-vs-NAT timeline
```

## 6. What a PASS here does and does not mean

It means: a sans-IO Rust WebRTC stack can terminate real browsers, forward
H.264 + Opus payloads, and do 250 Mbps of fan-out on this laptop with zero loss
and well under a core. The media-plane risk that S1 was meant to retire — "does
str0m actually work as an SFU with a browser" — is retired.

It does not mean: the meeting product's egress budget is solved. That needs the
real track model, per-receiver layer selection, congestion control, TURN, and a
multi-stream workload. Those are Phase 2, and none of the numbers above may be
extrapolated to them without measuring.