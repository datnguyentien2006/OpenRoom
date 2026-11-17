# Zoom-Rust

A clean-room Rust rebuild of the architecture behind the Zoom Android client in
`Zoom-APK/` — a working meeting, in-meeting-chat and phone **server**, a typed
**client library**, and a **command line** that drives both. It is not Zoom: it
speaks its own protocol, keeps its own data, and never contacts Zoom's servers.

The product's display name, binary names and package identifiers are defined in
one place, [`IDENTITY.toml`](IDENTITY.toml), so a later rename is a single-file
edit plus the checklist it carries.

The study that this rebuild is based on was done with Craft Anything in deep
mode; its evidence ledger is kept in `zoom.cany/` and written up in
[`docs/craft-anything-report.md`](docs/craft-anything-report.md). How each crate
maps back to that evidence is in
[`docs/architecture.md`](docs/architecture.md).

- 9 crates, ~8,700 lines of Rust, **no third-party dependencies** — nothing to
  fetch, so it builds with `cargo` alone, offline.
- **119 tests**, including 11 end-to-end tests that drive a real client against
  a real server over the wire protocol.
- A scripted two-process conversation over TCP, with a restart to prove
  persistence: [`scripts/demo.sh`](scripts/demo.sh).

## Build and test

```sh
cargo build --release
cargo test --workspace
```

Binaries land in `target/release`: `zoomd` (the server) and `zoom` (the client).

## Run a server

```sh
target/release/zoomd --bind 127.0.0.1:7777 --store /tmp/zoom-store.json
```

`--store` loads the file at start-up and writes it back every five seconds
(`--persist <seconds>`, `--no-persist`, `--verbose`). Without `--store` the
server is purely in memory.

## Drive it

Interactive:

```sh
target/release/zoom --addr 127.0.0.1:7777
```

Then type commands: `register`, `start`, `join`, `say`, `roster`, `end`, …
`help` lists them all. Starting, opening or joining a meeting makes it *current*,
so later commands can leave the number out; `leave` and `end` clear it again.
Scripted — the same commands, one per line:

```sh
target/release/zoom --addr 127.0.0.1:7777 --script my-session.txt
target/release/zoom --addr 127.0.0.1:7777 -c "register ann@example.com hunter2" -c whoami
```

Or without a server process at all:

```sh
target/release/zoom --local
```

A single session, start to finish:

```
$ zoom --local
zoom> register ann@example.com "correct horse" --name Ann
user u-mzpE4A_PfZza "Ann" pmi=64565804401 role=member
Ann> start "Weekly sync" --waiting-room off
meeting #32857268938 "Weekly sync" state=active kind=instant host=u-mzpE4A_PfZza duration=60m scheduled=1794845689814 passcode=none
- Ann role=host state=joined user=u-mzpE4A_PfZza mute=off video=on hand=down share=off
Ann> say "hello all"
chat [everyone] Ann: hello all
Ann> note "ask about the roadmap" --meeting 32857268938
note sj_Sr9Lp_exh "ask about the roadmap" meeting=#32857268938
Ann> end
meeting #32857268938 "Weekly sync" state=ended kind=instant host=u-mzpE4A_PfZza duration=60m scheduled=1794845689814 passcode=none
```

(Prefixing any of those with the number — `say 32857268938 "hello all"` — always
works too, and is what a script should do.)

To see two clients at once, run `scripts/demo.sh` after `cargo build`: it starts
a daemon and plays a full conversation between a host process and a guest
process, then restarts the daemon and checks that the data came back.

## What it does

| Area | Methods | Notes |
|------|---------|-------|
| Accounts | register, login, logout, whoami, update profile | PBKDF2-HMAC-SHA256, 120,000 rounds, per-record salt |
| Meetings | schedule, start instant, start scheduled, get, list, join, leave, end | passcodes, waiting room, join-before-host, mute-on-entry, per-feature policy |
| In the meeting | roster, admit, remove, mute, self mute/video, raise hand, screen share | host/cohost authority is enforced in the domain, not the UI |
| Chat | send (to everyone or one participant), history | a direct message is invisible to third parties, not just hidden |
| Phone | place, answer, decline, hang up, transfer, list | a call record with a full state machine |
| Notes and clips | create, list, edit, delete / start, stop, list, get | owner-only access; a clip must finish before it is readable |
| Events | 10 pushed event kinds | delivered to idle clients, never lost mid-call |

## Layout

```
crates/
  zoom-json      JSON value, parser, writer
  zoom-crypto    SHA-256, HMAC, PBKDF2, base64, entropy
  zoom-core      the domain: users, meetings, participants, chat, calls, notes, clips
  zoom-proto     frames, methods, events, error codes
  zoom-transport line codec, TCP, in-process pipe
  zoom-store     indexed repository + JSON file format
  zoom-server    sessions, dispatch, event fan-out, persistence
  zoom-client    connection with event queue + typed methods
  zoom-cli       zoomd and zoom
docs/
  architecture.md          crate-by-crate mapping to the APK evidence
  craft-anything-report.md the study, with its evidence ledger
  perf/                    spike measurements (w0-preflight, s1-sfu, s5-simulcast)
  adr/                     architecture decision records
scripts/
  demo.sh                  two-process conversation over TCP
  *.txt                    the command scripts it plays
  verify-wsl.sh            build + test the workspace under WSL2 (Linux)
  wsl-cargo.sh             run any cargo command against the workspace in WSL2
spikes/                    throwaway Phase 0 spikes (not product code)
zoom.cany/                 Craft Anything's project: evidence, findings, plan
```

## Scope

Signalling only: no audio/video transport, no web-view surfaces, no
localisation, no Zoom compatibility. The reasons are in
[`docs/architecture.md` §5](docs/architecture.md).

## Licence

Dual-licensed, at your option, under either the MIT licence
([`LICENSE-MIT`](LICENSE-MIT)) or the Apache License, Version 2.0
([`LICENSE-APACHE`](LICENSE-APACHE)). The Zoom name is used only to describe what
was studied; no Zoom code, asset or trademark is included in this project.