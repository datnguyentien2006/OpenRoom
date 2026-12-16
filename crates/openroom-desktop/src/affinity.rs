//! Keeps this client's own window out of the desktop it captures.
//!
//! A monitor share captures the whole display, and this window sits on one of
//! them. A presenter who shares the display the window is on would otherwise
//! capture the Stage's own live preview and mirror it inside itself without end
//! -- the "hall of mirrors". Windows offers the fix: with
//! `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` the compositor draws
//! the window on screen as usual but leaves it out of every capture API,
//! Windows Graphics Capture included. The window comes back with `WDA_NONE`.
//!
//! The affinity is applied when a local share starts and cleared when it stops,
//! so the window is hidden from capture for exactly as long as one is running.
//! When the call cannot be made (an OS build that predates it, or a raw window
//! handle that is not a Win32 one) the Stage falls back to a static status card
//! rather than mirroring a display onto itself.

/// Parse a `OPENROOM_SHARE_EXCLUDE_SELF` value: whether this client's own window
/// stays out of its own desktop capture while a share runs. Pure, beside the
/// other env seams, so the gate is unit-tested without touching the process
/// environment. Only the explicit off spellings (`0`, `false`, `off`, any
/// case) disable it; unset, `1`, `true`, `on`, and anything else keep the
/// shipped default of excluding the window.
pub(crate) fn parse_share_exclude_self(value: Option<&str>) -> bool {
    let Some(raw) = value else {
        return true;
    };
    !matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "off"
    )
}

/// Whether `OPENROOM_SHARE_EXCLUDE_SELF` currently allows excluding this client's
/// window from capture, read from the process environment (see
/// [`parse_share_exclude_self`]).
pub(crate) fn share_exclude_self_enabled() -> bool {
    parse_share_exclude_self(std::env::var("OPENROOM_SHARE_EXCLUDE_SELF").ok().as_deref())
}

/// WDA_EXCLUDEFROMCAPTURE's numeric value, ungated so the pure
/// exclude_active_for predicate below stays testable on every build; the
/// windows imp asserts this equals the windows-sys constant it actually passes.
#[cfg_attr(
    not(all(target_os = "windows", feature = "screen-wgc")),
    allow(dead_code)
)] // the windows imp is its only production caller; unit tests exercise it on every build
const WDA_EXCLUDE_VALUE: u32 = 0x11;

/// Whether a GetWindowDisplayAffinity readback means the window really is
/// excluded from capture. Pure, so the log's exclude_active field is a value
/// a test can pin without a window.
#[cfg_attr(
    not(all(target_os = "windows", feature = "screen-wgc")),
    allow(dead_code)
)] // the windows imp is its only production caller; unit tests exercise it on every build
pub(crate) fn exclude_active_for(actual: u32) -> bool {
    actual == WDA_EXCLUDE_VALUE
}

/// Resolve this client's window and set its capture affinity, returning whether
/// the window is now excluded from capture. On a build with no desktop capture
/// there is nothing to exclude, so it reports `true` and issues no work.
pub fn task(excluded: bool) -> iced::Task<bool> {
    imp::task(excluded)
}

#[cfg(test)]
mod tests {
    use super::{exclude_active_for, parse_share_exclude_self};

    #[test]
    fn the_share_exclude_self_gate_defaults_on_and_only_explicit_off_disables() {
        for value in [
            None,
            Some(""),
            Some("1"),
            Some("true"),
            Some("on"),
            Some("TRUE"),
            Some(" On "),
        ] {
            assert!(
                parse_share_exclude_self(value),
                "{value:?} must keep the capture exclusion enabled"
            );
        }
        for value in [
            Some("0"),
            Some("false"),
            Some("off"),
            Some("FALSE"),
            Some(" Off "),
        ] {
            assert!(
                !parse_share_exclude_self(value),
                "{value:?} must disable the capture exclusion"
            );
        }
    }

    #[test]
    fn exclude_active_for_names_only_the_exclude_value() {
        assert!(exclude_active_for(0x11), "WDA_EXCLUDEFROMCAPTURE is active");
        assert!(!exclude_active_for(0x0), "WDA_NONE is not exclude-active");
        assert!(!exclude_active_for(0x1), "only the exclude value is active");
        assert!(
            !exclude_active_for(u32::MAX),
            "a failed readback sentinel is not exclude-active"
        );
    }
}

