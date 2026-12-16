# S5 — Simulcast and per-receiver layer policy: measurements and verdict

**Status:** complete, with one requirement **not met on this machine** (§3) and one
whole surface **untested** (§5c: no browser in this spike).
**Date:** 2026-11-17
**Code:** `spikes/s5-simulcast/` (throwaway; ~2,400 lines of Rust, not product code)
**Environment:** WSL2 Ubuntu 24.04, rustc 1.100.0, release profile, i7-13620H /
16 vCPU / 10 GB RAM. All traffic on loopback.

## 1. What the spike is

S1 answered "does str0m work as an SFU with a browser". S5 answers the next two
questions, which are what the 100 × 25 budget actually depends on:

1. **Layer policy.** Can the SFU pick, per receiver *per stream*, one of two
   simulcast layers, and keep the receiver's egress inside a fixed downlink
   budget — without breaking the stream?
2. **Cost of that fan-out.** What does one forwarded datagram cost, and therefore
   how many cores does a 100-subscriber, 25-stream-per-subscriber room need?

| Piece | File | Role |
|---|---|---|
| SFU | `src/sfu.rs` | Per-client `Rtc`, UDP demux, per-route layer state, budget policy, counters |
| Synthetic peers | `src/endpoint.rs` | Real str0m endpoints: publishers send 2 rids + Opus, subscribers receive and account |
| Server / driver | `src/bin/sfu.rs`, `src/bin/loadgen.rs` | HTTP stats, media loop, N publisher threads + N subscriber threads |
| Analysis | `show.py`, `dig*.py`, `table.py` | Everything below is computed from the raw JSON, not from logs |

Each publisher sends **two simulcast rids** on one video m-line —
`q` = 250 kbps at 30 fps, `h` = 700 kbps at 30 fps (~2.5 and ~2.9 RTP packets per
frame) — plus Opus at 32 kbps / 50 pps. Each subscriber subscribes to all
publishers, so 25 × 25 × 25 means 625 **video** receiver-streams *and* 625 audio
receiver-streams. Receivers never decode; they account frames, bytes and RTP
sequence gaps per stream.

Track model is still the S1 simplification (fixed slots, no renegotiation): this
spike measures the media plane, not the room protocol.

## 2. What was verified

All numbers from `$HOME/s5-runs/*.json`; `table.py` reproduces this table.

| # | Run | Topology | Budget /sub | Cap | Egress | per sub | Cores | High / total | Switch / PLI | Seq gaps | Frames/sub | Ingress got |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 | `crypto-rust-crypto` | 25×25×25 | 2,500* | – | 186.8 Mbps | 7.47 | 0.35 | 0 / 625 | 0 / 0 | 0 | 96.5 % | 99.4 % |
| 2 | `crypto-openssl` | 25×25×25 | 2,500* | – | 188.1 Mbps | 7.53 | 0.35 | 0 / 625 | 0 / 0 | 0 | 98.3 % | 99.1 % |
| 3 | `pol-stable2` | 25×25×25 | 9,000 | – | 225.3 Mbps | **9.01** | 0.38 | 96 / 625 | 96 / 0 | 0 | 96.0 % | 98.2 % |
| 4 | `pol-b20` | 25×25×25 | 20,000 | – | 249.0 Mbps | **9.96** | 0.40 | 144 / 625 | 144 / 0 | 0 | 95.9 % | 98.9 % |
| 5 | `pol1` | 25×25×25 | 9,000, 5 s rank | – | 223.8 Mbps | 8.95 | 0.38 | 100 / 625 | **604 / 172** | **0** | 96.5 % | 99.3 % |
| 6 | `pol-cap74` | 25×25×25 | 9,000 | 7,400 | 216.5 Mbps | 8.66 | 0.38 | 100 / 625 | 652 / 164 | 84 | 97.0 % | 99.1 % |
| 7 | `g100` | 25×100×25 | 2,500* | – | 483.0 Mbps | – | 1.00 | 0 / 2500 | 0 / 0 | 153 | 62.8 % | 68.6 % |
| 8 | `full3` | 100×100×25 | 2,500* | – | 433.3 Mbps | – | 1.01 | 0 / 2500 | 0 / 0 | 0 | 56.3 % | 56.0 % |
| 9 | `drops100` | 100×100×25 | none (`top_h` 6) | – | 418.0 Mbps | – | 0.98 | 600 / 2500 | 2428 / 396 | 94 | 41.6 % | 46.8 % |

*Below the mandatory floor (25 video q layers + 25 audio = 7,050 kbps), so the
policy can only deliver the floor — see §2.5. "Ingress got" is SFU-received
publisher video frames ÷ publisher-sent video frames, measured on both sides.
Runs 1 and 2 are the same source and the same load; the only difference is the
crypto provider (§3.1).

