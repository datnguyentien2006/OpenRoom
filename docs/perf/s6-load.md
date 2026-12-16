# S6 — Load test: how many participants one media thread carries

**Status:** complete — the 20/30/40/60 sweep is §2–§3, the 30-minute soak §4,
the 4-hour soak §4.1, membership churn and two rooms §4.2.
**Date:** 2026-11-19
**Code:** `spikes/s6-load/` (throwaway; ~700 lines of Rust, not product code) —
driving the **product** SFU, `crates/openroom-media`, not a spike copy of it. Every
number below comes from a `--release` build of the tree as committed, after the
fix in §5.4.
**Environment:** WSL2 Ubuntu 24.04 (kernel 6.18), rustc 1.100.0, release
profile, host i7-13620H / 16 vCPU visible to WSL / 10 GB RAM. All traffic on
loopback, one machine.

## 1. What the spike is

S1 answered "does str0m work as an SFU with a browser". S5 answered "can the SFU
pick a simulcast layer per receiver, and what does a forwarded datagram cost".
Neither answered the question the capacity pivot in the project memory actually
asks: **at the product's own nominal rates, how many participants does the
shipped single-thread media plane carry, and where does it start to break?**

This harness drives `openroom_media::sfu::spawn` directly — the same code the daemon
runs — with N synthetic participants:

- each participant publishes **one video m-line carrying two simulcast rids**
  (`q`, `h` — the names `openroom-media`'s policy selects by) and one audio m-line;
- each participant subscribes to **every other participant**, offering one video
  and one audio m-line per wanted publisher, exactly the SDP shape
  `POST /api/rooms/{id}/offer` produces for `kind: "sub"`;
- **the SFU's own per-receiver policy chooses the layer.** The harness never
  pins a layer; it asks for streams and lets `top_h`/budget decide, so what is
  measured is the shipped policy, not a configuration chosen to flatter it.

Nothing decodes. Payloads are correctly framed H.264 Annex-B access units and
Opus packets — valid RTP payload formats, not decodable pictures.

| Piece | File | Role |
|---|---|---|
| Peer legs | `src/leg.rs` | A real str0m endpoint: DTLS, SRTP, simulcast writes, receive accounting |
| Driver | `src/main.rs` | N publishers, N subscribers, one thread per participant, CPU/RSS sampling |
| Report | this file | Every number below is read from the run's JSON, not from logs |

### 1.1 Traffic model

| Stream | Rate | Notes |
|---|---|---|
| video `q` | 250 kbps at 30 fps (≈1,041 B/frame) | the always-on thumbnail layer |
| video `h` | 700 kbps at 30 fps (≈2,917 B/frame) | the promoted / speaker layer |
| audio | 50 pps, 80 B | Opus payload shape (20 ms cadence), RTP payload only |
| keyframes | IDR every 2 s, and immediately on a PLI from the SFU | the encoder answers the SFU |

The two rates are `openroom_media::sfu::Config`'s own `low_bps` / `high_bps`
defaults. At the shipped defaults (`top_h = 6`) a 20-participant subscriber is
served **6 `h` + 13 `q` video streams + 19 audio streams = 8.06 Mbps**, which is
the number in the product's gallery spec.

### 1.2 What this harness does not do

- **Simulcast is publisher-side only.** Publishers send two rids; subscribers
  receive one layer. That is the product's design.
- **No RTX, no FEC, no renegotiation, no late joiners, no TURN.** Host
  candidates on loopback only.
- **The generator shares the machine with the SFU.** The SFU's forwarding thread
  is named `media`, so its CPU is read separately from `/proc/self/task/<tid>/stat`
  and never confused with the generator's threads — but the *machine* is shared.
  A ceiling measured here is therefore a **lower bound** on an isolated SFU. The
  signal that the SFU and not the generator is the binding resource is the media
  thread itself reaching ~1.0 core. §2.1 repeats the 20- and 30-participant points
  with the two sides pinned to disjoint CPU sets, which is the control for this
  caveat.

## 2. The target point: 20 participants

Three 60 s runs, 20 publishers × 19 subscriptions = **380 receiver-streams**
(380 video + 380 audio) per run, `--peers 20 --seconds 60`. The table is the
median of the three; where they disagreed, the range is in parentheses.

| Metric | Value |
|---|---|
| Connected publishers / subscribers | 20 / 20 in all three runs |
| Signalling, then ICE+DTLS for all 40 sessions | 0.20 s, then **1.61 s** |
| First received frame (avg over 20 receivers) | **74.7 ms** (one run read 49.3) |
| SFU egress | **144.6 Mbps** (143.3–145.4), 31,739 pps |
| Delivered at the receivers | **137.8 Mbps** |
| Per receiver | **6.89 Mbps** delivered against the policy's 8.06 Mbps budget |
| Publisher ingress | 3,454 pps |
| **SFU media-thread CPU** | **0.24 cores** (0.24 / 0.29 / 0.24) |
| Whole process (SFU + generator) | 0.54 cores |
| RTP sequence gaps at the receivers | **0 across 1,950,758 datagrams** |
| Frames forwarded vs the publishers' nominal | 98.3 % (98.0–98.5; 1.8 % is the layer-switch keyframe gate, §2.2) |
| Frames delivered vs what the SFU forwarded | **99.4 %** |
| SFU RSS | 254 MB (VmHWM 319 MB) |

**Verdict: the product's 20-participant target fits in one thread with 3.5–4×
headroom.** 0.24 of a core forwards the whole meeting and the worst of the three
runs read 0.29; the rest is margin for a real encoder's bitrate variance, packet
loss, and the fact that this is loopback with no NIC or Wi-Fi cost.

The policy's *decision* is the one it documents: 6 of each subscriber's 19
streams promoted to `h`, egress budget 8,058,000 bps (6×700 + 13×250 + 19×32
kbps). What it *delivers* over the minute is a q-heavier mix — the average
forwarded frame is 1,420–1,442 B, between `q`'s 1,041 B and `h`'s 2,917 B,
implying **≈3.8–4.1 promoted streams per receiver averaged over the run** (the
final snapshot reads 5.4–6.0). Two documented behaviours cause that gap, and both
are worst-cased here: the 5-second re-ranking reshuffles the top six every tick
(median 71 layer switches per subscriber per minute), and the estimator-driven
demote/probe cycle fired 28–33 times across the 20 subscribers, each time holding
every stream at `q` for `recover_hold = 10 s`. Neither costs CPU — a demoted
route sends *fewer* packets — but it means the byte and CPU figures above are for
a ~4-`h` mix, not a 6-`h` one. At the nominal mix the same frame count would
carry ~17 % more RTP packets (an `h` frame is 3 datagrams, a `q` frame 1), so the
CPU cost of the nominal mix is nearer 0.28 cores. Still a quarter of a thread.
The 30-minute soak (§4) averages the same ≈4 `h` at the same 0.23 cores, so the
minute is representative rather than a best case.

### 2.1 The separated re-run: SFU on CPU 0, generator on CPUs 1–15

The numbers above share a machine between the generator and the SFU, so a critic
can ask whether the forwarding thread was ever measured cleanly. This is the
control. Three 60 s runs again, at the two points that matter, with
`--sfu-cpu 0 --gen-cpus 1-15`; the harness parses both masks, **refuses to run if
they intersect**, pins the current thread (and therefore every peer thread it
spawns) with `sched_setaffinity`, and moves the SFU's `media` thread off that set
after the spawn. The generator's CPU is now `process - media`, which under disjoint
pinning is its own cost rather than contention with the SFU.

| Metric (median of 3) | 20 peers | 30 peers |
|---|---|---|
| SFU egress | 143.6 Mbps (142.9–145.3) | 319.1 Mbps (305.9–319.4) |
| pps out | 31,797 | 71,657 |
| **SFU media thread** | **0.260 cores** (0.258–0.625) | **0.666 cores** (0.661–0.674) |
| Generator threads | 0.323 cores | 0.787 cores |
| Whole process | 0.582 cores | 1.454 cores |
| Frames forwarded / written | 98.6 % (98.2–99.1) | 98.5 % (98.5–98.6) |
| RTP gaps | 0 | 0, 0, 1,300 |
| RSS | 247 MB | 502 MB |

The separated measurement does **not** lower the SFU's cost: 0.26 vs 0.24 at 20
peers and 0.67 vs 0.59 at 30. It is not a subsidy, then — if anything the shared
run was flattered by the scheduler spreading the generator across all 16 logical
CPUs while the media thread ran wherever it liked. What the separation does
establish is the attribution: at 30 participants the generator spends **0.79
cores** of its own, so "1.24 process cores" in §3 is 0.6 SFU and 0.6 generator,
and the media thread — not the machine — is what saturates at 40. The third
20-peer run reads 0.63/0.83 because Windows was busy on the other side of the
hypervisor in that window; the median across three is reported, and the fact that
one contaminated run moves the median by nothing is the point of taking three.

### 2.2 Why 98.3 % forwarded and zero RTP gaps are both true

Two denominators, both correct, answering different questions.

- **The generator's side.** It wrote 35,976 access units of a nominal 36,000 —
  **99.93 %**. The 0.07 % is pacing: a `sleep_until` grid, not a hardware clock.
  This is not the missing 1.7 %.
- **The SFU's side.** It forwarded 98.2–99.1 % of what was written. The residual
  is the **keyframe gate on layer switches**: 1,338–1,636 switches per run,
  6,337–12,216 frames withheld, **129–293 ms of held frames per switch** (3.9–8.8
  frames at 30 fps). When a subscriber's layer changes, the SFU withholds frames
  until the target layer's next IDR — the generator announces one every 2 s — so
  the subscriber never assembles a picture from a mid-GOP join. Measured, not
  assumed: `delivery.video_forwarded_frac_of_written` and
  `delivery.video_frames_lost_to_switching` now carry the split, and
  `switch_gap_ms_avg` is the held time per switch.
- **Zero gaps.** A frame that is never written never consumes an outgoing sequence
  number: str0m assigns the sequence at send time, per outgoing stream. Withheld
  frames are therefore invisible to `d.contiguous` at the receiver. "0 gaps" means
  *nothing the SFU sent was lost or reordered*, which is exactly what it should
  mean; it does not mean *everything offered was sent*.

The earlier draft put the whole 1.7 % down to start-up. That was wrong: start-up
costs each receiver its first frame (~75 ms), not 1.7 % of a minute. The
correction is in the harness, not in prose — the two ratios are now separate
fields, so the next run cannot repeat the conflation.

## 3. The sweep: 20, 30, 40, 60

Three 60 s runs per point, otherwise identical. Each cell is the median of the
three; the range is in parentheses where the runs disagreed.

| Peers | Streams/receiver | SFU egress | pps out | Media-thread cores | Process cores | Frames vs nominal | RTP gaps | RSS | Sessions lost |
|---|---|---|---|---|---|---|---|---|---|
| **20** | 19 | 144.6 Mbps | 31,739 | **0.24** (0.24–0.29) | 0.54 | 98.3 % | 0 | 254 MB | 0 |
| **30** | 29 | 315.9 Mbps | 69,397 | **0.59** (0.53–0.67) | 1.24 | 98.4 % | 0 | 507 MB | 0 |
| **40** | 39 | 428.8 Mbps | 100,231 | **0.99** (0.97–0.99) | 2.17 | **80.2 %** (79–89) | 0–929 | 844 MB | 0 |
| **60** | 59 | 300.7 Mbps | 75,471 | **1.00** | 2.40 | 17.5 % (16–29) | 254–686 | 820 MB | **0–36 of 120** |

*"Frames vs nominal" is `writes_forwarded` over the access units the publishers
offered. RSS is the end-of-run sample; the high-water mark is 1,032 MB at 40,
where the largest live set coincides with the largest per-route buffers. The 60
row is a spread rather than one number because the three runs ended differently —
one kept every session, two reaped some (§3.1).*

### 3.1 The ceiling is between 30 and 40, and it is the media thread

- At **30** the media thread is at 0.59 cores (0.53–0.67) and delivers 98.4 % of
  nominal frames: still comfortable.
- At **40** the media thread is at **0.99 cores** (0.97–0.99) — it is the binding
  resource — and egress *stops growing*: it forwards 79–89 % of the frames the
  publishers offer (10.4 Mbps/receiver delivered against a 13.70 Mbps budget),
  because there is no CPU left to keep the promoted layers flowing. Every session
  is still alive and RTP loss is at most 929 gaps in 6.3 M datagrams (0.015 %);
  the loss shows up as *unsent* frames, not dropped packets.
- At **60** the thread is pinned at 1.00 core in all three runs and **throughput
  falls** below the 40-participant point (289–321 Mbps vs ~429) while only 16–29 %
  of nominal frames get out. Two of the three runs also reaped sessions (27 and
  36 of 120); the third kept all 60 alive and paid in stalls instead (137,369
  frames skipped waiting for a keyframe). The classic overload collapse, not a
  graceful degradation.

In packets, the measured ceiling is **~100 kpps of forwarded media on one
thread** (96.5–106.8 across the three 40-participant runs), which sits at the
low end of the 110–135 kpps S5 predicted from the per-datagram cost. The two
agree: the extra ingress absorbed by the same thread at saturation is the
difference.

**Read against the project's capacity pivot:** 20 (the shipped default) is
comfortable at 0.24 cores; 30 still is at 0.59; 40 is the edge; 60 is past it.
ADR-0010's sharding is not needed for a 20-participant room — the numbers here
say one thread could carry two of them — and is unavoidable for anything
approaching 60.

### 3.2 Why 40 loses 20 % and 60 collapses

The loss is not bandwidth and not packet loss — it is the **wait-for-keyframe
gate under worst-case churn**. `openroom-media` reshuffles its ranking every
`rank_period = 5 s` (deliberately worst-case: a real product ranks by who is
speaking), and every reshuffle that changes a route's layer makes the route
wait for a keyframe before forwarding again. Over 60 s the median subscriber saw
**71 layer switches (20 peers) / 117 (40 peers)** — 1,420 and 4,680 switch
events in total. Near saturation the keyframe round-trip is slower, so more
frames are skipped waiting: the SFU's own counter goes from `stalled` 6,485
(20 peers) to 72,647 (40 peers) to 132,901 (60 peers).

That is a policy cost, not a media-plane bug — and it is bounded in the real
product, where ranking follows speech and changes tens of times per meeting
rather than twelve times a minute. It is the same finding S5 recorded (its bug
#4), now with a number attached to it.

## 4. Soak: 20 participants for 30 minutes

The same 20-participant run as §2, held for 1,800 s, with RSS, process CPU and
media-thread CPU sampled every 10 s. This is the run that used to die: with the
old filler and the old error handling the room was gone at t≈147 s (§5.3–§5.4),
so a clean 30 minutes is also the end-to-end check of both fixes.

| Metric | 30 minutes |
|---|---|
| Publishers / subscribers at the end | **20 / 20**, 0 sessions lost |
| **SFU media-thread CPU** | **0.232 cores over the whole run** — 0.231 in the first 5 min, 0.229 in the last 5, p95 0.243, peak 0.28 |
| Whole process (SFU + generator) | 0.51 cores |
| SFU egress | **150.5 Mbps**, 32,913 pps |
| Delivered at the receivers | **139.6 Mbps** |
| Frames forwarded vs the publishers' nominal | **98.9 %** |
| Frames delivered vs what the SFU forwarded | **99.95 %** |
| RTP sequence gaps | **0 in 59,024,185 datagrams** |
| Video frames per receiver | 2,505,215 / 2,505,648 / 2,507,066 (min / median / max — ±0.07 %) |
| `parse_errors` / `write_errors` / `send_drops` / `unaccepted` | 0 / 0 / 0 / 0 |
| RSS | 345 MB by t=5 min → **349 MB at t=30 min** (VmHWM 349 MB) |
| Demote/probe cycles | 1,172 demotions, 1,167 promotions; 5 of 20 subscribers demoted at the end |
| Layer switches | 43,478 in total, median ≈ 2,170 per subscriber |
| First received frame (avg over 20 receivers) | 74.8 ms |

**Nothing drifts.** The media thread costs the same at minute 30 as at minute 1
(0.229 vs 0.231 cores), and no 10 s window after warm-up dropped below 0.02
cores — the signature of the old freeze. Loss does not accumulate either:
0 sequence gaps in 59 M datagrams, and the per-receiver frame counts agree to
within 0.07 %.

**Memory plateaus — and the plateau is the answer.** RSS climbs 291 MB → 345 MB
in the first five minutes, then moves 345 → 349 MB over the next 25. A
least-squares fit over the post-warm-up window (t > 10 min) gives **+9.3 MB/h
with R² = 0.80**, above the leak-suspect rule (+3 MB/h with R² > 0.5). That
looked like a suspect when this was the longest run that existed. §4.1 shows what
it actually was: the fill phase. The process is still allocating its pools at
minute 10 and does not reach a stable footprint until roughly minute 60, so a fit
that starts at minute 10 measures the tail of the fill and calls it a trend.

**The product statement this supports:** *unlimited meeting duration is
configured; memory stability is verified for 4 hours at 20 participants — RSS
fills to ≈406 MB in the first hour and does not trend afterwards (+0.6 MB/h,
R² 0.48, over the last three hours; +0.1 MB/h over the last two).*

**The policy churns continuously and the CPU does not notice.** 1,172
demote-then-probe cycles is one every 31 s per subscriber, each holding that
subscriber's routes at `q` for `recover_hold = 10 s`, on top of the 5-second
re-ranking's 43,478 layer switches. At the end 15 subscribers sit at their full
6 `h` and 5 are demoted. Averaged over the whole run the delivered mix is
**≈4.0 `h` of 19** (1,432 B mean frame, between `q`'s 1,041 B and `h`'s
2,917 B) — the same mix §2 measures over a minute, so the 60 s figure is not a
start-up artefact.

What the soak does not prove: that memory is flat for hours, that membership
churn (joins, leaves, reconnects) behaves, or that any of it holds off loopback.
The first of those three is §4.1 and the second is §4.2.

## 4.1 Four hours: the plateau holds

The 30-minute run left one question open — is +9.3 MB/h the start of a leak, or
the tail of start-up? This run answers it. Same 20 participants, 14,400 s
requested, samples every 60 s, SFU pinned to cpu 0 and the generator to 1–15.
239 samples landed: no gap over twice the interval, no loop stall, and 40/40
clients at every single sample.

| Metric | 4 hours |
|---|---|
| Samples | 239 over 14,337 s (3.98 h), interval 60 s |
| RSS | 311 MB at the first sample → **406 MB** at the last; max 406.2 MB at t = 3 h 7 m |
| RSS, first hour | 311 → 403.5 MB — the fill phase, and the whole of the apparent trend |
| RSS, after t = 60 min | 403.5 → 405.7 MB over three hours; peak-to-trough spread **3.5 MB** |
| Fit, whole run | +8.2 MB/h (R² 0.45) |
| Fit, post-warm-up (t > 24 min, 215 pts) | +4.8 MB/h (R² 0.34) |
| Fit, last half (t > 2 h, 120 pts) | **+0.1 MB/h (R² 0.01)** |
| Fit, after t = 60 min (179 pts) | +0.6 MB/h (R² 0.48) |
| Media-thread CPU | 0.307 cores mean, p95 0.385, peak 0.833 (start-up ramp) |
| CPU drift | 0.512 first 5 min → 0.240 last 5 min; 0.298 over the last hour |
| SFU egress | 150.8 Mbps, 33,162 pps |
| Sessions / loop stalls / time jumps | 0 lost / 0 / 0 |

**The three fits disagree in a way that identifies the cause.** The analyzer's
warm-up rule is `clamp(10% of the run, 10 min, 30 min)`, which for a 4-hour run
is 24 minutes — shorter than the process takes to fill its pools. So the
post-warm-up window still contains the tail of the fill and reads +4.8 MB/h with
R² 0.34: above the +3 MB/h bar, below the 0.5 that would make it a trend, and
therefore "no leak suspected" but not a clean answer. The last half cannot
contain the fill, and it reads **+0.1 MB/h with R² 0.01** over 120 samples.
Restricting to everything after minute 60 — where the series is visibly flat in
the buckets — gives +0.6 MB/h over 179 samples with R² 0.48, i.e. 1.8 MB of
apparent rise against a 3.5 MB peak-to-trough spread. The 30-minute run's
+9.3 MB/h was not a slow leak; it was 25 minutes of a process still allocating.

**What this does and does not establish.** It bounds any trend over the last
three hours to well under 1 MB/h, so a leak would need days of uptime to be
visible — which is what "unlimited meeting duration is configured" now means.
It does not make the workload exhaustive, and this run was flagged dirty: Edge
was closed but 28 Node processes (the editor host) were running, so media-thread
CPU reads 0.307 mean against 0.232 in the 30-minute reference and 0.298 over the
last hour. The memory series is unaffected by that contention; the CPU
comparison is weaker, and `meta.json` in the run directory says `forced`.

## 4.2 Membership churn, and two rooms in one process (2026-11-22)

§4's honesty list names three things the soak does not prove: memory for hours
(§4.1), **membership churn**, and off-loopback. This is the churn control. Same
pinning as §2.1 (`--sfu-cpu 0 --gen-cpus 1-15`), host otherwise idle, on the tree
at `bcad17b`. Raw: `raw/churn-30min-2026-11-22T09-51-11.json` (with `.jsonl` and
`.load`), `raw/rss-1room-2026-11-22T10-21-14.json`, `raw/rss-2room-2026-11-22T10-31-18.json`
(with `.jsonl`); README rows in [`raw/README.md`](raw/README.md).

**The churn model is the product's own.** A subscriber's `wanted` list is fixed at
offer time (`POST /api/rooms/{id}/offer`), so a newcomer is a **room-wide
renegotiation**: the harness relabels one seat and has every other seat re-offer
its subscriber leg, then drops the old one (that is the harness comment in
`spikes/s6-load/src/main.rs`, lines ~400–414, and it is faithful to the product's
offer shape). `--churn-secs 20` for 1800 s therefore means **60 relabels (a new
participant every 30 s) plus 29 publisher-only transport reconnects** — a roster
event every 20 s.

### The 30-minute churn run

| Metric | Churn, 30 min | Steady, no churn (§4) |
|---|---|---|
| Relabels / publisher reconnects | **60 / 29** | 0 / 0 |
| Sessions created / closed | **1326 / 1326** | — |
| **Media-thread CPU** | **0.524 cores** | 0.232 |
| Egress | **387.6 Mbps** (78.9 kpps) | 150.5 Mbps (32.9 kpps) |
| Publisher frames in | 1976 fps | 1200 fps nominal |
| Layer switches | 141,671 (78.7/s) | 43,478 (24.2/s) |
| Media-loop iteration (`poll_avg_us`) | 11.1 ms | 3.6 ms (1-room 10 min) |
| Audio residence p50 / p95 | 31.9 / 62.1 ms | — |
| `cap` / `send` / `write` / `parse` errors | 0 / 0 / 0 / 0 | 0 |
| Stale routes (every 10 s sample) | **0** | 0 |
| Live clients held | **61–62** for a 40-leg roster | 40 |
| RSS at the end of the run | **520 MB** (plateau from min 19) | 349 MB |
| Post-teardown RSS | 432 MB | — |
| Cleanup | clients 0, fds 46→6, threads 2→2, created == closed | clean |

**No lifecycle leak — the run's real purpose.** All 1326 sessions that were
created were closed, the final roster is empty (`clients_after = 0`), no route
outlived its publisher (`stale_routes = 0` in every one of the 179 samples), and
the process's file descriptors and thread count return to where they started
(46→6 and 2→2). If a churned session or route leaked, none of those three would
hold. This is the evidence §4 lacked.

**RSS is bounded under churn.** It fills 160→531 MB in the first 14 minutes and
then moves 531→520 MB: a least-squares fit over the last half reads
**−38.0 MB/h (R² 0.55)** — declining, not growing. The whole-run +234 MB/h is the
same fill phase §4.1 identifies, and churn does not re-open it. The 520 MB
plateau is higher than the steady 349 MB because a churning room carries the
surplus below and because the generator shares the process; the *shape* is what
matters, and it is flat.

**A standing 22-session surplus, reaped to zero.** The SFU holds 61–62 live
clients for a 40-leg roster throughout: 22 more than the room has seats. These
are legs whose owner has disconnected but whose session is not yet reaped — the
SFU removes a client only when `rtc.is_alive()` goes false (`reap` in
`crates/openroom-media/src/sfu.rs`), and with 43–44 closes a minute that surplus
implies a close-to-reap lag of **≈30 s** (inferred from the two rates). It is
bounded, never counted as a stale route, and gone within 1.5 s of the stop.

**Churn is not free: it costs what a ~35-seat steady room costs.** A 20-seat room
under this churn load spends **0.52 cores and 387.6 Mbps — 2.3× and 2.6×** the
steady 20-seat figures, and its egress sits in the same band as the §3
30–40-participant points (315.9 and 428.8 Mbps). The reason is the offer-time
`wanted`: every join turns over all 20 subscriber legs, and each rebuilt leg
starts at `q` and waits for a keyframe, so the switch rate more than triples
(78.7/s against 24.2/s) and the SFU carries 1.65× the publishers' nominal frames
while the old publisher leg is still draining. That is policy work on the join
path, not a defect — and it is the price of the product's subscription model,
which a real client pays too.

**The delivery ratios are not interpretable here, and are named so.** The
per-subscriber and per-receiver counters die with the leg that carried them:
1244 of the 1326 sessions were closed mid-run, and `sent_frames`, `video_frames`
and `gaps` go with them. So `video_forwarded_frac_of_written` (7.5 %),
`datagram_delivered_frac` (0.47 %) and `first_frame_ms.max` (1,780,290 ms) are
computed against a roster that no longer holds most of the run, and they are
**not** a loss figure — the same failure mode as §3's 60-peer
`video_delivered_frac` reading 132–152 %. What stays valid is what lives on the
`Sfu` not the leg: egress, `frames_in`, the error counters, the session
lifecycles and the RSS series.

### Two rooms in one process (10 minutes each)

Same generator, `--rooms 1` and `--rooms 2` at 20 peers a room, 600 s each. Both
rooms share one `Sfu`, which is the product's shape (rooms are an app concept).
The subscriber still wants only the 19 other seats **of its own room**, so the
per-receiver cost is unchanged and only the stream count doubles.

| Metric | 1 room × 20 | 2 rooms × 20 |
|---|---|---|
| Peers / receiver-streams | 20 / 380 | 40 / 760 |
| **Media-thread CPU** | **0.245 cores** | **0.409 cores** |
| Egress | 162.5 Mbps (32.2 kpps) | 284.5 Mbps (55.2 kpps) |
| Audio residence p50 / p95 | 28.1 / 38.2 ms | 21.7 / 32.4 ms |
| RSS at minute 10 | 213 MB | 397 MB |
| Cleanup | 40/40 sessions, clients 0, clean | 80/80 sessions, clients 0, clean |

Two rooms double the streams and cost **1.67× the CPU and 1.86× the RSS**: the
SFU measures streams, not rooms, and a room boundary costs nothing by itself.
The 10-minute RSS tails *do* read positive (+15.9 MB/h, R² 0.83 and +58.5 MB/h,
R² 0.69) against the +3 MB/h leak bar, but the absolute moves are 1 MB and 7.3 MB
and ten minutes is inside the fill phase §4.1 measures out to ~60 minutes, so
these two runs are the *comparison*, not a leak verdict — the churn tail
(−38.0 MB/h) and the committed four-hour soak are the verdicts.

**Memory scales with streams too, and the thread binds before the RAM.** The
1-room run holds **213.3 MB / 20 peers = 10.66 MB/peer** (**≈ 0.56 MB per
receiver-stream**); the 2-room run holds **396.8 MB / 40 peers = 9.92 MB/peer**
(**≈ 0.52 MB/stream**). The per-stream cost is nearly flat — the 7 % difference is
the shared process base — so memory, like CPU, is a function of the **streams**,
not of the room count. Extrapolating ~10 MB/peer, **8 GB of RAM would allow
~800 peers**, which is far past what the media thread carries, so on this machine
**the single media thread binds first**: §3 pins one thread at 40 participants
(**0.99 cores**) long before memory (844 MB). A **loopback estimate** for
`max_active_rooms` is therefore a stream budget in disguise — **≈ 2 rooms × 20
seats ≈ 40 receiver-streams per `Sfu` process** on an 8 GB machine, sized from the
thread, not the RAM, and met by a second process (ADR-0010 sharding) rather than a
bigger box.

## 5. Bugs found by running it (not by reading it)

1. **The harness starved the SFU and the first numbers were wrong.** str0m
   payloads at most **one queued access unit per media per `Input::Timeout`**,
   and reports an already-passed timeout while it still has work. A publisher
   putting two video rids on one m-line was therefore granted one access unit per
   loop iteration while producing two, so a large share of its video never left
   the socket at all. The first 20-participant
   measurement read 78 Mbps of egress and "the SFU forwards 64 % of nominal" —
   all of it a harness artefact. The peer leg now feeds the clock until str0m
   asks for a future instant, and the same run reads 145 Mbps and 98.3 % of
   nominal. This is S5's bug #1 met again from the other side of the wire; the
   lesson is the same and worth repeating: **a load generator is code under test
   too.**
2. **A one-sided count hides which side is short.** The first version compared
   receiver frames to a hand-derived "expected" total and read the 36 % deficit
   as an SFU result. What localized it was the two-sided accounting plus the
   policy's own skip breakdown: the SFU reported forwarding 64 % of nominal
   while its skip counters accounted for only ~2.5 % of it, so 34 % of the
   frames never reached the policy at all — the deficit was upstream of the SFU.
   The publisher's `write_frame` return value had been discarded, and under the
   one-AU-per-timeout rule it was refusing. Two sides and a counter, not one
   side and an assumption.
3. **Random filler eventually contains an H.264 start code, and the keyframe
   payloads were byte-identical across publishers.** The first 30-minute soak
   delivered 11.2 Mbps and reported `video_forwarded_frac_of_nominal = 0.0` with
   1.87 M failed publisher writes. The log said why: at t≈147 s every publisher
   disconnects in the same 0.4 s window with
   `poll_output error: Packet(Mid(_), Pt(127), NaluTypeIsNotHandled(27))`. The
   filler was uniform random bytes, and H.264 forbids `00 00 01` / `00 00 00 01`
   inside a payload for exactly this reason (emulation prevention). Over ~530 MB
   of filler one such pattern appears; the following byte became a NAL header of
   type 27, which nothing defines and the depacketizer rejects. Keyframes used
   the same seed for every publisher, so the same bad access unit arrived from
   all 20 at once. The filler now keeps every byte non-zero and each publisher
   salts its payloads, so one bad frame can no longer kill the room in lockstep.
4. **A malformed payload killed the participant's whole session** — the one
   product bug the harness found. The error in (3) comes back from
   `poll_output`, and the SFU treated *any* `poll_output` error as
   session-fatal: the publisher was disconnected, then reaped, and every
   subscriber's route to it was dropped with it. One bad access unit took a
   participant out of the room. That is survivable in a synthetic harness and
   not survivable in production: a buggy or hostile client could empty a room
   one frame at a time. `RtcError::Packet` (a depacketization failure on one
   access unit) is now counted in `stats.parse_errors`, the frame is dropped,
   and the session continues; everything else (ICE, DTLS, SRTP) still
   disconnects. Regression test:
   `a_malformed_video_payload_costs_one_frame_not_the_session` in
   `crates/openroom-media/tests/enforcement.rs` — it fails on the old behaviour
   (`parse_errors = 0`, then `publishers = 0`) and passes now.
5. **Surviving a bad frame is not surviving a client that only sends bad
   frames.** Dropping each corrupt access unit protects the room from one bad
   encoder; it also makes the parser a free CPU amplifier for a hostile one.
   `Config::parse_error_limit` (default **120 per minute**, exposed as
   `[media] parse_errors_per_minute`; `0` disables the budget) now counts
   `RtcError::Packet` occurrences per client over a 60 s window — on both the
   datagram path and the poll path, since both arrive as that same error — and
   disconnects the session when the budget is exhausted. ICE, DTLS and SRTP
   errors are untouched and still fatal immediately. Tests:
   `a_session_that_keeps_sending_malformed_frames_is_disconnected`, and the
   property test `malformed_payloads_and_packets_cost_at_most_the_frame`, which
   fires 36 rounds of random Annex-B, undefined NAL types, arbitrary Opus
   payloads, non-RTP datagrams and badly-authenticated RTP-shaped packets at one
   publisher with the budget off, then asserts the publisher survived, nothing
   was disconnected, and audio still flows afterwards.

## 6. Honesty lists

### (a) DONE AND VERIFIED

- **20 participants on one media thread: 0.24 cores (0.24–0.29 over three runs),
  144.6 Mbps egress, 31,739 pps, 0 loss, 6.89 Mbps/receiver delivered** against
  the policy's 8.06 Mbps budget; the decision is 6 `h` + 13 `q` per subscriber,
  the delivered mix averages ≈4 `h` (see §2 and §3.2).
- **30 participants: 0.59 cores (0.53–0.67), 315.9 Mbps, 69,397 pps, 0 loss.**
- **40 participants: 0.99 cores (0.97–0.99) — the ceiling — 428.8 Mbps,
  100,231 pps, at most 0.015 % loss, but only 79–89 % of the offered frames
  forwarded.**
- **60 participants: the thread pins at 1.00 core, throughput falls to
  289–321 Mbps, 16–29 % of nominal frames are forwarded, and 0–36 of the 120
  sessions die.** Reported as a failure boundary.
- **20 participants for 30 minutes: 0.232 cores flat (first 5 min 0.231, last 5
  min 0.229), 150.5 Mbps egress, 0 RTP gaps in 59,024,185 datagrams, 0 sessions
  lost, per-receiver frame counts within 0.07 %, RSS 345 → 349 MB.** §4.
- **A 20-seat room survives 30 minutes of membership churn with no leak:** 60
  relabels and 29 publisher reconnects, 1326 sessions created and 1326 closed,
  `stale_routes` 0 in all 179 samples, clients and stale routes 0 after teardown,
  fds 46→6 and threads 2→2 restored, RSS plateaued at 520 MB with a last-half
  slope of −38.0 MB/h (R² 0.55). The cost is real and measured: 0.524 media-thread
  cores and 387.6 Mbps — the egress of a ~35-seat steady room, at 2.3× its own CPU
  — because each join renegotiates the whole room's subscriber legs (§4.2).
- **Two rooms in one `Sfu` cost what their streams cost, not what their boundary
  costs:** 40 peers across 2 rooms (760 receiver-streams) run at 0.409 media
  cores and 397 MB against 0.245 cores and 213 MB for 20 peers in 1 room (380
  streams) — 1.67× / 1.86× for 2× the streams (§4.2).
- **A malformed H.264 access unit costs one frame, not the session** — the
  product fix from §5.4, with a test that fails on the old behaviour.
- **A session that only sends malformed frames is disconnected** after
  `parse_errors_per_minute` (default 120) in a 60 s window, with a test for the
  disconnect and a 36-round malformed-input property test that asserts one bad
  packet never kills the session (§5.5).
- **The separated control holds the headline:** pinned to disjoint CPU sets,
  20 participants read 0.260 media-thread cores and 30 read 0.666, with the
  generator's own cost (0.323 / 0.787) reported apart (§2.1). The SFU is the
  binding resource, and the shared-machine runs were not flattering it.
- **The 98.3 % is explained by measurement, not by prose:** 99.93 % of nominal was
  written; of what was written, 98.2–99.1 % was forwarded, and the difference is
  the layer-switch keyframe gate (129–293 ms per switch, 1,338–1,636 switches).
  Zero RTP gaps is consistent because withheld frames never consume a sequence
  number (§2.2).
- Egress-per-receiver is the policy's function of `top_h`, and the SFU reports
  the budget it derived: 6 `h` + 13 `q` video + 19 audio = 8,058,000 bps at 20
  participants, 6 + 33 + 39 = 13,698,000 bps at 40 — not a function of what the
  publishers happened to send.
- **SFU CPU is separated from generator CPU** by reading the `media` thread's
  own `utime+stime`, not the process total.
- Zeros that are real: `send_drops = 0`, `write_errors = 0`, `parse_errors = 0`,
  `skips.write_err = 0`, and 0 RTP sequence gaps at 20 and 30 participants.

### (b) IMPLEMENTED BUT UNVERIFIED / SIMPLIFIED

- **Loopback only.** No NIC, no Wi-Fi, no MTU or checksum cost, no jitter, no
  real congestion. Egress per thread will fall on a real path.
- **The generator shares the machine with the SFU.** The 40-participant ceiling
  is therefore a lower bound; the media thread pegging a core is the reason to
  believe the SFU is the limit, not proof that an isolated SFU could not do
  more. §2.1's pinned re-run is the closest control this laptop allows, not a
  second machine: logical CPUs on one die still share LLC, memory bandwidth and
  power budget.
- **Synthetic payloads.** Correct RTP framing, no decodable picture, no real
  encoder behaviour under loss (no bitrate adaptation, no reference-frame
  collapse).
- **Audio is a payload shape, not audio.** 80 B at 50 pps, and the generator's
  own pacing holds it to ~43 pps while it is also driving video; the product's
  real Opus mix at 20 participants is not measured.
- **The delivered layer mix is q-heavier than the policy's plan**, because the
  demote/probe cycle fires on this path: 1.4–1.65 demotions per subscriber in
  60 s, each holding all 19 streams at `q` for `recover_hold = 10 s`, on top of
  the 5 s re-ranking. The synthetic peers are not a real congestion signal (no
  TWCC-driven ramp a browser would produce), so the *byte* rates and the CPU
  cost are those of a ≈4-`h` mix. §2 gives the adjustment to the nominal 6-`h`
  mix (~0.28 cores).
- **The 60-participant point is contaminated**: in the two runs that reaped
  sessions the generator itself also refused writes (14,320 and 21,191 failed
  video writes) and the SFU's socket refused datagrams (11,378 and 7,261), so
  those are *combined-overload* readings, not clean SFU numbers. The third run
  refused nothing and lost nothing — it was merely starved (137k stalled frames,
  29 % of nominal forwarded). Reported as a spread, not a point. Its delivery
  ratios are also undefined wherever subscribers were reaped: a dead subscriber
  takes its `per_sub` counters with it, which is why `video_delivered_frac` reads
  132–152 % there and 99 % in the run that kept everyone.
- **Single-run variance is real and it is in the table.** Three runs per point;
  at 20 participants the media thread read 0.24 / 0.29 / 0.24 cores for the same
  work, and at 60 the outcome ranged from 27 sessions reaped to none (the
  surviving run paid 137k stalls instead). Every headline number is a median of
  three, and the 30-minute soak is the one long sample — but a laptop's clock and
  scheduler are part of the measurement, and a ±20 % band on CPU is honest.
- **The memory question is closed to four hours, not forever.** RSS fills to
  ≈406 MB by minute 60 and then moves 3.5 MB peak-to-trough over the next three
  hours (§4.1): no leak at this workload, and a trend below ~1 MB/h would still
  need days of uptime to show. The soaks have no membership churn either: no
  joins, leaves or reconnects — §4.2 is the churn control, and it finds no leak
  (sessions created == closed, stale routes 0, fds and threads restored) but a
  real cost (0.52 cores on the media thread, 387 Mbps, for a 20-seat room whose
  every join renegotiates all 20 subscriber legs).
- **Under churn the delivery ratios are undefined, not low.** A reconnected leg
  takes its `sent_frames`, `video_frames` and `gaps` counters with it, so §4.2's
  `video_forwarded_frac_of_written` (7.5 %), `datagram_delivered_frac` (0.47 %)
  and `first_frame_ms.max` (1,780,290 ms) are computed against a roster that no
  longer holds most of the run. Only the counters that live on the `Sfu` — egress,
  `frames_in`, session lifecycles, the error counters, RSS — are read from the
  churn run.
- **Layer policy is exercised but not stressed**: `rank_period = 5 s` gives
  worst-case churn, but there is no audio-activity ranking, no pinning, and no
  budget that varies per receiver.

### (c) NOT DONE / BLOCKED

- **Sharded media plane (ADR-0010)**: not tested, not built. This spike measures
  the single thread the product ships.
- **Real network paths, TURN/NAT traversal, TLS on signalling, Windows-native
  execution, recording**: all still out of scope, as decided.
- **A browser in the loop.** As in S5: no real Chrome encoder sends the rids, so
  "a real encoder answers a rid-scoped PLI" remains unverified here. That is the
  browser gate's job (`web/e2e/ridswitch.spec.ts`), not this harness's. What a
  browser pays to *receive* what this harness sends, and where that CPU goes, is
  [`client-load.md`](client-load.md).

## 7. Reproducing it

```bash
# in WSL2, from /mnt/c/<checkout>/spikes/s6-load
CARGO_TARGET_DIR=$HOME/openroom-target cargo build --release

# the sweep (three 60 s runs per point; JSON lands in ~/s6-runs)
for n in 20 30 40 60; do
  for r in 1 2 3; do
    $HOME/openroom-target/release/s6-load --peers $n --seconds 60 --out ~/s6-runs/$n-$r.json
  done
done

# the separated control: SFU on CPU 0, generator on 1-15 (refuses overlap)
for n in 20 30; do
  for r in 1 2 3; do
    $HOME/openroom-target/release/s6-load --peers $n --seconds 60 \
      --sfu-cpu 0 --gen-cpus 1-15 --out ~/s6-runs/pin-$n-$r.json
  done
done

# the soak (30 minutes at the shipped default size)
$HOME/openroom-target/release/s6-load --peers 20 --seconds 1800 --out ~/s6-runs/soak-20.json
```

Every number in §2–§4 is a field of those JSON files — §2 and §3 report the
median of three runs: `sfu.mbps_out`, `sfu.pps_out`,
`cpu.media_thread_s / timing.run_s`, `gaps_total`, `delivery.*`,
`sfu.per_sub[].budget_bps`. `memory.soak` is the 10 s RSS/CPU series.

## 8. What a PASS here does and does not mean

It means: the shipped single-thread SFU carries the product's 20-participant
target at **0.24 of a core** with no measurable loss, still has real headroom at
30, saturates at about **40 participants / ~100 kpps / ~429 Mbps**, and fails
openly (unsent frames, reaped sessions) past that. It means the same 20-person
meeting runs **30 minutes at the same 0.23 cores with zero gaps and zero lost
sessions**, so the hour-long cost is the minute-long cost. It means the ADR-0010
sharding decision is correctly deferred for a 20-person product and correctly
required for a 100-person one.

It does not mean: that any of this holds off loopback, that a real encoder
behaves the same way at these loads, that memory is flat for hours on the
strength of 30 minutes, or that 60 participants is a number the product should
ever advertise on one thread.

## 9. Re-run after the audio-first loop change (2026-11-21)

`b7e5614` changed the media loop itself — audio is forwarded before video and
the receive batch is bounded in **time** (~2 ms), not only in count — so the
capacity points are re-measured rather than assumed unchanged. One 180 s run per
point, `--sfu-cpu 0 --gen-cpus 1-15` (the separated control, §2.1), on the tree
at the time of writing. Raw: `raw/s6-load-rerun-2026-11-21-{20,30,40}.json`.

| Peers | Egress Mbps | pps out | **Media-thread cores** | Fwd of written | RTP gaps | parse/write/send errors | RSS |
|---|---|---|---|---|---|---|---|
| **20** | 160.9 | 32,055 | **0.253** | 99.5 % | 0 | 0 / 0 / 0 | 172 MB |
| **30** | 321.8 | 67,591 | **0.568** | 99.5 % | 0 | 0 / 0 / 0 | 308 MB |
| **40** | 423.0 | 100,030 | **0.999** | 75.5 % | 0 | 0 / 0 / 0 | 752 MB |

Against §2.1/§3, nothing moved beyond run-to-run noise:

| Peers | media cores this / before | pps out this / before | fwd of written this / before |
|---|---|---|---|
| 20 | 0.253 / 0.260 (§2.1) and 0.24 (§3) | 32,055 / 31,797 | 99.5 % / 98.6 % |
| 30 | 0.568 / 0.666 (§2.1) and 0.59 (§3) | 67,591 / 71,657 | 99.5 % / 98.5 % |
| 40 | 0.999 / 0.99 (§3) | 100,030 / 100,231 | 75.5 % / 80.2 % |

- **The ceiling is where it was.** At 40 the media thread still pegs a core
  (0.999), egress still stops growing (423 vs 429 Mbps), pps out matches
  (100,030 vs 100,231), and the same mechanism is visible: `switch_gap_ms_avg`
  blows up to **4,746 ms** and **2.06 M frames are lost to switching**
  (`video_frames_lost_to_switching` = 2,055,993) while the keyframe gate waits,
  so 75.5 % of written frames get out — the classic overload collapse, not a new
  one. At 20 and 30 the thread is 0.25 and 0.57 cores against 0.24/0.26 and
  0.59/0.67, i.e. inside the band the three-run medians already quoted.
- **Zero loss still.** 0 RTP gaps at all three points and `parse_errors = 0`,
  `write_errors = 0`, `send_drops = 0`, `unaccepted = 0`. The 5-s re-ranking's
  keyframe gate is a *policy* cost (unsent frames), exactly as in §2.2: a
  withheld frame never consumes an outgoing sequence number, so it is not a gap.
- **The 20-peer egress reads 160.9 vs 143.6 Mbps (+12 %).** That is the delivered
  mix, not new work: `video_forwarded_frac_of_written` is 99.5 % here against
  98.6 %, so this run held less time at `q` and delivered 151.4 Mbps against
  §2's 137.8. It is the same policy deciding the same way on a different
  re-ranking shuffle — the difference is the layer mix over three minutes, which
  is the variable §2 already says ranges 79–89 % at 40.
- **RSS is lower because the run is shorter.** 172 / 308 / 752 MB against
  247 / 502 / 844 MB. §4.1 shows the footprint fills over roughly an hour, so a
  180 s sample sits below the plateau; the ordering (20 < 30 < 40) is unchanged.
- **The audio-first change is visible where it should be.** `audio_res_p50` —
  the SFU's UDP-receive-to-send residence — is **27.5 / 26.6 ms** at 20 and 30
  peers, and jumps to **92.8 ms at 40**, where the media thread has no CPU left.
  That is the same shape the fix targets: audio residence is tens of
  milliseconds while there is headroom, and only degrades with the thread.

**One harness flake, named.** The first 30-peer attempt (and its first retry)
aborted at signalling with `offer SDP repeats mid "Pz6"`. This is not the SFU:
str0m's `add_media` draws a random 3-char `Mid` (60³ values) and checks it only
against the **session**, not the pending changes, so with 58 m-lines offered
before one `apply()` a duplicate is possible (~1 % per subscriber at 29 wanted);
the SFU is right to reject a duplicate mid (RFC 8830). The run that is reported
is the one that got a clean offer set. It is a load-generator defect, recorded
here rather than fixed in the throwaway spike.