#[cfg(all(target_os = "windows", feature = "screen-wgc"))]
mod imp {
    use iced::Task;
    use iced::window::raw_window_handle::RawWindowHandle;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowDisplayAffinity, IsWindowVisible, SetWindowDisplayAffinity,
        WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    };

    pub(super) fn task(excluded: bool) -> Task<bool> {
        // latest names this app's window; a missing id means there is no
        // window to exclude, and the caller still gets its reply (false)
        // instead of silence, so a share start waiting on the reply is
        // never stranded. The run task only resolves if the window is
        // still alive when it is processed, so a window torn down in
        // between leaves the task silent -- the app is closing anyway.
        iced::window::latest().then(move |id| match id {
            Some(id) => iced::window::run(id, move |window| apply(window, excluded)),
            None => Task::done(false),
        })
    }

    /// The display affinity a share wants: excluded from capture while one runs,
    /// plain otherwise. Pure so the lifecycle is a value, not a call.
    const fn affinity(excluded: bool) -> u32 {
        if excluded {
            WDA_EXCLUDEFROMCAPTURE
        } else {
            WDA_NONE
        }
    }

    /// Whether the affinity is now in force. An unavailable window handle is a
    /// `false` rather than an error: the caller's fallback is the same either
    /// way.
    fn apply(window: &dyn iced::window::Window, excluded: bool) -> bool {
        let Ok(handle) = window.window_handle() else {
            tracing::warn!(
                exclude_requested = excluded,
                "screen capture exclusion unavailable"
            );
            return false;
        };
        let RawWindowHandle::Win32(win) = handle.as_raw() else {
            tracing::warn!(
                exclude_requested = excluded,
                "screen capture exclusion unavailable"
            );
            return false;
        };
        let hwnd_value = win.hwnd.get();
        let hwnd = hwnd_value as HWND;
        let wanted = affinity(excluded);
        // SAFETY: `hwnd` is this process's own top-level window, taken from the
        // live handle iced just resolved on the window thread. The call only
        // reads the handle and sets a display-affinity attribute; it does not
        // transfer ownership or touch any other window.
        let applied = unsafe { SetWindowDisplayAffinity(hwnd, wanted) != 0 };
        if !applied {
            tracing::warn!(
                exclude_requested = excluded,
                "screen capture exclusion was refused by the platform"
            );
            return false;
        }
        let mut readback: u32 = u32::MAX;
        // SAFETY: `readback` is a live local the call writes through the
        // pointer, and `hwnd` is the same own window as above.
        let read = unsafe { GetWindowDisplayAffinity(hwnd, &mut readback) != 0 };
        // SAFETY: same own window as above; IsWindowVisible only reads state.
        let visible = unsafe { IsWindowVisible(hwnd) != 0 };
        let ok = applied && read && readback == wanted;
        tracing::info!(
            "window display affinity hwnd=0x{:x} visible={} requested=0x{:x} actual=0x{:x} exclude_active={} wda_supported={}",
            hwnd_value,
            visible,
            wanted,
            readback,
            super::exclude_active_for(readback),
            applied
        );
        if ok {
            true
        } else {
            tracing::warn!(
                exclude_requested = excluded,
                readback = readback,
                "screen capture exclusion readback did not match the requested affinity"
            );
            false
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_affinity_follows_the_share() {
            assert_eq!(affinity(true), WDA_EXCLUDEFROMCAPTURE);
            assert_eq!(affinity(false), WDA_NONE);
            assert_eq!(
                super::super::WDA_EXCLUDE_VALUE,
                WDA_EXCLUDEFROMCAPTURE,
                "the ungated predicate value must match the windows-sys constant"
            );
        }
    }
}

#[cfg(not(all(target_os = "windows", feature = "screen-wgc")))]
mod imp {
    use iced::Task;

    /// No desktop capture exists on this build, so nothing captures the window
    /// and the live preview is always safe to draw.
    pub(super) fn task(_excluded: bool) -> Task<bool> {
        Task::done(true)
    }
}
