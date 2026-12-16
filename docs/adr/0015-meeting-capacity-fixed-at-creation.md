# ADR-0015 — Meeting capacity is a property of the meeting, fixed at creation

**Status:** accepted (2026-11-18)
**Decision owner:** the operator (directed in the Phase 2a review)
**Supersedes:** the join-time reading of capacity in the first Phase 2a
implementation (`capacity_comes_from_the_callers_limits`,
`the_entitlement_add_on_admits_the_101st`), which this ADR replaces; both tests
were rewritten and the change is logged in their replacements.
**Related:** ADR-0011 (where the rule lives: openroom-domain), Phase 2a
(architecture §10).

## Context

The first Phase 2a implementation read the seat cap from the **joiner's** plan
on every join, and a test asserted exactly that: in one room, a 2-seat-plan
joiner was refused while a larger-plan joiner was admitted. That is wrong in
the other direction than a mere tuning mistake — it makes the room's size
depend on who is knocking.

Three concrete failures fall out of the join-time rule:

1. **The seat past the cap is admitted or refused based on *their own* plan.** A
   default meeting (host on the shipped plan, 20 seats) grows past its product
   cap the moment a larger-plan holder walks in. The host bought nothing; the
   cap was the product's promise about *this meeting*.
2. **Refusal is arbitrary from the joiner's view.** The same person succeeds,
   fails, or succeeds again depending on nothing they did — their plan never
   changed.
3. **The cap is not predictable.** Nobody — host, joiner, or the `/state`
   reader — can say what a room's capacity is, because it is whatever the
   last joiner's plan said.

The deadline had already been fixed at creation from the creator's plan for
the same kind of reason. Capacity is the same class of fact.

## Decision

**The seat cap is fixed at room creation from the creator's (host's) plan and
is never recomputed.** `Room::create` stores `cap` from the host's
`max_room_participants`; `Room::join` does not receive limits at all — the
parameter is removed from the domain and from `RoomService::join`, so no
adapter can leak a joiner's plan back in. The joiner's plan plays no part in
admission, exactly as it plays no part in the deadline.

Enforcement points:

- **Domain:** `Room` owns `cap`; `join` checks against `self.cap`; the
  snapshot carries it, and a store that loads a snapshot with `cap == 0` is
  refused as corrupt, not trusted.
- **Wire:** the room store JSON gains `cap`; the HTTP `/state` reader and the
  roster see a meeting whose size cannot drift.

### Host transfer

**The room keeps its cap when the host changes.** The cap belongs to the
meeting, not to whoever is currently host: transfer is a moderation act inside
an existing meeting, not a re-creation. A guest promoted to host with a larger
plan does not enlarge the room, and a host demoted after handing over does not
shrink it. Nothing in the code re-reads a plan after creation, so this holds
structurally; `host_transfer_keeps_the_meetings_cap` pins it anyway.

### Plan upgrades

Upgrading the host's plan affects **future** meetings. A running meeting keeps
the cap and deadline it was opened with, for the same reason the deadline does
not move mid-meeting: people planned around the room as it was announced.
A host who wants more seats creates the meeting on the add-on plan (or ends and
re-opens the room; the lobby flow is UI work, out of scope here).

## Evidence

Automated, no manual testing required:

| rule | test |
|---|---|
| free host ⇒ 101st refused even with a large joiner | `openroom-app::rooms::tests::a_free_hosts_room_refuses_the_101st_even_if_the_joiner_has_the_add_on` |
| host on the add-on ⇒ 101st admitted | `openroom-app::rooms::tests::a_host_with_the_add_on_opens_a_room_the_101st_can_enter` |
| free-plan guest joins a large room with seats spare | `openroom-app::rooms::tests::a_free_plan_guest_joins_a_large_room_while_seats_remain` |
| cap fixed at creation, joiner plan absent from the signature | `openroom-domain::room::tests::capacity_is_the_meetings_own_fixed_at_creation` |
| transfer keeps the cap | `openroom-domain::room::tests::host_transfer_keeps_the_meetings_cap` |
| corrupt store with `cap: 0` refused | `openroom-app::rooms::tests::a_corrupt_or_inconsistent_store_is_refused_not_trusted` |

The old tests were removed, not kept green: they asserted the reversed rule by
name as well as by content.

## Consequences

**Good** — a meeting's size is knowable at creation and stable for its life;
the entitlement add-on is a clean creation-time product decision; admission
has one fewer parameter to get wrong in every future adapter.

**Costs / risks** — a host whose plan is downgraded mid-meeting keeps the
larger room until the meeting ends (accepted: same as the deadline rule).
Enforcement of the add-on moves to the creation path — `create` must always
receive the *host's* current limits, which the HTTP layer already does
(`create_room` resolves `limits_for(&session.user)` of the creator).

## Revisit triggers

1. A product requirement asks for mid-meeting capacity changes (e.g. a paid
   upgrade applied live) — then the rule becomes "host may raise the cap,
   never lower it below the current occupancy", which needs a new action and
   permission, not a return to join-time caps.
2. Per-room overrides (a host buys capacity for one meeting) — that is a plan
   resolution change at creation, still creation-time.
