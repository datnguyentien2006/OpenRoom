//! Which Linux screen backend to use, and opening the one chosen.
//!
//! A Linux screen share has one real transport: the XDG Desktop Portal's
//! `ScreenCast` interface. It is the layer that already owns the display — the
//! compositor's own picker whole-screen, one monitor or one window — and it
//! hands the chosen source back as a PipeWire remote. There is **no in-tree X11
//! grab** to fall back to (the Windows WGC adapter is the only other leaf), so
//! the choice is **Portal or Unavailable**, and `Unavailable` is the honest
//! answer on a machine with no portal service (a bare WSL distro, a headless
//! box), said in a sentence rather than a panic.
//!
//! [`probe`] looks at the session bus and the PipeWire client library; it never
//! opens a picker, so it is safe to call to decide whether a share can start at
//! all. [`choose_backend`] is pure — given what a probe found, it returns a
//! choice — which is why it is the part with tests: the *policy* is testable on
//! any host even though the *portal* is not. [`open`] runs the pair and opens
//! the chosen transport, so a machine with no bus or no client library is
//! reported in a sentence instead of a connect error from three layers down.
//!
//! This file holds **no `unsafe`**: the PipeWire leaf owns the client-library
//! calls and `screen_portal` owns the D-Bus wire, and this layer only chooses.
//! The module is compiled only for x86_64 Linux with the `screen-portal` feature
//! (`src/lib.rs` gates it, and refuses the feature everywhere else by name).

/// The backend a probe selected, including the honest "none".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BackendChoice {
    /// The XDG Desktop Portal `ScreenCast` transport over PipeWire.
    Portal,
    /// No portal and no in-tree alternative: nothing here can capture.
    Unavailable,
}

/// What a runtime probe found.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Availability {
    /// The PipeWire client library loads and a session bus is present.
    pub portal: bool,
}

/// Pure: pick the backend from what the probe found. The portal when it is
/// available, otherwise Unavailable. It never panics and never opens a picker.
pub fn choose_backend(av: Availability) -> BackendChoice {
    if av.portal {
        BackendChoice::Portal
    } else {
        BackendChoice::Unavailable
    }
}

/// Whether the portal looks usable right now: the PipeWire client library loads
/// and a session bus is present. Pure of device state — it opens nothing.
pub fn portal_available() -> bool {
    crate::screen_pipewire::PipeWireScreen::available()
        && crate::screen_portal::session_bus_present()
}

/// The current runtime availability.
pub fn probe() -> Availability {
    Availability {
        portal: portal_available(),
    }
}

/// Open the screen transport the probe selects: the portal share when a session
/// bus and the client library are present, and a sentence saying what is
/// missing otherwise. Blocking, because the portal raises its picker; it must
/// run on the capture thread, never the UI thread.
pub fn open() -> Result<crate::screen_portal::PortalScreen, String> {
    match choose_backend(probe()) {
        BackendChoice::Portal => crate::screen_portal::open_screencast(),
        BackendChoice::Unavailable => Err(
            "no session bus and no PipeWire client library are present, so nothing here can \
             share a display"
                .to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A probe that found a portal selects it.
    #[test]
    fn choose_backend_portal_when_available() {
        assert_eq!(
            choose_backend(Availability { portal: true }),
            BackendChoice::Portal
        );
    }

    /// No portal is the honest "none", not a silent fallback to something that
    /// cannot capture.
    #[test]
    fn choose_backend_unavailable_without_a_portal() {
        assert_eq!(
            choose_backend(Availability { portal: false }),
            BackendChoice::Unavailable
        );
    }
}
