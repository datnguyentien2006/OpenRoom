# ADR-0002 — Desktop shell: Tauri vs installable PWA

**Status:** proposed; **PWA accepted as the interim shipping form** for Phases 1–2
**Decision owner:** operator (Phase 5 venue: option (c) — defer desktop until after
the Phase 1–2 MVP)

## Context

The product's client is a browser meeting UI. A "desktop app" is a packaging
question, not a new client: the same HTML/JS/WASM runs either inside the user's
signed browser or inside an embedded WebView.

The blocking environmental fact, measured during W0.0: this laptop enforces Smart
App Control, and **every unsigned Windows binary we build is blocked at launch**
(`os error 4551`), including our own build scripts. A Tauri application is exactly
such a binary. Consequently, Tauri's user-facing properties (startup time, idle
RAM, camera and screen-share permission flows) **cannot be measured on this
machine** — not "were not", cannot be.

## Options

### A. Installable PWA (service worker + web app manifest)

Runs inside the user's already-installed, already-signed browser (Chrome/Edge).

| | |
|---|---|
| Install | "Install" from the browser; appears in Start menu, own window, no browser chrome |
| Installed by | `beforeinstallprompt` + manifest: display `standalone`, icons, shortcuts |
| Distribution | A URL. No installer, no certificate, **no SAC exposure** |
| Updates | Automatic on next load (service-worker versioned) |
| WebRTC | Full support — `getUserMedia`, `getDisplayMedia` (screen share with a user gesture), Opus/H.264 |
| Background | Limited: no true background process; a window that is closed ends the call. Tabs can be throttled |
| OS integration | No tray icon, no global hotkeys, no auto-start, no file-system access beyond the File System Access API, no custom URI scheme registration, no native notifications beyond the web Notification API |
| Device access | Whatever the browser grants; no raw device enumeration, no multiple simultaneous cameras on some platforms |

### B. Tauri (WebView2 shell)

| | |
|---|---|
| Install | MSI/NSIS installer, ~3–10 MB shell (WebView2 runtime already present on Windows 11) |
| Signing | **Required** — installer and exe; see ADR-0001. Even then, SAC reputation is not guaranteed |
| OS integration | Tray, global shortcuts, auto-start, deep links, native notifications, direct file access, single-instance |
| Background | A real process; can hold a call with the window minimised |
| Measurement status | **UNMEASURED here**: installer size and dependency/licence footprint are measurable; launch, idle RAM, startup time, camera and screen-share flows are not, because the binary cannot launch on a SAC machine |

### C. Electron — rejected

Ships its own Chromium (~150 MB, ~120 MB RSS per window baseline), duplicates the
browser we already target, and has the same signing/SAC problem as Tauri with a
worse footprint. Nothing it offers is needed here.

## Decision

1. **Ship the installable PWA** as the client form for Phases 1–2. It is not a
   stopgap hack: it needs no certificate, no installer, updates instantly, and
   runs inside a signed browser, so Smart App Control never enters the picture.
   This satisfies "desktop app" for the MVP: an icon in the Start menu and its own
   window.
2. **Defer Tauri to Phase 5**, gated on a measurement venue (a Windows machine
   where our binaries can actually run). Do not build a shell we cannot test.
3. Keep the desktop shell **decoupled from the media/domain crates** — which it
   already is by construction, since the client is a web app talking to the server
   over signalling. Nothing in `crates/` assumes a native shell.
4. If the operator later needs tray/auto-start/background-call, Tauri is the
   answer and this ADR's B-option measurements get filled in then.

## Consequences

- **Good:** zero packaging work now; no certificate purchase now; no SAC exposure;
  the same UI serves browser, PWA and (later) Tauri unchanged; one update path.
- **Costs:** a PWA cannot keep a call alive when its window closes, cannot sit in
  the tray, cannot auto-start at login, and its "install" is a browser-managed
  concept that varies slightly between Chrome and Edge.
- **Risk:** if a customer requirement turns out to be "must be an MSI", the answer
  is Phase 5 + ADR-0001, and the schedule must absorb both.
- **Explicitly not measured for Tauri:** launch time, idle RAM, installer size,
  camera permission UX, screen-share capture path. These are marked UNMEASURED
  until a venue exists — not estimated, not guessed.

## Revisit triggers

1. A measurement venue appears (Windows without SAC) → run S4's unmeasured half.
2. A requirement appears that a PWA provably cannot meet (tray, auto-start,
   background call while closed).
3. Azure Artifact Signing / OV certificate is purchased → re-test SAC behaviour
   with a signed build before believing either path works.