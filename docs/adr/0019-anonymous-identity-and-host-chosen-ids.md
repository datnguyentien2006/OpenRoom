# ADR-0019 — Identity is a participant credential; the host chooses the room ID; anonymous by default

**Status:** accepted and implemented (2026-11-18)
**Decision owner:** the operator (Phase 2a, product review)
**Related:** ADR-0015 (capacity fixed at creation), ADR-0016 (a seat is the
membership), ADR-0017 (a removed member may not rejoin), ADR-0020 (deployment
limits), `crates/openroom-domain/src/participant.rs`,
`crates/openroom-domain/src/room.rs`, `crates/openroom-http/src/api.rs`,
`crates/openroom-http/src/ws.rs`, `crates/openroomd/src/main.rs` (`[meetings]`).

## Context

The first implementation was account-first, because the APK study found a
permission model and plans: register, log in, then create a meeting whose cap
and live-room quota come from your plan. That is one product, and it is not the
one people meet with. The studied app's front door is a meeting ID you were
given, joined by opening a link; an account is an upsell that gates recording,
longer meetings and administration, not the act of joining a call.

Two things followed from copying the account-first shape:

- **A room ID was server-minted**, which meant a host could not say the name of
  their own meeting, and a link could not be read aloud.
- **The room belonged to an account**, so every join had to resolve "who is
  this" through a session cookie — including the hundred people who were only
  ever going to be in that one call for twenty minutes.

The credential question underneath both: what is the durable fact that a token
proves? In the account model, a session proves an account. In a meeting, the
thing that must be proved is *the seat* — this socket belongs to the participant
the server admitted, and nobody else may claim to be them.

## Decision

**A participant is a credential pair minted when they join, the host chooses the
room ID, and the deployment's default identity mode is anonymous.**

### The credential pair

- `ParticipantId` is **public**: it is in the roster, on every fan-out, and in
  the DOM. It is 128 random bits, hex-encoded, so two participants cannot
  collide and an observer cannot guess the shape of the next one.
- `ParticipantToken` is **secret**: it is the proof of the seat. Same shape, so
  a token on the wire does not announce itself, but it is only ever sent to its
  owner and only ever presented to us.
- The store holds **only `TokenHash`** (SHA-256 of the token), never the token.
  A stolen room store is not a set of usable credentials.
- The **host role is carried by the credential**, not by the public id: the room
  records the host's token digest, and `may_moderate` compares digests. Knowing
  a host's public id proves nothing — that id is broadcast to the room.
- **Every join mints a fresh pair.** A client that presents a token is *not*
  logging in as a returning user except in the two places the room needs it:
  re-attaching a seat after a socket drop (ADR-0016) and the removal tombstone
  (ADR-0017). Otherwise the presented token is ignored and the stranger gets a
  new identity, which is exactly what an anonymous meeting means.
- Join is two steps: `POST /api/rooms/{id}/join` mints and returns the token;
  the socket then offers it as a `Sec-WebSocket-Protocol` value and `attach`
  seats it. The ticket between the steps is bound to its room, expires, is
  single-use, and lives only in memory — a fresh process has no tickets, so a
  client reconnects by joining again.

### The room ID

- The **host types the ID**. It is normalised to NFC, refused if it contains a
  format character (`Cf` — bidi overrides, zero-width), length-bounded in
  characters rather than bytes, and compared **exactly** after normalisation.
  The policy (lengths, allowed characters) comes from `[meetings.room_id]`;
  the domain owns the rules and the adapter only parses configuration.
- The ID is the product's namespace, so it is **refused when live**. A
  collision is a fact about two people, not a server bug: the room already
  there is never replaced, and the refusal says so. An *ended* room releases
  its ID (ADR-0020).

### The two modes

`[meetings] auth_mode = "anonymous" | "accounts"`; **anonymous is the default**
(absent or empty reads as anonymous; an unknown value is a startup error, not a
guess).

