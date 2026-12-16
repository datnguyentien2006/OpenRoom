# ADR-0017 — A removed member may not rejoin; removal is for the meeting's lifetime

**Status:** accepted and implemented (2026-11-18)
**Decision owner:** the operator (Phase 2a review, item 5)
**Related:** ADR-0015 (capacity fixed at creation), ADR-0016 (a seat is the
membership), `crates/openroom-domain/src/room.rs` (`Room::remove`,
`Room::allow_back`).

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

## Implementation and evidence

`Room::remove` seats the tombstone (`removed: Vec<Removal>` on the room, each
entry carrying the removed participant's public id **and their credential
digest**; persisted with the room like every other seat fact); `Room::join`
checks it immediately after the re-attach branch and before the lock, passcode
and cap checks, so no other admission rule re-admits the user. `Room::allow_back`
is host-only (the `may_moderate` matrix reasons about seated targets, which the
removed user is not) and clears the entry. `POST /api/rooms/{id}/allow-back` is
the host control; the UI does not surface it yet — the roster has no view of
removed members, so it is an API control until one exists.

### Amendment after ADR-0019: the tombstone is per credential

ADR-0019 removed accounts from the default deployment, so there is no user
identity to key a removal by. The tombstone is keyed by the **credential digest**
(the same digest the store already holds for the seat), with the public id kept
for the allow-back call. The consequence, stated plainly and pinned by a test:

> In anonymous mode a removal refuses **the credential that was removed**. A
> client that discards its token and joins again is a new participant and is
> admitted (unless the room is also locked or password-protected).

So removal is not a ban in anonymous mode. It is exactly what the room can
enforce without identity, and it is on `docs/before-public.md` as an item that a
public deployment must decide about (accounts, or a host-held ban list keyed by
something the client cannot mint). The test that pins the limit is
`openroom-domain::room::tests::a_tombstone_is_a_credential_digest_so_a_new_token_is_a_new_person`.

| rule | test |
|---|---|
| remove then rejoin is refused (`Removed`), allow-back re-admits as a fresh guest | `openroom-domain::room::tests::a_removed_member_cannot_rejoin_until_allowed_back` |
| allow-back is host-only; unknown targets are an input error | `openroom-domain::room::tests::allow_back_is_host_only_and_names_unknown_targets` |
| refusal holds on the WS/HTTP join path, newcomers unaffected, allow-back readmits | `openroom-http::tests::smoke::moderation_is_enforced_over_http_and_fans_out` (ADR-0017 section) |
| the tombstone is a credential digest: a fresh token is a new person (the anonymous-mode limit, ADR-0019 amendment) | `openroom-domain::room::tests::a_tombstone_is_a_credential_digest_so_a_new_token_is_a_new_person` |
| refusal survives a real-process restart; allow-back after it | `openroomd::tests::restart::a_removal_survives_a_restart_until_the_host_allows_back` |
| a removed publisher's media session is torn down, nothing forwarded | `openroom-media::tests::enforcement::a_removed_publisher_session_is_torn_down_and_forwarding_stops` (the HTTP remove handler calls the same `drop_label`) |
| old stores without the field load as "no removals" | `#[serde(default)]` on `WireRoom::removed` |

**Good** — the moderation story is coherent: the remove button does what the UI
implies, and a locked room plus removal covers the "eject and keep out" case
without a separate ban feature.

**Costs / risks** — the tombstone is per-room state that outlives the seat, so
the snapshot gained a field (defaulting keeps pre-2a stores loadable). A host
who removes in error has no UI for allow-back yet; the workaround is the API
call or ending the meeting. A removed member's rejoin attempt fails at the WS
handshake, which the browser cannot show a distinct reason for — the lobby
surfaces a generic connect failure, not "removed by the host".

## Revisit triggers

1. The "allow back in" host control (per-room allowance list) — the natural
   follow-up once the tombstone exists.
2. Cross-meeting bans (per-host account bans) — out of scope here; needs
   account-store support and is a policy decision, not a room fact.