### 2.1 The budget decides the layer mix, exactly

Nominal rates: floor = 25 × (250 + 32) = **7,050 kbps**, each promotion adds
**450 kbps** (700 − 250). The policy promotes `(budget − floor) / 450` streams per
subscriber, capped by `top_h` (6 — a human cannot watch more than a handful, and
it keeps the gallery honest).

| Budget /sub | Promotions per sub | High streams (SFU view) | High streams (receiver view) | Egress /sub |
|---|---|---|---|---|
| 2,500 (clamped) | 0 | 0 / 625 | 0 / 625 | 7.5 Mbps |
| 9,000 | 4 | 96 / 625 | 96 / 529 | 9.01 Mbps |
| 20,000 | 6 (`top_h`) | 144 / 625 | 144 / 481 | 9.96 Mbps |

The receiver-side classification is computed independently, from bytes per
stream over the window (split at 0.45 Mbps), and it matches the SFU's own view
exactly in both promotion runs. That is the check that the *forwarded* layer is
the *selected* layer, not a per-stream byte-count coincidence.

Promotions are 24 subs × N, not 25 × N, because the tick fires when the first
media arrives and one subscriber had no routes yet at that moment. The arithmetic
is otherwise exact.

### 2.2 Egress follows the budget, not the publisher

Per-subscriber egress is the number that matters for capacity planning, because
it is the one the product controls: **7.5 → 9.01 → 9.96 Mbps** for three budget
settings at constant publisher bitrate. A meeting's egress is
`subscribers × budget`, not `subscribers × publisher bitrate` — that is the
difference between a plan that scales and one that does not.

### 2.3 Layer switching does not break the stream

Worst case is forced, not assumed: `rank_period=5 s` reshuffles the ranking every
tick, so assignments churn instead of following speaker history.

- 604 switches and 172 rid-scoped PLI requests in 20 s (run 5; all 172 arrived at
  the publishers),
- **0 RTP sequence gaps** at the receivers, 0 dead streams, 96.5 % of expected
  frames delivered,
- 1,139 frames skipped while waiting for a keyframe on the new rid.

So a switch costs a stall of a few frames on that stream, not a broken decoder.
The stall is the reason switches must be *rare*: with a 5 s worst-case reshuffle
the cost is ~1.1 k frames; in a real product ranking is driven by who is
speaking, which changes tens of times per meeting, not 12 times a minute.

### 2.4 Shortfall → revocation (the half that matters)

Loopback has no congestion, so the link is shortened artificially: a per-subscriber
token bucket at 7,400 kbps while the budget asks for 8,850 (4 promotions).
Expected behaviour: probe high → overload → the estimator sees the shortfall →
revoke → clean → probe again.

Measured (run 6, 30 s): **48 promote/demote transitions**, 11,400 packets dropped
by the bucket, and *delivered* egress of **7.2 Mbps per subscriber against the
7.4 Mbps cap** — the link was respected. The 84 sequence gaps, across 625 streams
over 30 s, happen during the probing windows; no stream died and none stayed
broken.

The estimator is used strictly as a **revocation signal**: str0m's estimate is a
delivery-rate estimate and, with no RTX/padding to probe with, it cannot report
headroom above what we are already sending. So the *grant* comes from the
configured budget and only the *revoke* comes from measurement. That is a
deliberate, documented limitation, not a BWE implementation (§5b).

### 2.5 Below the floor, the knob is honest

With a 2,500 kbps budget against a 7,050 kbps floor, the policy delivers the floor
and reports `subs_over_budget = 25` (and `= 100` at 100 subscribers) instead of
silently overrunning or dropping audio. Audio and the base layer are mandatory:
there is no state in which the budget wins and the call loses its sound.

## 3. The cost of fan-out, and the limit this laptop hits

### 3.1 Per-datagram cost

| Run | Payload mix | kpps out | Cores | µs per forwarded datagram | of which `send_to` |
|---|---|---|---|---|
| 1 | all low, rust-crypto | 49.6 | 0.35 | 7.06 | 24 % (1.45 µs) |
| 2 | all low, openssl | 49.7 | 0.35 | 7.04 | 24 % (1.46 µs) |
| 4 | 6 high/sub | 57.3 | 0.40 | 7.0 | 24 % (1.40 µs) |
| 7 | all low, 100 subs | 135.0 | 1.00 | 7.4 | 23 % (1.57 µs) |
| 8 | all low, 100 subs | 113.6 | 1.01 | 8.9 | - |

About **7 µs of CPU per forwarded RTP datagram**, of which the UDP send syscall is
~1.5 µs and the rest is str0m's payloading plus SRTP encrypt per receiver. The
figure rises at saturation because the same thread also absorbs the ingress
backlog.