| | anonymous | accounts |
|---|---|---|
| `/api/register`, `/login`, `/logout`, `/me` | **404** — the surface does not exist | live |
| Create a room | anyone with a chosen ID | a logged-in session |
| Plan for a created room | the deployment's default plan | the creator's account plan |
| Live-room quota | not per-person; the deployment ceiling applies (ADR-0020) | the plan's cap per creator |
| Join | credential pair | credential pair — joining never needs an account |

Accounts are **kept compiled and tested** in anonymous mode: the code path is
the same service, only the routes are absent, so a deployment can turn them
back on without a rebuild.

## Evidence

| rule | test |
|---|---|
| a join mints a fresh id and a fresh secret; both are 128-bit hex | `openroom-app::rooms::tests::every_join_mints_a_fresh_id_and_a_fresh_secret` |
| the store holds the digest, never the token | `openroom-app::rooms::tests::the_hosts_credential_is_not_in_the_store_only_its_digest` |
| the host's public id is not a credential | `openroom-app::rooms::tests::the_hosts_public_id_is_not_a_credential` |
| the host role is the credential, not the public id | `openroom-domain::room::tests::the_host_role_is_the_credential_not_the_public_id` |
| a ticket is bound to the room it was issued for | `openroom-app::rooms::tests::a_ticket_is_bound_to_the_room_it_was_issued_for` |
| the socket credential is the offered subprotocol | `openroom-http::ws::tests::the_credential_is_the_offered_protocol_that_parses_as_a_token` |
| an ID is whatever the host typed (after NFC), and a live one is refused without touching the room | `openroom-app::rooms::tests::a_room_id_is_whatever_the_host_typed`, `a_taken_room_id_is_refused_and_the_room_behind_it_is_untouched` |
| the configured ID policy is enforced at creation | `openroom-http::tests::smoke::the_room_id_policy_is_enforced_at_creation` |
| anonymous mode has no account surface (404 on all four) | `openroom-http::tests::smoke::anonymous_mode_has_no_account_surface` |
| accounts mode still registers, logs in, and applies the creator's plan | `openroom-http::tests::smoke::accounts_mode_keeps_registration_login_and_the_creators_plan` |
| the full anonymous walk (create → join → socket → roster) over real HTTP/WS | `openroom-http::tests::smoke::a_room_is_created_joined_and_walked_over_http_and_ws` |
| a restart keeps the same seats, roles and deadlines | `openroomd::tests::restart::a_stop_and_restart_keeps_the_deadline_roles_and_lock` |

## Consequences

**Good** — the front door is the product's: a meeting ID and a link, no account
in the path. The room store is safe to persist because it holds digests. The
host's power is a credential fact, so a public roster cannot be used to
impersonate anyone. Accounts can return as a deployment switch rather than a
rewrite.

**Costs / risks**

- **The token is a bearer secret with no recovery.** Clearing site data loses
  the seat; there is no "email me a link". That is correct for anonymous
  meetings and must be said in the UI rather than papered over.
- **Removal is per-credential in anonymous mode** (ADR-0017). A removed person
  who throws their token away joins as someone new. Bans need accounts; this is
  on `docs/before-public.md` rather than hidden.
- **No abuse controls that need identity**: no reporting a participant, no
  cross-meeting ban, no "who was in this meeting" audit. Those are account
  features and are deliberately absent, not forgotten.
- **A link carries admission.** An anonymous room's protection is the ID's
  unguessability plus an optional passcode; the ID policy bounds what can be
  typed, not what can be found. The passcode check is uniform on purpose (see
  ADR-0020's rate limit; "no such room" and "wrong password" are one refusal).

## Revisit triggers

1. **Accounts by default** for a hosted product, if administration, recording
   or billing is sold — the mode is already a config value.
2. **Signed join links** (an HMAC over room id + expiry) if ids must be
   shareable in public channels without a passcode.
3. **Persistent identity for a returning participant** ("same person on a
   second device") — needs a decision on what proves continuity; today the
   credential is per join.