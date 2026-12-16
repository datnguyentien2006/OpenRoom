# ADR-0011 — Workspace layering: domain ← app ← adapters ← binaries

**Status:** accepted (2026-11-17; recorded from the implemented layering — the
crate docs already cite this number)
**Decision owner:** operator
**Supersedes:** none

## Context

The Phase-0 workspace was a single flat signalling stack (`legacy/`, nine crates,
no async runtime). Phase 1 added three things that flat shape could not carry
without policy leaking into transports: a real media plane (str0m, UDP,
DTLS/SRTP), an HTTP + WebSocket signalling surface (axum, tokio), and a browser
shell served by the same process. Left unconstrained, "may a user join this
room" ends up answered in a handler, and the answer differs between the
WebSocket and the HTTP path.

## Decision

The workspace is layered downward only:

```
binaries  →  adapters  →  app  →  domain
```

| Layer | Crates | May know about |
|---|---|---|
| domain | `openroom-domain` | nothing else in the tree — no tokio, no axum, no str0m, no sockets |
| app | `openroom-app` | `openroom-domain` |
| adapters | `openroom-http`, `openroom-media` | `openroom-app`, `openroom-domain`, and their own transport |
| binaries | `openroomd` | everything below it |

- **Every authorisation decision lives in `openroom-app` or `openroom-domain`.** The HTTP
  layer authenticates the session and delegates; it never decides policy. The
  WebSocket adapter and the media adapter both ask the same app service.
- **`openroom-media` owns transport, not policy.** Room membership and who may
  publish are app decisions; the SFU owns UDP, DTLS/SRTP, RTP forwarding and the
  layer policy measured in S5.
- **Phase 1 runs one media thread** (`shards = 1`). The sharded design in
  ADR-0010 is the scale-out path, and it is a change of process topology, not of
  this layering.
- **The SDP `advertise` address is configuration, not a guess.** ICE candidates
  handed to a browser must point where that browser can actually reach the media
  socket: the WSL eth0 address on the dev deployment, the public address in
  production. It is a required config key precisely because a wrong default
  would produce calls that signal fine and never carry media.

## Consequences

**Good**

- The domain is testable with no sockets, no runtime and no threads; it is the
  layer where the rules are, and it is the cheapest to test.
- Two adapters (HTTP/WS and media) cannot drift into contradicting each other on
  admission: they both call the same app service.
- A future transport (a native client, a different signalling protocol) is a new
  adapter, not a domain rewrite.

**Costs / risks**

- More crates and more plumbing than one flat workspace: a request crosses
  adapter → app → domain, and the types at each boundary have to be converted.
- The rule is social as well as mechanical: nothing stops an adapter from
  reaching around `openroom-app` into `openroom-domain` for a shortcut. Reviews are what
  hold the line, and `openroom-http`'s module docs restate it where it is easiest to
  break.
- `openroom-app` must stay transport-free, which sometimes means defining a
  transport-neutral error and mapping it per adapter instead of reusing an HTTP
  status.

## Revisit triggers

1. An adapter needs state the app layer cannot express without knowing the
   transport — that is the signal the boundary is in the wrong place.
2. Sharding (ADR-0010) lands and the media adapter needs to become a binary of
   its own, which changes the process picture but not the arrow.