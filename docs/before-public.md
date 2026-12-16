# Before this repository is ever shared or made public

A pre-publication review list, not a legal opinion. Each item names what is
there, why it is a question, and what the decision is. Nothing here blocks
current work: the repository is private and this file is the record of what
must change first. Keep it current — if a new artefact of the same kind lands,
it belongs on this list.

Written 2026-11-18, when the repository first went to a private remote.

## 1. Third-party binaries and extracted content — must never be committed

| What | Where | State |
|---|---|---|
| The studied app's APKs (3 files, ~286 MB) | `Zoom-APK/` | Untracked, `.gitignore` line 23. On disk only. |
| Any decoded / decompiled output (`*.dex`, smali, `jadx` trees) | nowhere | None in the tree and none ever committed (history scan clean). |

This is the one hard rule already in place and enforced by ignore patterns.
It must stay that way: the APKs are evidence for the study, not product, and
redistributing a third-party binary is not ours to do.

## 2. The evidence ledgers — metadata about a third-party app

| What | Where | Size |
|---|---|---|
| APK study ledger, 38 records (28 under `evidence/`) | `zoom.cany/` | One 2.2 MB record: `core_archive_show`, a 9,604-entry index of `base.apk` (paths, sizes, hashes — no file bytes) |
| UI study ledger | `openroom-ui.cany/` | 34 files incl. `ui-study-evidence.json` |
| Write-up of the APK study | `docs/craft-anything-report.md` | Prose + evidence ids |

These are analysis metadata, not copies of the app: class names, counts,
signatures, resource names, hashes. That does not make them automatically
publishable — they describe an unnamed third party's product in detail, and
the 9,604-entry archive index is a full file listing of their APK.

**Decision needed:** keep, redact (drop `core_archive_show` and any listing
that reconstructs the archive), or remove both ledgers and the write-up from
the public history. Removing history that is already pushed means a rewrite —
an explicit decision, not a cleanup.

## 3. Zoom-internal identifiers in the documentation

| File | What it carries |
|---|---|
| `docs/architecture.md` | `us.zoom.videomeetings` version, `com.zipow.*` / `us.zoom.*` class counts, evidence ids |
| `docs/craft-anything-report.md` | The same, at length: class names such as `us.zoom.component.businessline.meeting.ZmMeetingService`, manifest components, permission list |
| `docs/ui/apk-ui-study.md` | Abstract screen/state study of the studied app; the input to this UI |
| `docs/project-memory.md` | The agent memory document: the studied app's package name and version, local paths (`C:\craft-anything`, `Zoom-APK/`), the private remote URL, and the HTTP route inventory |

**Decision needed:** for a public repository, these read as a map of someone
else's internals. The clean-room claim in `docs/ui/clean-room-audit.md`
covers *code copying*; it does not answer whether publishing an internal class
inventory is appropriate. Recommended: keep the design conclusions, drop the
per-class identifiers and the evidence-id tables from anything published, and
let the ledger stay private.

## 4. `legacy/` — the Phase-0 rebuild, kept verbatim

53 tracked files, its own workspace root, crate names `openroom-core`,
`openroom-client`, `openroom-server`, … Its README says it is "the Phase-0 rebuild
from the APK study … kept verbatim". No APK binaries, no decompiled code, and
no `us.zoom.*` identifiers in its sources.

**Decision needed:** ship it as history, or move it out. It doubles the
repository's crate surface and its provenance is the study, so a public reader
will ask what it is. If it ships, the README needs one sentence saying plainly
that it is the earlier draft, not the product.

## 5. The product name and trademark risk

`OpenRoom` is the display name (`IDENTITY.toml [product] display_name`), and
it appears in 8 tracked files plus the generated UI identity module. "Zoom" is
a trademark of Zoom Communications, Inc. A clean-room *architecture* study is
one thing; shipping a product whose name contains the studied company's mark
is a different risk, and the README's "It is not Zoom" sentence does not fix
it.

**Decision needed:** rename before any public release, and treat the current
name as an internal codename. The rename is already mechanised: edit
`IDENTITY.toml` and walk its `[rename-checklist]` (that table is the
hand-maintained list of every place the names appear). No file hardcodes the
display name — the web build reads `IDENTITY.toml` and writes
`web/src/identity.gen.ts`.

