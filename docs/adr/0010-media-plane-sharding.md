# ADR-0010 — Media plane: shard by subscriber, separate the ingest path

**Status:** deferred (2026-11-18) — target is ~20 participants per meeting on
the current single-thread SFU. This stands as the plan for larger meetings; no
sharded build exists yet.
**Decision owner:** to be confirmed by the operator
**Supersedes:** none
**Evidence:** S5 spike, [`../perf/s5-simulcast.md`](../perf/s5-simulcast.md) §3

## Status note (2026-11-18)

The product decision moved the target from 100 participants per meeting to
~20, and the migration is not needed at that size: S5 measured one media thread
at 110–135 kpps (~430–620 Mbps), and a 20-person meeting is far below it. The
design below is therefore **deferred, not withdrawn** — it is the plan if the
target grows, and ADR-0009's revisit triggers still apply. The 100 × 25 load
test this ADR's evidence came from is replaced (when the UI work lands) by a
20-participant meeting on the current SFU, then 30/40/60 to find the headroom;
see the operator's measurement brief. Until that runs, ADR-0010's numbers are
the spike's, not the product's.

## Measurement update (2026-11-22) — cost scales with streams, not rooms

The single-thread SFU has now been measured on the product shape (S6,
[`../perf/s6-load.md`](../perf/s6-load.md) §3–4.2), and the result that bears on
this ADR is that **the media plane's cost is a function of the stream count, not
of the room boundary**:

- **2 rooms × 20 seats = 0.409 media-thread cores, 397 MB**;
- **1 room × 40 seats = 0.999 cores, 844 MB** (S6 §3, the 40-peer sweep point).

Two rooms of 20 carry the *same* 760 receiver-streams as one room of 40 and cost
**less than half** the CPU, because the 40-seat room is a single saturated thread
while the two-room case still fits under it. Memory follows the same rule
(≈ 0.56 vs ≈ 0.52 MB per receiver-stream). So **sharding by room is the natural
scaling path**: an extra room is an extra process (or shard), and moving rooms
onto new threads adds no per-room tax — which is exactly the "unit of sharding =
subscriber, ingest separate" decision below, reached from the cost side. For an
8 GB machine the single media thread binds first (≈ 40 receiver-streams), so a
loopback estimate for `max_active_rooms` is **≈ 2 rooms of 20 per process**.

## Context

S5 measured what one media thread costs and what it can carry:

| Observation | Result |
|---|---|
| CPU per forwarded RTP datagram | **~7 µs** (6.9–8.9 across runs) |
| Of which the UDP `send_to` syscall | 1.4–1.9 µs (23–24 %) |
| Swapping pure-Rust AES for libcrypto AES-NI | 0.36 → 0.34 cores at the same load (5.6 %, noise) |
| Ceiling of one media thread | **110–135 kpps**, 430–620 Mbps at 550–600 B payloads |
| Full delivery of 100 subs × 25 streams with 25 video + 25 audio streams each | **~310 kpps** needed |
| Concrete effect of exceeding the ceiling | read loop starves → 151,605 datagrams dropped by the *kernel* at the SFU socket (49 % of ingress) |

The spike's loop is single-threaded by construction: one thread reads the socket,
drives every client's `Rtc`, payloads and sends. That design is what S1 was able
to validate and what S5 inherited. It is a measurement artifact in the sense that
nobody decided it; it is a product blocker in the sense that the budget needs
~2.5 cores of this work.

## Decision

**Shard the media plane by subscriber, and give ingest its own thread(s).**

1. **Unit of sharding = subscriber.** A subscriber's `Rtc` — its DTLS/SRTP
   contexts, send buffers, per-route layer state — lives on exactly one shard, so
   that subscriber's packets are never processed by two threads and ordering per
   subscriber is preserved by construction. Subscribers of one room may live on
   different shards; publishers do not.
2. **Ingest is separate from send.** One or more threads do nothing but read the
   media socket(s) and demux to per-shard bounded queues. They never call into
   `str0m`, so a slow sender can drop (and report) rather than block the socket.
   The S5 failure mode — send work starving the read loop until the kernel
   discards ingress — must be impossible by construction, not by tuning buffer
   sizes.
