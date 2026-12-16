# ADR-0012 — TLS for the Phase-1 dev deployment: local mkcert CA, key outside the repo

**Status:** accepted (dev machine only) · evidence: `docs/perf/p1-gate.md`, gate 1/3

## Context

The session cookie is issued `Secure; HttpOnly; SameSite=Lax`
(`openroom-http/src/api.rs`, `session_cookie`). `Secure` is unconditional and
deliberately so: a cookie that also works over plain HTTP is one request away
from being sent in clear text.

That has a consequence browsers enforce for us: on `http://` the cookie is only
stored when the origin is a *potentially trustworthy* one — `localhost`,
`127.0.0.1`, `[::1]`. Any other origin (`http://192.168.100.189:8080`, the WSL
eth0 address, a LAN name) silently discards `Set-Cookie`. Login then looks like
it worked (the 200 arrives, the UI moves on) and the very next call is a 401.

Phase 1 needs two things at once:

1. a real origin that is not loopback, because the media plane already
   advertises the WSL eth0 address in SDP answers (ADR-0011 notes) and the
   second-device path will need a LAN-visible origin;
2. a working session there, which means TLS.

## Decision

**Terminate TLS in `openroomd`, with a certificate from a local mkcert CA. Dev
machine only. The CA key and the leaf key never enter the repository.**

- The `[tls]` section of `openroomd.toml` is optional and takes `cert` + `key` PEM
  paths. Present → HTTPS + WSS on `http.listen`. Absent → plain HTTP, and if the
  listen address is not loopback `openroomd` logs a warning that the `Secure` cookie
  will not be stored on a non-loopback origin. Missing or mismatched PEM pairs
  fail at startup, not on the first handshake.
- TLS stack: `rustls` via `axum-server` with the **ring** provider — no openssl,
  no cmake, no `aws-lc-sys` in the build.
- Certificates are generated **outside the repo**, under
  `%LOCALAPPDATA%\mkcert\openroom\`, with SANs for the WSL eth0 address,
  `localhost`, `127.0.0.1`, `::1`:

  ```
  mkcert -cert-file "$env:LOCALAPPDATA\mkcert\openroom\dev.pem" `
         -key-file  "$env:LOCALAPPDATA\mkcert\openroom\dev-key.pem" `
         172.19.217.76 localhost 127.0.0.1 ::1
  ```

- The gate entry point (`scripts/e2e.ps1 -Tls`) writes the ephemeral config that
  points at those paths, in `%TEMP%`. `.gitignore` is irrelevant here: nothing
  key-shaped is ever written inside the tree.

## Trust: why the browser accepts the certificate

`mkcert -install` needs an elevated prompt to write the machine root store, and
this dev session is non-interactive. Installing the CA into the **current user**
store programmatically is also gated behind a Windows consent dialog that cannot
be answered from a script. Two consequences, both recorded rather than papered
over:

1. **The CA is not in the Windows trust store right now.** The certificate
   exists and is used, but a normal browsing session would still call it
   untrusted. Running `mkcert -install` once, elevated, from your own session
   fixes that permanently (it is the documented, intended step).
2. The automated gate therefore pins the **dev certificate's public key** with
   Chrome's `--ignore-certificate-errors-spki-list=<base64 sha256 of SPKI>`
   (`scripts/spki.sh`), not with a blanket `--ignore-certificate-errors`. The
   allowlist contains exactly one key we minted; every other certificate error
   still fails the run.

This is a dev convenience, not a production trust story: production gets a
public CA (or ACME), HSTS, and rotation (ADR-0001 packaging work).

## What the gate proves (and what it does not)

Proved, over `https://<wsl-eth0>:8443` — a non-loopback origin — with real
Chrome:

- register + `Set-Cookie` stored by the browser, `Secure`, `HttpOnly`,
  `SameSite=Lax`;
- `GET /api/me` returns 200 with the right user id: the cookie round-trips;
- `document.cookie` cannot see the token;
- the signalling socket upgraded over `wss://` on the same origin (roster
  arrives), and the full two-person media path plus the rid-switch drill pass
  over TLS.

And, measured on the same address over **plain HTTP** (`scripts/e2e.ps1 -Lan`,
`web/e2e/http-cookie.spec.ts`): register still returns 200, the browser stores no
`or_session` cookie at all, and `GET /api/me` is 401 — the failure this ADR
exists to remove. Results: `docs/perf/p1-gate.md`.

Not proved / not implemented: HTTP→HTTPS redirect, HSTS headers, OCSP stapling,
certificate rotation, and any trust installation on your behalf. No client
certificates; auth stays cookie + password (Argon2id).

## Consequences

- Two deployment shapes, one binary: plain HTTP for loopback-only dev, TLS
  whenever anything but loopback must be reached. The mode is visible in the
  config file, not hidden behind a flag.
- `openroomd` now carries a real TLS stack. Licence surface: rustls/ring are
  ISC/MIT/Apache-2.0 — inside the `deny.toml` allowlist (checked by `cargo
  deny`).
- The `Secure` cookie stays unconditional. There is no "insecure cookie" switch
  to accidentally ship.