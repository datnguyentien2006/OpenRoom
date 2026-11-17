# ADR index

Numbers are stable identifiers, not an ordering of importance. `0009` keeps the
number used in the phase plan so cross-references there stay valid; the other two
were written when the decisions were made.

| ADR | Title | Status |
|---|---|---|
| [0001](0001-windows-code-signing.md) | Windows code signing | proposed |
| [0002](0002-desktop-shell-pwa-vs-tauri.md) | Desktop shell: Tauri vs installable PWA | proposed (PWA interim accepted) |
| [0009](0009-media-codec.md) | Media codec: H.264 + Opus, one codec per room | accepted (evidence: S1) |
| [0010](0010-media-plane-sharding.md) | Media plane: shard by subscriber, separate ingest | proposed (evidence: S5) |
| [0012](0012-tls-dev-ca.md) | TLS for the dev deployment: local mkcert CA, key outside the repo | accepted (dev only) |

Evidence: the SFU numbers behind 0009 are in
[`../perf/s1-sfu-spike.md`](../perf/s1-sfu-spike.md); the per-packet cost and the
single-thread ceiling behind 0010 are in
[`../perf/s5-simulcast.md`](../perf/s5-simulcast.md); the Windows-launch finding
behind the 0001/0002 proposals is in
[`../perf/w0-preflight.md`](../perf/w0-preflight.md).