3. **Media crosses shards as decrypted payload, once per subscriber.** Forwarding
   already copies the payload into each receiver's send path, and SRTP encryption
   is necessarily per receiver; S5 shows that copy is small next to the syscall.
   Cross-shard sharing of the plaintext buffer is an optimisation to attempt later
   (it needs a str0m API change), not a requirement.
4. **Fan-out policy stays global, decisions are messages.** Ranking and the
   per-subscriber budget live in one coordinator (they need a view of the whole
   room and of every subscriber's egress). The coordinator sends per-route
   `(publisher, rid)` decisions and rid-scoped PLI requests to the shard that owns
   the subscriber; shards report egress bytes back so the estimator keeps working
   with the same revocation semantics measured in S5 §2.4.
5. **Shard count is configuration, sized from measurement**, not a constant:
   `shards ≈ ceil(expected_pps / 100_000)` with the measured per-packet cost as
   the tuning input. Nothing in the design assumes a fixed number.

## Evidence

The numbers above come from `spikes/s5-simulcast/` (25 and 100 subscriber
topologies, two layer mixes, two crypto providers). The per-datagram cost is
measured, not modelled: `µs/pkt` is computed from the process's own CPU ticks and
the datagrams it actually sent. The 100 × 25 extrapolation (~310 kpps → 2.2–2.8
cores) is explicitly an extrapolation from that measured cost; it has not been
demonstrated by a sharded build.

S5 also **does not** satisfy ADR-0009's revisit trigger ("H.264 simulcast cannot
sustain the 100×25 layer budget"). The payloads in S5 are synthetic, so no
encoder's rate control was measured; what was measured — header rewrite plus SRTP
per receiver — is codec-independent.

## Consequences

**Good**

- The budget stops being a coin flip on one thread: capacity becomes a hardware
  and configuration decision with a measured gradient.
- Ingest cannot be starved by a slow sender, which is the failure that produced
  the kernel drops and the 42–63 % delivery shortfall in S5.
- Sharding by subscriber keeps the hard invariants (ordering, SRTP context per
  peer) local, and is a smaller step than sharding by publisher, which would
  require reassembling a publisher's frame across threads.

**Costs / risks**

- **More cores for the same work**: no efficiency is claimed, only parallelism.
  Budget ~1 core per 100–135 kpps of forwarding plus the ingest thread(s).
- **Cross-shard queues are a new loss domain.** They must be bounded, counted and
  reported per shard; a subscriber whose shard is behind must be degraded (lower
  layer) rather than silently dropped.
- **Policy latency**: a layer change now round-trips through the coordinator. S5
  shows a switch already costs a keyframe wait (~420 ms of stall on that stream),
  so coordinator latency in the tens of milliseconds is not the term that matters —
  but it must not be seconds.
- **Two lifecycles in one process** (coordinator vs shards) means shared state
  becomes explicit messaging. Accepted: it is the same boundary the policy needs
  anyway to scale past one room.
- The spike's own single-loop harness remains the reference implementation for
  correctness; the sharded build has to reproduce its zero-gap behaviour under the
  same churn test.

## Revisit triggers

1. A sharded build measured on real hardware does not reach the 100 × 25 budget.
2. Cross-shard payload copies turn out to dominate once the syscall cost is
   amortised (e.g. with `sendmmsg`/GSO) — then the str0m API change moves up.
3. A single room's subscriber count forces the shard count past one process'
   worth of threads.

## Measurement protocol (binding for the sharded-build validation)

S5's generator and SFU shared whatever cores the scheduler gave them, so at
saturation the two can steal cycles from each other and a per-packet cost could
be inflated or deflated by the harness. The sharded-build validation that this
ADR's triggers depend on must therefore:

1. **Pin the load generator and the SFU to disjoint CPU sets** (`taskset`/affinity),
   so neither can skew the other's measurement.
2. **Report the SFU's CPU separately from the generator's** — per-process ticks
   (S5's method) plus, where available, per-core occupancy of the pinned sets.
3. State the measured numbers and the cause if the 100 × 25 budget is still not
   reached; a shortfall attributed to the harness is not a result.