Crate/package prefixes (`openroom-*`, the `openroomd` binary) are part of the same
decision; they are string changes in `Cargo.toml` and the crates'
manifests.

## 6. Licensing and provenance of the code itself

`LICENSE-MIT` and `LICENSE-APACHE` are present and `Cargo.toml` declares
`MIT OR Apache-2.0`; the copyright line reads "the project contributors".
Before publishing, confirm that is the holder you want named, and that every
file in the tree is yours to license — the `legacy/` workspace and the spikes
included.

## 7. Re-run the clean-room audit last

`docs/ui/clean-room-audit.md` is an exact-match check (no textual evidence of
copying) with a stated limit: it is a floor, not proof of originality. Re-run
it after the identifier redaction above, because redaction edits the text it
audits; a clean report from before the edits says nothing about the tree that
would actually be published.

## 8. What is already handled

- **Build artifacts**: `spikes/s2-ui/pkg/s2_ui_bg.wasm` was tracked; it is now
  untracked (`git rm --cached`) and matched by `/spikes/**/pkg/*.wasm` in
  `.gitignore`. Rebuild it with `spikes/s2-ui/build.sh`.
- **Secrets**: no private keys, certificates or real `openroomd.toml` in the
  tree — only `openroomd.toml.example`. `/certs/` and `/openroomd.toml` are ignored.
- **The test clock**: `clock_offset_secs` is refused unless
  `OPENROOMD_TEST_CLOCK=1` is set, and it is not in `openroomd.toml.example`
  (ADR-0016). **Before any real release**, replace that runtime flag with a
  compile-time cargo feature (e.g. `test-clock`, off by default): an
  environment variable is a runtime gate — anything that can set the process
  environment can arm it, so a production build still *contains* the
  capability. A feature-gated build does not: the code path is not compiled
  in, and `clock_offset_secs` would then be a startup error unconditionally
  in a release binary. The tests that need a bent clock (the openroomd restart
  lab's overdue scenario) move under the feature.

## 9. Abuse controls that exist and the ones that do not

What ships (ADR-0020): a per-process live-room ceiling (`max_active_rooms`,
default 1000), idle release (`idle_timeout_secs`), and per-address attempt
windows on the two endpoints that mint state — a strict failed-join budget per
(room, address), a total joins-per-address budget, and a creates-per-minute cap,
each 429 + `Retry-After`. None of these is a defence against a real attacker:

- **Unlimited duration plus open room creation means an abandoned-but-occupied
  room holds resources.** The shipped default plan sets no meeting duration and
  anonymous mode lets anyone create a room, so a room with a single person in it
  — or an abandoned tab that never leaves — keeps its seats, its ID and its
  media state for as long as the process runs. The live-room ceiling and idle
  release bound the *box*, not one abandoned meeting (idle release only fires
  once the last seat leaves). Decide the limits before any public deployment: a
  default duration, a reaper for occupied-but-silent rooms, or a gate on
  creation.

- **The windows are per peer address, in memory, and per process.** Everyone
  behind one NAT shares a bucket; a botnet has more addresses than buckets; two
  processes on one box do not share a count. This is a speed bump against
  guessing and scripted creation.
- **No trusted-proxy support.** The address is the connection's peer address;
  `X-Forwarded-For` is deliberately not read. Behind a reverse proxy every
  request looks like the proxy's address and the limit becomes global. A public
  deployment needs an explicit proxy allow-list, not an unconditional header read.
- **No DDoS or egress accounting.** Connection limits, concurrency per address,
  egress caps at the edge and a rate limit that survives a restart all belong to
  the layer that terminates TLS, not to this loop.
- **Removal is per credential in anonymous mode** (ADR-0017 amendment): a
  removed participant who discards their token rejoins as a new person. A public
  deployment must decide between accounts and a host-held ban list keyed by
  something the client cannot mint.

**Decision needed:** before a public release, put a real edge in front of
`openroomd` (TLS, connection and rate limits, egress accounting) and record which
proxy addresses are trusted. Until then the limits here are honesty about the
box's capacity, not a security claim.

## 10. Sequence

1. Decide 2, 3, 4, 5 (they are content decisions, not chores).
2. Apply the redactions and the rename if chosen.
3. Re-run the clean-room audit (item 7) and the sensitive-pattern scan.
4. Only then make the repository public; the pushed history is part of what
   is published, so a decision to remove something *has* to be made before
   this step, not after.