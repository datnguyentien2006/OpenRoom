# W0.0 — Preflight: can this machine build *and run* Windows software?

**Status:** complete. One pass criterion **failed** — see §4. Reporting before the
remaining spikes, as instructed.
**Date:** 2026-11-17
**Spike:** `spikes/w0-preflight/` (throwaway), `spikes/w0-hello/`
**Machine:** Windows 11, i7-13620H (10 cores / 16 threads), 15.7 GB RAM, 65.4 GB free on C:

## 1. The question

Before any product code, two facts decide the whole plan:

1. Can we **link** Windows binaries here (is there a usable toolchain and SDK)?
2. Can we **run** the binaries we build here (does the OS's application-control
   policy permit our own unsigned output)?

A failure of (2) does not stop the project, but it decides *where* development
happens and which of the later spikes are even measurable on this laptop.

## 2. Measured environment

| Fact | Value | Command |
|---|---|---|
| `rustc` | 1.99.1, host **`x86_64-pc-windows-gnu`** | `rustc -vV` |
| Active toolchain | `stable-x86_64-pc-windows-gnu` (default) — **no MSVC toolchain** | `rustup show` |
| Installed targets | `x86_64-pc-windows-gnu`, `wasm32-unknown-unknown`, `x86_64-linux-android`, `aarch64-linux-android` | `rustup target list --installed` |
| Components | cargo, clippy, rustfmt, rust-mingw, rust-std | `rustup component list --installed` |
| C linker | `C:\mingw64\bin\gcc.exe` present | `Test-Path` |
| Visual Studio / Windows SDK | **absent** (`vswhere.exe` not found) | `Test-Path` |
| WebView2 runtime | 157.0.4341.46 | Edge Update client key |
| Node | v24.21.0 | `node --version` |
| git | 2.55.0.windows.5 | `git --version` |
| ffmpeg | **absent** | `Get-Command` |
| WSL2 | Ubuntu 24.04 with its own toolchain (`cargo` 1.100.0) | `wsl -d Ubuntu-24.04` |

So the *linking* half is answerable: GNU works, MSVC would need a multi-GB
install of VS Build Tools plus the Windows SDK, and none of it is present.

## 3. The block

Windows **Smart App Control** is turned on and enforcing on this machine:

```
HKLM\SYSTEM\CurrentControlSet\Control\CI\Policy : VerifiedAndReputablePolicyState = 1
```

Under that policy, the OS refused to let our own freshly built binaries run.
The failures are in the Code Integrity operational log with the policy id:

```
Policy ID: {0283ac0f-fff1-49ae-ada1-8a933130cad6}
  event 3077 (Error)  — "...did not meet the Enterprise signing level requirements
                        or violated code integrity policy"
  event 3033 (Error)  — "...did not meet the Enterprise signing level requirements"
```

Three distinct manifestations were observed, all during ordinary `cargo build`:

| # | What was blocked | Observed as |
|---|---|---|
| 1 | A **build script** (our freshly compiled `build.rs` output for a dependency) | `An Application Control policy has blocked this file. (os error 4551)` |
| 2 | A **proc-macro DLL** — `spikes\w0-preflight\target\debug\deps\tokio_macros-*.dll`, loaded by `rustc.exe` | events 3077/3033, quoted above; the DLL exists on disk but will not load |
| 3 | A **plain executable** we wrote ourselves (`spikes/w0-hello`) | same `os error 4551` at launch |

The behaviour is **reputation-based and racy**, not a static signature match:
the same `httparse` build script that was blocked at one moment executed
successfully when invoked directly a few minutes later, and blocked binaries
began succeeding after they had sat on disk for a while. That makes it worse for
development, not better: a build that passes now can fail later on a byte-identical
input, and the failure surfaces as an opaque `os error 4551` from the compiler
driver rather than as a test failure.

**Blast radius:** anything we compile and then *execute* — our binaries, our tests,
proc-macros (which are DLLs the compiler loads), and build scripts. It affects the
whole Rust ecosystem on this machine, not this project.

## 4. Verdict against the pass criterion

| Criterion | Result |
|---|---|
| Link Windows binaries | **PASS** — GNU toolchain links (proved by `w0-hello`). MSVC not installed. |
| **Run the binaries we build** | **FAIL** — Smart App Control blocks our own unsigned output, reproducibly (`os error 4551`, CI 3077/3033). |
| Run our code at all on this laptop | **PASS, elsewhere** — the identical source builds and runs under WSL2 (Linux), which the S1 spike then relied on. |

Because criterion 2 failed, per the operator's instruction the remaining spikes
are **paused pending a decision**, and — per decision **D2** — Smart App Control
is **not** to be disabled or circumvented by me; the operator asked to be told
instead.

## 5. What this changes

- **Dev/run venue.** Anything that must execute (server, SFU, tests, load
  generator) is built and run in **WSL2 (Linux)** on this laptop. The whole
  existing product (9 crates, 118 tests) is dependency-free and builds there with
  the toolchain already installed — verified: `scripts/verify-wsl.sh`, all green.
- **Windows is for the browser client and for packaging only.** The browser
  client needs no compiler at all. Windows-native artifacts (the Tauri/MSVC leg,
  S4) are the part this machine cannot validate.
- **A signed build is the only path that could change this** — and a signature
  cannot be bought and tested today (see ADR-0001). ADR-0002 therefore defers the
  desktop shell and ships the installable PWA in the meantime.

## 6. Honesty lists

### (a) DONE AND VERIFIED
- Toolchain, SDK, linker, WebView2, Node, git, ffmpeg presence/absence measured, not recalled.
- Smart App Control confirmed enforcing (`VerifiedAndReputablePolicyState = 1`).
- The block reproduced three ways (build script, proc-macro DLL, own executable) with log evidence.
- Reputation race observed (same binary blocked, then allowed).
- WSL2 runs the project's own build and test suite successfully.

### (b) IMPLEMENTED BUT UNVERIFIED
- **Whether MSVC-target binaries would launch.** Not tested (no VS Build Tools
  installed). The expected outcome is that they are blocked the same way — SAC
  keys on signing and reputation, not on toolchain — but that is an inference, not
  a measurement.
- **Whether a signed build would launch.** Cannot be tested: no certificate.

### (c) NOT DONE / BLOCKED
- Visual Studio Build Tools + `x86_64-pc-windows-msvc` are **not** installed
  (decision **D1** authorised it; installing it was deferred to ask first, given
  §4 shows it does not by itself fix launching).
- No Windows-native execution test of any product binary.
- No installer/desktop-shell measurement (S4's second half) — see ADR-0002.

## 7. What I need from the operator

Per decision D2, this is a stop-and-ask, not a stop-and-workaround:

1. Confirm **WSL2 (Linux) as the build/run venue** for server-side and test work,
   with Windows reserved for the browser client and packaging.
2. Decide whether to still install **VS Build Tools + MSVC (D1)** now, knowing it
   lets us *link* Windows binaries but, on this machine, probably not *run* them
   unsigned.
