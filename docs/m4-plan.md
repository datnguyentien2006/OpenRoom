# M4 plan - notes carried from the M2 closure session

These are the operator's later-work notes, recorded while M2 was closed. **No M4
work is started here** - the directive that closed M2 says "no work now", and M4
does not begin until the operator says go. This file exists so a restarted
session resumes from the files instead of from a summary.

## 1. Input focus and keyboard control (iced 0.14)

Recorded from the M2 closure directive: **iced 0.14 buttons are not
keyboard-focusable.** A participant who cannot use a pointer therefore cannot
reach the meeting controls. Before M4's UI work is accepted:

- **Propose keyboard shortcuts** for the three controls that matter during a
  meeting: **mute**, **camera**, and **leave**.
- **Propose a focusable custom button** (a widget that takes keyboard focus and
  shows a focus ring), since the stock `button` does not, so the shortcuts and
  the visible control agree about which action is live.

This is a proposal to be designed and justified in M4, not an implementation
landed here.

## 2. GPU power preference

Recorded from the same directive: set the **wgpu power preference to `LowPower`
by configuration, with `LowPower` as the default.** On this host (single Intel
UHD / lavapipe) the choice cannot be told apart, so it is **UNVERIFIED on
dual-GPU machines**: the acceptance is that a machine with a discrete GPU plus an
integrated one is observed to select the integrated GPU under the default, and
that an explicit `HighPerformance` override still selects the discrete one.

## 3. Vietnamese input in chat and every text field

The display name already carries the rule the whole client uses: NFC, length in
grapheme clusters, bidi controls and Unicode Cf characters refused
(`crates/openroom-domain/src/user.rs`, mirrored in `web/src/api.ts`). M4 applies it
to the chat composer and the transcript:

- normalise to NFC on send and on receive; count the limit in grapheme clusters;
  refuse bidi controls and Cf characters instead of stripping them silently.
- a multi-line paste is one message with its line breaks preserved; control
  characters other than tab and newline are refused.

The input path is the open question. Under WSLg, typing with the Windows IME
loses the first accented letter: the IME's Backspace arrives, the composed
Unicode event does not (points at WSLg input forwarding, unconfirmed). On native
Windows, TSF → winit → iced `Ime::Preedit`/`Commit` is UNVERIFIED. Decision rule,
in order:

1. On a real Windows machine, type Telex and VNI into the iced text field. If
   preedit and commit work, nothing changes.
2. If it fails, fix the winit/iced IME integration first — preedit event,
   `Ime::Commit`, deletion range. That is the product path.
3. Only if the integration cannot be fixed, ship an in-app Telex/VNI composer.
   It needs a visible on/off toggle: composing in the app while the OS IME also
   composes turns `Nguyễn` into `Nguyễễn`.

## 4. Forced remote unmute (recorded, not built)

ADR-0018's release hands a host-muted participant's mic **control** back; it
deliberately does **not** open their microphone. A host may silence a
participant but must not start the far end hearing them, and no room setting
authorises a forced remote unmute, so none is implemented. If the product ever
wants one — the "unmute everyone, and they stay unmuted" pattern some meeting
apps ship — it is a new decision with its own consent question, recorded here
rather than smuggled in through the release route.
