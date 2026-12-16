# ADR-0016 — A seat is the membership: crash restarts re-attach, leaves give up

**Status:** accepted (2026-11-18)
**Decision owner:** the operator (Phase 2a review, item 3)
**Related:** ADR-0015 (capacity and deadline fixed at creation), ADR-0011
(where the rule lives: openroom-domain), `crates/openroomd/tests/restart.rs` (the proof).

## Context

The restart requirement is real: openroomd runs as one process, and a stop must
not end every meeting it hosted. The room store (deadline, lock, cap, members'
seats) is persisted and reloaded — but persistence alone was not enough.
Restoring a room whose members are all *seated* hit a wall in the domain:

- `Room::join` refused an already-seated user with `AlreadyJoined`, and the
  WS adapter maps every join refusal to a forbidden upgrade. After a restart,
  every member's socket is dead (the process died under them), so every
  member's first act on the restarted server is a WS join — and every one was
  refused. The store kept the seats and the roles; the members just could not
  reach them.
- Conversely, a *graceful* disconnect was already defined as a leave
  (`ws.rs`: "disconnection = leave"), and a leave removes the seat. So the
  question is which fact the seat represents.

## Decision

**The seat is the membership; the socket is only a view onto it.**

- `Room::join` for an already-seated user **re-attaches** to the existing
  seat and returns it untouched: role, media state, `host_muted` and
  `joined_at` are whatever the store had. It is not a duplicate seat, not an
  error, and not a fresh join — the lock check below it is about *new*
  people, and a seated member is not new. The re-attached member's plan is
  as irrelevant as any joiner's (ADR-0015).
- A **leave still gives the seat up.** A graceful disconnect runs the leave
  path, and a member who left and came back gets a fresh guest seat — the
  appointment and the host mute ended with the leave, which is the same rule
  the host-mute enforcement already states ("only leaving resets it").
  Re-attach therefore only happens when the seat outlived the socket: a
  crashed-and-restarted server, or a second view onto the same seat (a second
  tab takes over the seat's hub registration — the newest socket wins).

The deadline needed no new mechanism: `[meetings] rooms` already carries it,
and the restart proof jumps past it with `[meetings] clock_offset_secs`, a
config-set offset applied to the one clock every deadline read goes through
(`openroom-http::clock`). It is a test instrument, not a feature, and it is gated
as one: a nonzero offset is refused at start unless the process carries
`OPENROOMD_TEST_CLOCK=1`, and an accepted offset logs a loud warning naming the
shift. The key is deliberately absent from `openroomd.toml.example`. On the
restarted process's first tick, a room whose deadline the downtime outlived
is ended with reason `expired` — the server's decision, recorded identically
to a live expiry.

Supporting surface: `GET /api/rooms/{id}/roster` — member-gated, returns the
seated members and their roles. A reconnecting client needs who is in and
with what role without replaying WS frames; the restart proof uses it as the
member-readable role surface.

## Evidence

| rule | test |
|---|---|
| stop + restart keeps deadline (byte-identical), lock, roles | `openroomd::tests::restart::a_stop_and_restart_keeps_the_deadline_roles_and_lock` |
| re-attach over real WS hands back the persisted seat | same test (WS phase) |
| downtime past the deadline ends the room, `ended_by: "expired"` | `openroomd::tests::restart::a_downtime_that_outlives_the_deadline_ends_the_room` |
| join into an ended room refused at the upgrade | same test (final assertion) |
| re-attach preserves role / host-mute / media / `joined_at`, no dupe seat | `openroom-domain::room::tests::join_twice_re_attaches_to_the_untouched_seat` |
| leave then join is a fresh guest seat | `openroom-domain::room::tests::a_re_join_after_leave_is_a_fresh_guest_seat` |
| a nonzero clock offset is refused without `OPENROOMD_TEST_CLOCK=1`, and installed with it | `openroomd::tests::restart::a_nonzero_clock_offset_without_the_test_flag_is_refused`, `openroom-http::clock::tests` |

Both openroomd tests run the real binary (`CARGO_BIN_EXE_openroomd`) against real
HTTP and WS — no in-process router shortcuts.

## Consequences

**Good** — crash recovery is a property the deployment can prove, not a
store-format claim; the co-host appointment a host made survives the server
dying under the meeting; a second tab is a harmless takeover instead of an
error.

**Costs / risks** — a re-attach broadcasts `peer_joined` for a member already
on the roster; clients upsert by `user_id`, so this is a no-op render.
`AlreadyJoined` is now unreachable from `join` and remains in the error enum
only as a wire-stability placeholder. A socket that dies without a graceful
close while the server *keeps running* (network drop, not a crash) still
runs the leave path — seat gone, re-join as guest. If crashes and network
drops should behave the same, the leave needs a grace window; that is a
deliberate future change, not this ADR.

## Revisit triggers

1. Reconnect grace windows (seat survives a dropped connection for N seconds)
   — mobile clients will ask for this; it replaces "disconnect = leave" with
   a sweeper, and re-attach becomes the common path rather than the crash
   path.
2. Multi-device seats (one user, two live views, both receiving) — the hub's
   one-channel-per-member registration is the current limit.
