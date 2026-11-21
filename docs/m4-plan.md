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
