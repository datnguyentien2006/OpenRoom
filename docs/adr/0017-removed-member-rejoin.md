# ADR-0017 — A removed member may not rejoin; removal is for the meeting's lifetime

**Status:** accepted as the default decision (2026-11-18); **not yet implemented** — see
"Current behaviour" below
**Decision owner:** the operator (Phase 2a review, item 5)
**Related:** ADR-0015 (capacity fixed at creation), ADR-0016 (a seat is the
membership), `crates/zoom-domain/src/room.rs` (`Room::remove`).

## Context

Removal (`POST /api/rooms/{id}/remove`) exists so a host can eject a disruptive
participant. The moderation UI presents it as an ejection — the removed member
lands on the lobby and is told why — and users reasonably expect the removal to
hold. But a removed member still has a registered account and may know the
room id and passcode (many rooms share the link in-band), so without extra
state, `join` cannot distinguish "a newcomer" from "the member the host
removed".

## Decision

**A removed member may not rejoin the meeting they were removed from, unless
the host explicitly allows it.** Removal is for the meeting's lifetime, not a
one-time nudge. Concretely, once implemented:

- `Room::remove` records the removed user (a tombstone on the room, persisted
  with the room like every other seat fact).
- `Room::join` checks the tombstone after the lock check and refuses with a
  distinct error, so the UI can say "removed by the host" rather than the
  generic locked-room refusal. Refusal at the WS upgrade, like every join
  refusal.
- No "allow back" control ships until the tombstone does; the default is
  refuse, and any future allowance is an explicit host action, never an
  ambient default.

The tombstone dies with the room (a re-created room id space or a new meeting
is a clean slate). It is not a ban on the account: the user can join other
meetings, and the same user is welcome in the next meeting the same host opens.

## Current behaviour (the gap this ADR records)

Today `Room::remove` drops the participant (`participants.retain(...)`) and
records nothing: a removed member who rejoins gets a fresh guest seat exactly
like any newcomer, subject to the lock and the cap. The restart tests pin
re-attach for *seated* members only (ADR-0016); no test claims removal
survives a rejoin, because today it does not. Implementation is a small,
self-contained change (tombstone + join check + persistence round-trip + a
domain test and a moderation e2e case); it is deliberately not bundled into
this documentation change so the decision and the code land as separate,
reviewable steps.

## Consequences

**Good** — the moderation story is coherent: the remove button does what the
UI implies, and a locked room plus removal covers the "eject and keep out"
case without a separate ban feature.

**Costs / risks** — the tombstone is per-room state that outlives the seat,
so persistence gains a field (snapshot format change — the reader must accept
snapshots without it, since the deadline design already tolerates). A host who
removes in error needs the future "allow back" action; until it exists, the
workaround is ending the meeting and opening a new one.

## Revisit triggers

1. The "allow back in" host control (per-room allowance list) — the natural
   follow-up once the tombstone exists.
2. Cross-meeting bans (per-host account bans) — out of scope here; needs
   account-store support and is a policy decision, not a room fact.
