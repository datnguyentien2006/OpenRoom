# ADR-0020 — Deployment limits: a live-room ceiling, idle release, and per-address attempt windows

**Status:** accepted and implemented (2026-11-18)
**Decision owner:** the operator (Phase 2a, product review)
**Related:** ADR-0015 (a room's capacity is its own), ADR-0019 (identity and
host-chosen IDs, which is what makes an ID a scarce namespace),
`crates/openroom-app/src/rooms.rs` (`ServiceLimits`, `RoomService::create`,
`RoomService::tick`), `crates/openroom-http/src/ratelimit.rs`,
`crates/openroom-http/src/api.rs` (`create_room`, `join_room`).

## Context

ADR-0019 changed two things that were previously impossible:

1. **Room IDs are typed by hosts.** That makes the ID space a shared namespace:
   a fixed ID can collide, and a name that is never released can be squatted.
2. **Rooms are anonymous and free.** Nothing in an anonymous deployment bounds
   how many rooms a process will hold, or how many times one address can ask.

Plan limits do not answer either. A plan caps *one creator's* live rooms and
participants; anonymous mode has no creator, and a plan cap on the creator does
nothing about a thousand creates from one script or a room map that only grows
because ended rooms are kept forever.

A join form with an optional passcode has a second problem once the ID is
short enough to guess: it is a password oracle. The refusal is uniform ("no such
room, or the room password is wrong"), which stops it from *answering*
questions, but not from being asked a hundred thousand times.

## Decision

**The deployment owns its own limits, separate from any plan: how many live
rooms it holds, how long an empty room keeps its ID, when an ended room gives
its ID back, and how many join/create attempts one address may make per minute.**

### The live-room ceiling

- `[meetings] max_active_rooms`, default **1000**. `0` is a configuration error
  (refused at startup), not "unlimited".
- The ceiling counts **active rooms**, checked at creation after a dead room for
  the same ID has been released. The refusal is
  `RoomServiceError::ServerAtCapacity` → **503**, and its message says the
  server is at capacity, because "this server is full" is not "you have too
  many meetings" (that is `RoomLimit`, a 422, from the plan).

### An ended room releases its ID

- When a create asks for an ID that a room holds and that room is **over**
  (ended by the host, by its deadline, or by the idle rule), the old room is
  dropped and the create proceeds as a **new meeting**: no seats, no removals,
  no credentials, a fresh host identity.
- While it is still in the map, an ended room is the tombstone a reconnecting
  client reads: the same ID answers "ended" rather than "unknown". The release
  happens on the create that wants the name, so the tombstone survives until
  someone contests it and no ended room is retained forever.
- A **live** room is never released and is never replaced. A collision is a
  refusal (`RoomIdInUse`, 422).

### Idle release

- `[meetings] idle_timeout_secs`, default **3600**; `0` means never (a room is
  then only released by ending or by its deadline).
- The clock starts when the **last seat leaves** and is cleared by any join; a
  room with somebody in it never idles out, however quiet it is. When the window
  passes, the room ends with `EndReason::Idle` — a distinct reason from
  `Expired`, so a client can tell "everyone left" from "time ran out".
- The clock is **persisted** (`empty_since_ms` on the room store) and anchored
  to the real leave, so a restart neither restarts the window nor immediately
  kills a room that was emptied a second before the crash. A store without the
  field reads as seated — "not empty" — which is the safe direction for a
  migration: an old room is not swept by a new rule the moment it loads.
- The rule is checked **on the admission paths as well as the ticker**: a join
  between two ticks cannot enter a room that is already overdue, and `create`
  releases a room whose window has passed even if no tick has run.

### Per-address attempt windows

There are **two join budgets**, because a single "joins per address" counter
would punish the honest case it is most likely to meet: a whole meeting arriving
from one NAT address (a school, an office), where every join is successful.

- **Failed joins, per (room, address)** —
  `[meetings] failed_joins_per_room_per_minute`, default **30**. Strict, and the
  one that stops guessing: only a **refused** join spends it, and it is counted
  per room so hammering one ID cannot lock a person out of another.
- **Total join attempts, per address, any room** —
  `[meetings] join_attempts_per_address_per_minute`, default **600**. The
  blunter backstop: it does not distinguish good from bad, it exists so that one
  address cannot make us do unbounded work, and a room's worth of legitimate
  joins fits comfortably inside it.
- `room_creations_per_minute`, default **10**, is its own bucket. `0` disables
  any of the three and is a deliberate configuration.

A successful join therefore spends only the total budget; a wrong password
spends both. The refusal is **429** with `Retry-After: 60`, and the message says
which budget was hit. The address is the **peer address of the connection**;
`X-Forwarded-For` is not trusted, because a header the client controls is not an
identity. The state is one map of counters in memory, dropped when the minute
changes. A restart forgets it, which is correct: the point is to make guessing
expensive, not to keep a ledger.

## Two kinds of limit, deliberately separate

| | Plan (`openroom-domain::entitle`) | Deployment (`ServiceLimits`) |
|---|---|---|
| Whose limit | a creator's account | the box |
| Configured by | the plan table | `openroomd.toml` |
| Refusal | 422 `RoomLimit` | 503 `ServerAtCapacity` |
| Exists in anonymous mode | no (no creator) | yes |

Neither is a fallback for the other. A free host at their plan's ceiling and a
server at its ceiling are different events and say so.

## Evidence

| rule | test |
|---|---|
| the ceiling refuses the (N+1)th live room; ending one frees a slot; `0` is a config error | `openroom-app::rooms::tests::the_deployment_ceiling_refuses_one_more_room_and_an_ended_one_frees_a_slot` |
| an idle room releases its ID at the window; a seated one never does; a join clears the clock | `openroom-app::rooms::tests::an_idle_room_releases_its_id_at_the_window_and_a_seated_one_never_does`, `openroom-domain::room::tests::an_abandoned_room_ends_after_the_idle_time_and_a_seated_one_does_not` |
| the idle clock is persisted and survives a restart anchored to the leave | `openroom-app::rooms::tests::the_idle_clock_survives_a_restart_and_legacy_stores_read_as_seated` |
| a join between ticks cannot enter an overdue room (the admission path enforces the deadline) | `openroom-domain::room::tests::a_join_between_ticks_cannot_enter_an_overdue_room` |
| an ended room's ID is reclaimed by a new meeting, and the old credentials open nothing | `openroom-app::rooms::tests::an_ended_room_releases_its_id_to_a_new_meeting` |
| a bucket admits its limit, refuses until the next minute, and endpoints/addresses count separately | `openroom-http::ratelimit::tests::*` |
| **the strict budget is spent by refusals only and is per room; successes and whole meetings do not touch it** | `openroom-http::ratelimit::tests::the_strict_budget_is_spent_by_refusals_only_and_is_per_room`, `openroom-http::tests::smoke::only_a_refused_join_spends_the_strict_budget` |
| **429 + `Retry-After` on the real HTTP surface; creates have their own bucket** | `openroom-http::tests::smoke::only_a_refused_join_spends_the_strict_budget` |
| **the total per-address budget caps successful joins too** | `openroom-http::tests::smoke::the_total_address_budget_caps_every_attempt_not_just_failures` |
| the uniform join refusal ("no such room, or the room password is wrong") is unchanged by the limit | same test (first attempt) and `openroom-http::tests::smoke::a_passcode_room_admits_by_password_and_refuses_the_wrong_one` |

## Consequences

**Good** — an anonymous deployment has an answer to "how much will this box
hold" and "how fast can one address ask", both configurable and both refusing
with a reason that names which limit was hit. A dead meeting's name is usable
again, so the namespace does not fill with tombstones. The idle rule bounds the
map without needing a sweeper daemon.

**Costs / risks**

- **The rate limit is per address, in memory, and shared behind a NAT.** A
  household or a school behind one address shares a bucket (600 total attempts a
  minute comfortably covers a room; the strict budget is per room, so one
  person's typos do not lock out the meeting), and a botnet has more addresses
  than buckets. This is a speed bump against guessing and scripted creation,
  **not** a DDoS defence; the edge is a `docs/before-public.md` item, not this
  loop.
- **The ceiling is per process.** Two processes do not share a count; a
  deployment that shards rooms needs the ceiling at the layer that owns the
  count. Recorded, not solved.
- **Releasing an ended room's ID means "ended" becomes "unknown"** for anyone
  who polls after a new meeting takes the name. The tombstone is best-effort by
  design: a name that has been handed to a new meeting cannot also answer for
  the old one.
- **The idle window is wall-clock.** A host who wants a meeting to wait for
  people all afternoon sets `idle_timeout_secs` higher or `0`; the default is a
  judgement about abandoned rooms, not a promise about anyone's meeting.

## Revisit triggers

1. **Shared/persistent counting** (Redis or a database) once rooms run on more
   than one process — the ceiling and the windows both need a layer that sees
   all of them.
2. **Trusted-proxy support**: if a deployment terminates TLS at a reverse proxy,
   the peer address is the proxy's, and the limit becomes global. That needs an
   explicit allow-list of proxies, never an unconditional header read.
3. **A real edge** (connection limits, per-IP concurrency, egress accounting) —
   before public release, per `docs/before-public.md`.
4. **Idle release for a *seated* room** ("everyone idle for an hour") — a
   different rule with a different UX (a warning, a grace period); do not
   overload this one.