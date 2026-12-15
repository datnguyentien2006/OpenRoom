//! Which Linux camera backend to use, and opening the one chosen.
//!
//! The machine may have a PipeWire daemon with a camera portal, a pile of
//! `/dev/video*` nodes, both, or neither. This module is the one place that
//! decides among them and hands back a [`Capture`], so the desktop asks one
//! question — "open the camera the picker named" — and does not carry the
//! policy itself. The order is fixed and deliberate: **PipeWire, then V4L2, then
//! Unavailable**.
//!
//! PipeWire is preferred where it is present because it is the layer that already
//! knows about permissions, the screen-share portal and hotplug; V4L2 is the
//! fallback that needs nothing beyond the kernel. `Unavailable` is not an error
//! state to hide — it is the honest answer on a machine with no camera at all,
//! and [`open_selected`] says so in a sentence rather than a panic.
//!
//! # What it does, and what it does not
//!
//! It orchestrates; it does not implement a device. Every open and every
//! enumeration is delegated to `camera_pipewire` or [`crate::camera_v4l`], and
//! this file holds **no `unsafe`** — the two adapters own the syscalls and the
//! client-library calls, and this layer only chooses between them.
//!
//! [`probe`] looks at the client library, the daemon and the node count; it never
//! opens a device, so it is safe to call to build a picker. [`choose_backend`] is
//! pure — given what a probe found, it returns a choice and nothing else — which
//! is why it is the part with tests: the *policy* is testable on any host even
//! though the *devices* are not.
//!
//! [`enumerate`] returns the PipeWire list when PipeWire is usable and the V4L2
//! list otherwise; it does **not** concatenate the two. A camera reachable
//! through both would otherwise be shown twice, and the preferred view — the one
//! the caller would open — is the one worth showing.
//!
//! # What it does not guarantee
//!
//! It cannot promise that a device exists, that a listed id still opens, or that
//! a frame will arrive: those are the adapters' answers, and the caller's
//! recovery is the one the desktop already applies to a stale pick — fall back to
//! the default device of the chosen backend. PipeWire's camera support is young
//! and its portal behaviour varies by distribution, so the PipeWire path is
//! **UNVERIFIED** here in the same way the adapters are: this venue has no
//! camera, and the device run is `docs/desktop-manual-checklist.md`.
//!
//! The module is compiled only for x86_64 Linux with the `camera-v4l` feature
//! (`src/lib.rs` gates it, and refuses `camera-v4l` everywhere else by name). The
//! PipeWire half additionally needs the `camera-pipewire` feature; without it
//! [`pipewire_available`] is always `false` and the policy degrades cleanly to
//! V4L2 alone.

use crate::capture::Capture;
use crate::device_select::DeviceSelection;

/// The backend a probe selected, including the honest "none".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BackendChoice {
    PipeWire,
    V4l2,
    Unavailable,
}

/// What a runtime probe found.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Availability {
    pub pipewire: bool,
    pub v4l2_nodes: usize,
}

/// Pure: pick the backend from what the probe found. PipeWire is preferred when
/// available; otherwise V4L2 when at least one capture node exists; otherwise
/// Unavailable. It never panics and never opens a device.
pub fn choose_backend(av: Availability) -> BackendChoice {
    if av.pipewire {
        BackendChoice::PipeWire
    } else if av.v4l2_nodes > 0 {
        BackendChoice::V4l2
    } else {
        BackendChoice::Unavailable
    }
}

/// A short name for a choice, for a log line or the `--version` banner.
pub fn backend_name(choice: BackendChoice) -> &'static str {
    match choice {
        BackendChoice::PipeWire => "pipewire",
        BackendChoice::V4l2 => "v4l2",
        BackendChoice::Unavailable => "unavailable",
    }
}

/// Whether the PipeWire client library and daemon look usable right now. When
/// the `camera-pipewire` feature is off this is always false. Pure of device
/// state: it only looks at the library and the daemon socket.
#[cfg(feature = "camera-pipewire")]
pub fn pipewire_available() -> bool {
    crate::camera_pipewire::available()
}

/// Whether the PipeWire client library and daemon look usable right now. Without
/// the `camera-pipewire` feature there is nothing to ask, so the answer is
/// always false and the policy settles on V4L2.
#[cfg(not(feature = "camera-pipewire"))]
pub fn pipewire_available() -> bool {
    false
}

/// The current runtime availability, probing PipeWire and counting V4L2 capture
/// nodes.
pub fn probe() -> Availability {
    Availability {
        pipewire: pipewire_available(),
        v4l2_nodes: crate::camera_v4l::enumerate().len(),
    }
}

/// The machine's cameras for the picker: the PipeWire list when PipeWire is
/// available, else the V4L2 list. `(id, label, is_default)` rows.
///
/// The two lists are never concatenated: PipeWire is the preferred view, and a
/// camera visible through both must not appear twice.
#[cfg(feature = "camera-pipewire")]
pub fn enumerate() -> Vec<(String, String, bool)> {
    if pipewire_available() {
        crate::camera_pipewire::enumerate()
    } else {
        crate::camera_v4l::enumerate()
    }
}