**The crypto provider is not the bottleneck.** str0m's `rust-crypto` (pure-Rust
AES, no AES-NI) and the system libcrypto (AES-NI) were built from the same source
and run back to back on the same load (`crypto-ab.sh`), and they are
indistinguishable: **0.35 cores / 49.6 kpps / 186.8 Mbps** versus **0.35 cores /
49.7 kpps / 188.1 Mbps**. At these payload sizes (~550-600 B) the syscall and the
stack bookkeeping dominate, so AES-NI has nothing to win. That closes the caveat
S1 left open.

### 3.2 One media thread, and it is the whole story

The SFU is single-threaded by construction. At 2,500 receiver-streams it pegs at
**1.00 core**, 18–21 ms per poll sweep, 23–24 % of that inside `send_to`, and the
remaining sweeps spend 90 % of wall time inside the media thread.

Consequence, measured rather than inferred: the read loop starves, ingress backs
up, and **the kernel discards 151,605 datagrams at the SFU's socket** — 49 % of
the 308,129 the publishers put on the wire (run 9, from `/proc/net/udp` per-socket
counters, not process counters; `socket-drops.sh` reproduces it). The receive
queue was found full (4.8 MB) at the end of that run.

That is why runs 7–9 deliver 42–63 % of expected frames: the deficit is
**head-of-line blocking in one thread**, and it is visible on both sides of the
wire — in run 8 the publishers sent 119,382 video frames and the SFU received
67,399 (56.5 %), with 63,893 sequence gaps recorded on the ingress side.

### 3.3 What the 100 × 25 target needs

Full delivery of 100 subscribers × 25 streams at the configured rates is
25 × 30 fps × ~2.5 packets of video plus 25 × 50 pps of audio **per subscriber**,
i.e. ~310 kpps aggregate.

- Measured ceiling per thread: **110–135 kpps** (430–620 Mbps at these sizes).
- Therefore ~**2.2–2.8 cores**, i.e. 3 shards with headroom.

That is an extrapolation from a measured per-packet cost, and it is labelled as
one — but it is the same extrapolation S1 refused to make, and now it has a
measured gradient behind it.

## 4. Bugs found by running it (not by reading it)

1. **One access unit per `Input::Timeout`.** str0m payloads at most one queued
   access unit per media per timeout, and reports a timeout that has already
   passed when it still has work. I advanced the clock once per sweep, so a
   50 pps audio m-line fed from a 30 fps loop backed up to str0m's 100-AU cap and
   started refusing writes: a 25 s run showed **147,989 failed audio writes** and
   audio delivered at 81 % of what the publishers sent, while the audio path was
   *supposed* to be the easy one. After the fix: 780,000 successful audio writes
   (25 subs × 25 streams × 50 pps × 25 s) and 0 errors. Every egress number here
   was measured after that fix; the pre-fix ones would have been measuring a
   backlog, not a network.

2. **The policy's first tick was consumed before anyone had subscribed.** With a
   long `rank_period` a run that should have promoted 96 streams promoted zero
   and reported `high 0/625` — a silent no-op that looks like a policy bug. The
   tick now waits until at least one subscriber has routes.

3. **The artificial cap leaked 2.2×.** The token bucket's burst ceiling was 50 ms
   while the loop polls every ~22 ms, so the *burst*, not the rate, bound the send
   — a "4 Mbps cap" passed 7.8 Mbps. With a 250 ms ceiling the cap binds (7.2 Mbps
   delivered against 7.4 Mbps nominal). Test instruments need the same scepticism
   as the code under test.

4. **A switch stops forwarding until a keyframe arrives** (`waiting_kf`). Correct
   for the decoder, expensive if switches are frequent: 59,871 skipped frames in
   15 s at 100 subscribers under worst-case reshuffle (run 9: 2,428 switches), and
   first-frame latency rose from ~70 ms to ~420 ms in run 3 because every promoted
   route waited. The fix is policy, not code: request the keyframe *before*
   committing the switch, and rank by activity.

### Known rough edges, recorded rather than fixed

- With the budget **below the floor**, the revocation machinery still fires
  (24 subscribers in both crypto runs, at a budget that promotes nothing). It
  cannot do anything — every stream is already low — but it logs a transition,
  so that log line is not evidence of anything. It should be suppressed when the
  promotion count is zero.
- The fan-out loop offers every (frame, route) pair and discards the wrong layer:
  838,825 cheap skips in 20 s at 100 subscribers. Not the bottleneck, but the
  route table should be indexed by `(publisher, layer)`.
- `top_h` caps promotions at 6 regardless of budget. Deliberate, but it means
  "give this subscriber more bandwidth" has no effect past 6 high streams.

## 5. Honesty lists

### (a) DONE AND VERIFIED

- Per-receiver-per-stream layer selection with two real simulcast rids, driven by
  a per-subscriber egress budget; the promoted count matches the arithmetic exactly
  and is confirmed independently at the receivers.
