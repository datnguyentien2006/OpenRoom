# ADR-0018 — A host mute is strict by default, and the mode is the meeting's

**Status:** accepted and implemented (2026-11-18)
**Decision owner:** the operator (Phase 2a review, item 2)
**Related:** ADR-0015 (capacity fixed at creation), ADR-0016 (a seat is the
membership; "only leaving resets it"), `crates/zoom-domain/src/room.rs`
(`MuteMode`, `Room::set_media_state`), `crates/zoom-http/src/ws.rs` (the gate
sync), `web/src/screens/room.ts` (the control).

## Context

The host-mute enforcement shipped with one rule: a host mute forces the
participant's mic down, their own `media_state` update cannot raise it, and
only leaving the room (or the host unmuting) resets it. The rule is enforced in
two layers — the roster state refuses the claim, and the SFU drops the muted
publisher's audio whether or not the client complies.

That is one product reading of a host mute, not the only one. In the other,
the host's mute is a starting point: it silences everyone at once, but a
participant may take their own mic back. Both are real meeting behaviours, and
the difference is visible to the participant: in the first the mic control is
not theirs until the host releases it; in the second it is.

The bug this ADR closes was the collision of the two readings inside one
client. Under the strict rule, a participant who clicked their own mic button
saw the mute bounce straight back — a control that appears to work, does
nothing, and explains nothing. The server was right; the client was offering an
action the room would not honour.

## Decision

**The room records which reading it runs under, fixed at creation, and the
client renders the control the room actually honours.**

- `MuteMode::Strict` (the default) is the existing rule, unchanged: the domain
  forces `mic_muted = true` on the participant's own `media_state` update while
  `host_muted` is set, and `host_muted` survives until leave/rejoin.
- `MuteMode::Allow`: the host's `mute` still reports the mic down and still
  gates the audio at the SFU. The participant's own unmute is **accepted** and
  clears `host_muted` — which is the flag the SFU gate follows — so the release
  is real at the media plane, not just on the roster.
- The mode is **fixed at creation** (like the cap, ADR-0015) and persisted with
  the room, so a server configuration change cannot change the meaning of a
  mute mid-meeting, and a restart resumes the policy the meeting started with.
  Pre-2a stores have no field and load as `Strict` — the rule those rooms ran
  under when they were written.
- The mode is chosen in `POST /api/rooms` (`"mute_mode": "strict" | "allow"`,
  default strict; anything else is a 400, not a silent default). The create
  screen does not expose it yet; the field is an API control until it does, the
  same stance as ADR-0017's allow-back.
- The client is told the mode on `joined` and, per participant, whether the mic
  is down because a host forced it (`host_muted` on roster entries and on the
  `media_state` fan-out). In **strict** mode a host-muted participant's mic
  control is disabled and labelled "Muted by host" rather than bouncing; in
  **allow** mode the control stays live and the unmute goes through. A seat
  that rejoins already host-muted forces its local track down before its first
  state send, so a restart cannot auto-unmute the seat it restored.

## Evidence

| rule | test |
|---|---|
| strict is the default; a 4-argument caller is unchanged | `zoom-domain::room::tests::strict_is_the_default_mute_mode` |
| allow mode accepts the guest's unmute and clears `host_muted`; the host may mute again | `zoom-domain::room::tests::an_allow_mode_room_accepts_the_participants_own_unmute` |
| strict still refuses the guest's own claim (unchanged) | `zoom-domain::room::tests::a_host_mute_survives_the_participants_own_media_update` |
| the mode survives the snapshot | `zoom-domain::room::tests::the_mute_mode_round_trips_through_the_snapshot` |
| the mode survives a store restart; a store without the field is strict | `zoom-app::rooms::tests::the_mute_mode_survives_a_restart_and_defaults_to_strict` |
| unknown create body value is 400; allow room: mute → guest's own unmute accepted, both windows hear `mic_muted: false` and `host_muted: false`; `state` reports the mode | `zoom-http::tests::smoke::an_allow_mode_room_lets_the_guest_take_their_mic_back` |
| strict room: fan-out carries `host_muted: true` and the claim cannot clear it | `zoom-http::tests::smoke::moderation_is_enforced_over_http_and_fans_out` |
| strict UI: the muted guest's control is disabled and reads "Muted by host" | `web/e2e/moderation.spec.ts` — "the host mutes a guest..." |
| allow UI: the muted guest's control is live, his click releases the mute on both windows | `web/e2e/moderation.spec.ts` — "in an allow-mode room..." |
| `joined` and the roster carry `mute_mode` / `host_muted` | `zoom-app::hub::tests::messages_serialize_json` |

## Consequences

**Good** — the strict rule stops looking broken: the control states the rule
instead of contradicting it. The allow reading is a first-class policy rather
than a client-side fiction, and its release is enforced at the media plane
because the gate follows `host_muted`, not the mic flag.

**Costs / risks** — two modes mean two behaviours to test and to explain; the
default was kept strict because changing what a mute means for existing
deployments is a product decision, not a bug fix. The mode is per-room but has
no creation-screen control yet, so in this phase it is reachable through the
API and the specs. `host_muted` is now on every roster entry, which is a wire
change: clients that do not read it are unaffected (it is additive), but the
field is part of the contract from here.

## Revisit triggers

1. A per-meeting control on the create screen ("participants may unmute
   themselves") — the API is already the seam; the screen needs the checkbox
   and one form field.
2. Host-controlled switching mid-meeting — deliberately not supported: the
   mode is fixed at creation so a mute cannot change meaning while people are
   under it. If product asks for it, that is a new decision, not a flag flip.
3. A "mute all" that is advisory even in strict mode — a third reading, and a
   different control; do not overload this one.