/// The machine's cameras for the picker, from V4L2 alone: without the
/// `camera-pipewire` feature PipeWire is always unavailable, so the choice
/// collapses to the one backend that is compiled in. `(id, label, is_default)`
/// rows.
#[cfg(not(feature = "camera-pipewire"))]
pub fn enumerate() -> Vec<(String, String, bool)> {
    crate::camera_v4l::enumerate()
}

/// Open the camera `sel` names, preferring PipeWire and falling back to V4L2.
///
/// A `Specific(id)` that will not open falls back to the default device of the
/// chosen backend, matching the desktop's existing unplug-recovery rule. `Err`
/// is a human sentence; `Unavailable` has no backend to open.
pub fn open_selected(
    sel: &DeviceSelection,
    width: u32,
    height: u32,
) -> Result<Box<dyn Capture>, String> {
    match choose_backend(probe()) {
        // Only reachable when the PipeWire backend is compiled in: without the
        // feature `pipewire_available()` is `false`, so `choose_backend` never
        // returns this arm.
        #[cfg(feature = "camera-pipewire")]
        BackendChoice::PipeWire => {
            match crate::camera_pipewire::open_selected(sel.id(), width, height) {
                Ok(camera) => Ok(Box::new(camera) as Box<dyn Capture>),
                // PipeWire claimed a camera and would not open it: fall through
                // to V4L2 rather than fail, the same recovery the desktop applies
                // to a specific pick that has gone away. When the fallback also
                // fails, both messages are reported instead of discarding the
                // PipeWire one.
                Err(pw) => match v4l2_open(sel, width, height) {
                    Ok(camera) => {
                        tracing::debug!(
                            "camera_backend: PipeWire open failed ({pw}); V4L2 fallback succeeded"
                        );
                        Ok(camera)
                    }
                    Err(v4l) => Err(combine_open_errors(&pw, &v4l)),
                },
            }
        }
        // Unreachable without the feature, but `BackendChoice` must still be
        // matched in full; routing it to V4L2 is the honest body.
        #[cfg(not(feature = "camera-pipewire"))]
        BackendChoice::PipeWire => v4l2_open(sel, width, height),
        BackendChoice::V4l2 => v4l2_open(sel, width, height),
        BackendChoice::Unavailable => {
            Err("no Linux camera backend is available (no PipeWire, no /dev/video*)".into())
        }
    }
}

/// The combined sentence when both backends refuse an open: neither
/// backend's reason is discarded.
fn combine_open_errors(pipewire: &str, v4l2: &str) -> String {
    format!("pipewire: {pipewire}; v4l2: {v4l2}")
}

/// Open a V4L2 camera for `sel`, mirroring the desktop's Linux `real_device`: a
/// `Specific` id opens that `/dev/videoN`, a `Default` opens `/dev/video0`, and a
/// `Specific` that will not open falls back to the default rather than failing
/// the open. That fallback is what lets an unplug recover on the default device
/// while a replug with the same id binds that camera again.
fn v4l2_open(sel: &DeviceSelection, width: u32, height: u32) -> Result<Box<dyn Capture>, String> {
    let opened = match sel.id() {
        Some(path) => crate::camera_v4l::V4l2Camera::open_selected(path, width, height),
        None => crate::camera_v4l::V4l2Camera::first(width, height),
    };
    match opened {
        Ok(camera) => Ok(Box::new(camera) as Box<dyn Capture>),
        Err(e) => match sel
            .id()
            .is_some()
            .then(|| crate::camera_v4l::V4l2Camera::first(width, height))
        {
            Some(Ok(camera)) => Ok(Box::new(camera) as Box<dyn Capture>),
            _ => Err(format!("v4l2 camera: {e}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PipeWire wins whenever the probe found it, whatever the node count.
    #[test]
    fn choose_backend_pipewire_wins_when_available() {
        let av = Availability {
            pipewire: true,
            v4l2_nodes: 3,
        };
        assert_eq!(choose_backend(av), BackendChoice::PipeWire);
        let av = Availability {
            pipewire: true,
            v4l2_nodes: 0,
        };
        assert_eq!(choose_backend(av), BackendChoice::PipeWire);
    }

    /// Without PipeWire, a non-empty V4L2 node list selects V4L2.
    #[test]
    fn choose_backend_falls_back_to_v4l2() {
        let av = Availability {
            pipewire: false,
            v4l2_nodes: 2,
        };
        assert_eq!(choose_backend(av), BackendChoice::V4l2);
    }

    /// No PipeWire and no capture node is the honest "none".
    #[test]
    fn choose_backend_unavailable_with_nothing() {
        let av = Availability {
            pipewire: false,
            v4l2_nodes: 0,
        };
        assert_eq!(choose_backend(av), BackendChoice::Unavailable);
    }

    #[test]
    fn a_combined_open_error_keeps_both_messages() {
        let msg = combine_open_errors("no daemon", "device busy");
        assert_eq!(msg, "pipewire: no daemon; v4l2: device busy");
    }

    /// The three names a log line or a banner depends on.
    #[test]
    fn backend_name_is_stable() {
        assert_eq!(backend_name(BackendChoice::PipeWire), "pipewire");
        assert_eq!(backend_name(BackendChoice::V4l2), "v4l2");
        assert_eq!(backend_name(BackendChoice::Unavailable), "unavailable");
    }
}
