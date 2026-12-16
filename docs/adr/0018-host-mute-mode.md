# ADR-0018 — A host mute is per-meeting: allow self-unmute by default, strict on request

**Status:** accepted and implemented (2026-11-18)
**Decision owner:** the operator (Phase 2a review, item 2)
**Related:** ADR-0015 (capacity fixed at creation), ADR-0016 (a seat is the
membership; "only leaving resets it"), `crates/openroom-domain/src/room.rs`
(`MuteMode`, `Room::set_media_state`), `crates/openroom-http/src/ws.rs` (the gate
sync), `crates/openroom-media/tests/enforcement.rs` (the RTP proof),
`web/src/screens/room.ts` (the control).

**Landed:** the strict release route is `dcee6de` ("the way out of a strict
mute"); the consent semantics this page states — a release hands back the
*control* and never opens the microphone — are `a92bd69`.

## Context

The host-mute enforcement shipped with one rule: a host mute forces the
participant's mic down, their own `media_state` update cannot raise it, and
only leaving the room (or the host unmuting) resets it. The rule is enforced in
two layers — the roster state refuses the claim, and the SFU drops the muted
publisher's audio whether or not the client complies.

That is one product reading of a host mute, not the only one. In the other,
the host's mute is a starting point: it silences everyone at once, but a
participant may take their own mic back. Typical meeting apps use the second.
Both are real behaviours, and the difference is visible to the participant: in
the first the mic control is not theirs until the host releases it; in the
second it is.

The bug this ADR closes was the collision of the two readings inside one
client. Under the strict rule, a participant who clicked their own mic button
saw the mute bounce straight back — a control that appears to work, does
nothing, and explains nothing. The server was right; the client was offering an
action the room would not honour.

## Decision

**The room records which reading it runs under, fixed at creation; allow is the
default and strict is the opt-in; the client renders the control the room
actually honours.**

- `MuteMode::Allow` (**the default**): the host's `mute` still reports the mic
  down and still gates the audio at the SFU. The participant's own unmute is
  **accepted** and clears `host_muted`, so the SFU gate — which follows the mic
  flag (`mic_muted`) — opens with it: the release is real at the media plane,
  not just on the roster.
- `MuteMode::Strict` (opt-in): the enforcement rule above, unchanged. The
  domain forces `mic_muted = true` on the participant's own `media_state`
  update while `host_muted` is set, and `host_muted` survives the participant's
  own unmute — it ends when they leave/rejoin **or when the host releases it**
  (`POST /api/rooms/{room_id}/release`, the mirror of `/mute`: same permission
  matrix). The release clears **only** `host_muted`: the mic stays down and the
  participant unmutes themselves. A host action may silence a participant, but
  it must **not** open their microphone for them — the far end must not start
  hearing someone the instant a host clicks, and no room setting authorises a
  forced remote unmute. Clearing `host_muted` is exactly what lets the
  participant's own later self-unmute through again. The web roster renders the
  release as the row's control, labelled `Allow {name} to speak`, so a strict
  mute is not a dead end.
- The mode is **fixed at creation** (like the cap, ADR-0015) and persisted with
  the room, so a server configuration change cannot change the meaning of a
  mute mid-meeting, and a restart resumes the policy the meeting started with.
- The mode is chosen in `POST /api/rooms` (`"mute_mode": "allow" | "strict"`;
  absent or `""` is allow; anything else is a 400, not a silent default). The
  create screen does not expose it yet; strict is reachable through the API
  until it does, the same stance as ADR-0017's allow-back.
- A store written before the field existed loads as `strict`: a migration
  rule, not the product default — those rooms ran under the strict rule, and a
  restart must not silently give their participants a power they did not have.
  See *Two defaults, deliberately different* below; the create-body default
  (allow) and the store default (strict) are two rules, not one.
- The client is told the mode on `joined` and, per participant, whether the mic
  is down because a host forced it (`host_muted` on roster entries and on the
  `media_state` fan-out). In **strict** mode a host-muted participant's mic
  control is disabled and labelled "Muted by host" rather than bouncing; in
  **allow** mode the control stays live and the unmute goes through. A seat
  that rejoins already host-muted forces its local track down before its first
  state send, so a restart cannot auto-unmute the seat it restored.

## Two defaults, deliberately different

The two "no mode given" cases sit on different layers and answer different
questions. They are intentionally **not** the same value:

| Case | Result | Why |
|---|---|---|
| `POST /api/rooms` body with no `mute_mode` | **allow** | This is a *creation*: the product default, the rule a new meeting starts under (ADR-0018). |
| Stored room snapshot with no `mute_mode` field | **strict** | This is a *migration*: the room already existed and ran under the strict rule (the only rule before this ADR). Reading it as allow would hand its participants a power they never had, mid-meeting, because of a server upgrade. |

So "absent means allow" is true only of the request body; "absent means strict"
is true only of an old store. Neither is a fallback for the other, and neither
is a generic default: `MuteMode::default()` is `Allow`, and the store parser
decides `""`/`absent` → `Strict` on its own.

## Evidence

| rule | test |
|---|---|
| allow is the default (`MuteMode::default`) | `openroom-domain::room::tests::allow_is_the_default_mute_mode` |
| **create body without `mute_mode` ⇒ allow** | `openroom-http::api::tests::a_create_without_mute_mode_makes_an_allow_room` |
| allow mode accepts the guest's unmute and clears `host_muted`; the host may mute again | `openroom-domain::room::tests::an_allow_mode_room_accepts_the_participants_own_unmute` |
| strict still refuses the guest's own claim | `openroom-domain::room::tests::a_host_mute_survives_the_participants_own_media_update` |
| the mode survives the snapshot | `openroom-domain::room::tests::the_mute_mode_round_trips_through_the_snapshot` |
| the mode survives a store restart; a store without the field keeps strict | `openroom-app::rooms::tests::the_mute_mode_survives_a_restart_and_legacy_stores_keep_strict` |
| **stored snapshot without `mute_mode` ⇒ strict** | `openroom-app::rooms::tests::the_mute_mode_survives_a_restart_and_legacy_stores_keep_strict` (second half: a pre-2a JSON document loads as `Strict`) |
| unknown create body value is 400; the **default** room: mute → guest's own unmute accepted, both windows hear `mic_muted: false` and `host_muted: false`; `state` reports the mode | `openroom-http::tests::smoke::an_allow_mode_room_lets_the_guest_take_their_mic_back` |
| strict room: fan-out carries `host_muted: true` and the claim cannot clear it; `joined` says `strict` | `openroom-http::tests::smoke::moderation_is_enforced_over_http_and_fans_out` |
| strict at the media plane: audio not forwarded even though the publisher keeps sending | `openroom-media::tests::enforcement::a_host_muted_publisher_audio_is_dropped_at_the_sfu` |
| allow at the media plane: releasing the gate after the self-unmute forwards audio again, same session | `openroom-media::tests::enforcement::releasing_the_gate_after_a_self_unmute_forwards_audio_again` |
| strict UI: the muted guest's control is disabled and reads "Muted by host" | `web/e2e/moderation.spec.ts` — "the host mutes a guest..." (strict room) |
| allow UI: the default room's muted guest has a live control, his click releases the mute on both windows | `web/e2e/moderation.spec.ts` — "in the default (allow-mode) room..." |
| the host release route clears only the host flag, leaves the mic down for every window, then accepts the guest's own unmute, and keeps `mute`'s matrix (a guest is refused) | `openroom-http::tests::smoke::a_strict_room_and_the_host_release_route_let_the_guest_speak_again` |
| the release's domain rule and its permission matrix | `openroom-domain::room::tests::the_host_can_release_a_mute_and_the_permission_matrix_still_applies` |
| the client leaves the mic down on a host release; only the participant's own unmute opens it | `openroom-client-media::mic::tests::a_host_release_never_opens_a_microphone_the_participant_did_not_open` |
| strict UI: the row becomes the release (`Allow {name} to speak`), the guest is left muted, and his own unmute is what speaks | `web/e2e/moderation.spec.ts` — "the host releases a mute in a strict room..." |
| `joined` and the roster carry `mute_mode` / `host_muted` | `openroom-app::hub::tests::messages_serialize_json` |

## Consequences

**Good** — the default matches what people expect from a meeting app: a host
mute silences the room, and anyone may take their mic back. Strict is there for
the meetings that need the enforcement reading, and it no longer looks broken:
the control states the rule instead of contradicting it. The SFU gate follows
the mic flag (`mic_muted`), so it is the participant's own unmute — the only
thing that may open their microphone — that reopens it; the host's release
restores their control and stops there.

**Costs / risks** — two modes mean two behaviours to test and to explain, and
the choice is invisible in the create screen while it is API-only; that is the
first follow-up. `host_muted` is now on every roster entry, a wire change:
clients that do not read it are unaffected (additive), but the field is part of
the contract from here. A legacy store keeps strict, so a room created before
this change does not gain the default on restart; that is deliberate and
recorded above.

## Revisit triggers

1. A per-meeting control on the create screen ("participants may unmute
   themselves", default on) — the API is already the seam; the screen needs the
   checkbox and one form field.
2. Host-controlled switching mid-meeting — deliberately not supported: the
   mode is fixed at creation so a mute cannot change meaning while people are
   under it. If product asks for it, that is a new decision, not a flag flip.
3. A "mute all" that is advisory even in strict mode — a third reading, and a
   different control; do not overload this one.