- Layer switching under worst-case churn: 604 switches / 172 PLIs / **0 sequence
  gaps** / 0 dead streams.
- Revocation on a measured shortfall: 48 transitions, delivered rate held at the
  artificial cap, no permanent damage.
- Budget below the mandatory floor reported as over-budget instead of silently
  overrunning.
- Cost: ~7 µs CPU per forwarded datagram; ~430–620 Mbps per media thread; the
  crypto provider is not a factor (no measurable difference: §3.1).
- The single-thread ceiling and its consequence (kernel drops at the SFU socket,
  151,605 datagrams) measured from `/proc/net/udp`, not guessed.

### (b) IMPLEMENTED BUT UNVERIFIED

- **No browser anywhere in S5.** S1 proved the browser path; S5 proved the policy
  path. Neither proves the combination: that Chrome (a) publishes a real simulcast
  rid pair, (b) answers a **rid-scoped PLI** with a keyframe on that rid, and
  (c) produces a decodable picture after the SFU switches its rids mid-stream.
  The synthetic publisher answers PLIs and the SFU requests the right rid; a real
  encoder is a different animal. **This is the first thing to test next.**
- **BWE.** str0m's estimate is read as a revocation signal only. There is no
  probing, no RTX, no delay-based headroom estimate, so the *budget* is
  configuration, not measurement. A product must derive it from the receiver's
  own estimate or from a server-side send-rate controller.
- **Audio under switching.** Audio is mandatory and never switched; it shares the
  budget only as a fixed 32 kbps term. Untested: what happens when audio alone
  exceeds a subscriber's link.
- **Reconnect / renegotiation.** None. Late joiners are not offered mid-meeting
  (§1 track model).
- **Speakers ranking.** `rank_key` is a deterministic hash per epoch — a
  worst-case shuffle, not audio-activity ranking.

### (c) NOT DONE / BLOCKED

- **The 100 × 25 budget on real hardware.** It needs ~2.5 cores of media thread
  and a sharded design (§3.3, ADR-0010). This laptop runs one thread and saturates
  it at 110–135 kpps; nothing here says a sharded build hits the budget, only what
  the per-packet cost implies.
- **Real network paths.** Everything is loopback: no NIC, no Wi-Fi, no MTU or
  checksum cost, no jitter. Egress will fall and the loss pattern will change.
- **TURN / NAT traversal.** Host candidates only. The phone still cannot reach the
  SFU (S1 §2.4).
- **TLS on signalling**, **Windows-native execution** (Smart App Control, ADR-0001),
  **recording** — all still out of scope as decided.

## 6. Reproducing it

```bash
# in WSL2, from /mnt/c/<checkout>/spikes/s5-simulcast
bash build.sh openssl                       # $HOME/s5-target-openssl
bash build.sh rust-crypto                   # $HOME/s5-target-rust-crypto
bash crypto-ab.sh                           # both providers, one load (runs 1 and 2)

# budget → layer mix (each ~25 s), openssl build
for b in 2500 9000 20000; do bash budget-curve.sh $b ~/s5-runs/b$b.json; done

# worst-case churn: reshuffle every 5 s
TARGET=$HOME/s5-target-openssl \
  SFU_ARGS="--budget-kbps 9000 --rank-period 5" \
  LG_ARGS="--pubs 25 --subs 25 --streams 25 --seconds 30" \
  bash run-test.sh ~/s5-runs/churn.json

# revocation: budget 9 Mbps, link capped at 7.4 Mbps
TARGET=$HOME/s5-target-openssl \
  SFU_ARGS="--budget-kbps 9000 --cap-kbps 7400 --demote-hold-ms 3000 --recover-hold-ms 6000" \
  LG_ARGS="--pubs 25 --subs 25 --streams 25 --seconds 30" \
  bash run-test.sh ~/s5-runs/cap.json

# the scale point, and the socket-drop forensics
LG_ARGS="--pubs 100 --subs 100 --streams 25 --seconds 20" \
  bash run-test.sh ~/s5-runs/scale.json
LG_ARGS="--pubs 100 --subs 100 --streams 25 --seconds 15" \
  bash socket-drops.sh ~/s5-runs/drops.json

python3 table.py ~/s5-runs/*.json            # every number in §2 and §3
python3 dig7.py ~/s5-runs/scale.json         # publisher-side vs SFU-side ingress
```

## 7. What a PASS here does and does not mean

It means: per-receiver layer policy works and is safe to switch under worst-case
churn; egress is a function of the budget the product sets, not of what
publishers happen to send; and one forwarded datagram costs ~7 µs, which is the
number that decides how many cores a room needs.

It does not mean: that a browser survives the switch (§5b), that the 100 × 25
budget is met (§3.3 — it needs sharding), or that any of this holds off loopback
(§5c).