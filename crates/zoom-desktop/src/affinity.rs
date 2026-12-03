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

/// Resolve this client's window and set its capture affinity, returning whether
/// the window is now excluded from capture. On a build with no desktop capture
/// there is nothing to exclude, so it reports `true` and issues no work.
pub fn task(excluded: bool) -> iced::Task<bool> {
    imp::task(excluded)
}

#[cfg(all(target_os = "windows", feature = "screen-wgc"))]
mod imp {
    use iced::Task;
    use iced::window::raw_window_handle::RawWindowHandle;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    };

    pub(super) fn task(excluded: bool) -> Task<bool> {
        // `latest` always names a window on this build; there is no desktop app
        // without one. The `run` task only resolves if the window is still alive
        // when it is processed, so a window torn down in between leaves the task
        // silent -- the caller's optimistic state stands, which is the same
        // outcome as a successful call.
        iced::window::latest()
            .and_then(move |id| iced::window::run(id, move |window| apply(window, excluded)))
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
            return false;
        };
        let RawWindowHandle::Win32(win) = handle.as_raw() else {
            return false;
        };
        let hwnd = win.hwnd.get() as HWND;
        // SAFETY: `hwnd` is this process's own top-level window, taken from the
        // live handle iced just resolved on the window thread. The call only
        // reads the handle and sets a display-affinity attribute; it does not
        // transfer ownership or touch any other window.
        unsafe { SetWindowDisplayAffinity(hwnd, affinity(excluded)) != 0 }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_affinity_follows_the_share() {
            assert_eq!(affinity(true), WDA_EXCLUDEFROMCAPTURE);
            assert_eq!(affinity(false), WDA_NONE);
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
