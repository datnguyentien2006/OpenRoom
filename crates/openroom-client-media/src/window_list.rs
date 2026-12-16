//! Which top-level windows a share picker may offer: the pure decision.
//!
//! Windows Graphics Capture can capture a single window as well as a whole
//! display, so the picker needs to know which windows are genuinely the user's
//! to share. The enumeration itself is platform-specific (`crate::screen_wgc`),
//! but the *decision* is a handful of booleans and a title, so it lives here as
//! a plain function that both the real backend and the tests on every platform
//! call. That is what lets an off-Windows build pin every rejection rule: the
//! Windows adapter only reads the facts, it does not re-decide them.

/// The longest window title kept for a picker row. A title is the window's own
/// words and can be arbitrarily long; a row is one line, so the backend cuts it
/// here on a character boundary rather than handing the dock a paragraph.
pub const TITLE_MAX: usize = 90;

/// The facts an enumeration learns about one top-level window. Plain data, so a
/// test constructs any combination without a desktop: every field is one Win32
/// query's answer (`IsWindowVisible`, `IsIconic`, the window rect, the DWM
/// cloaked attribute, the extended style, the owner, the title, the owning
/// process).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowFacts {
    /// `IsWindowVisible`: the window and its ancestors are shown.
    pub visible: bool,
    /// `IsIconic`: the window is minimized. A minimized window is still
    /// shareable (the picker tags it Minimized), so this is metadata for
    /// the picker, not a rejection.
    pub is_minimized: bool,
    /// The window's width in pixels (its extended frame bounds when DWM knows
    /// them, otherwise `GetWindowRect`).
    pub width: i32,
    /// See `width`.
    pub height: i32,
    /// `DwmGetWindowAttribute(DWMWA_CLOAKED) != 0`: a UWP or shell window the
    /// compositor hides. It can be "visible" to `IsWindowVisible` and still be
    /// uncapturable, which is why this is checked separately.
    pub cloaked: bool,
    /// `WS_EX_TOOLWINDOW`: a floating tool window (a palette, a tray popup).
    pub tool_window: bool,
    /// `WS_EX_APPWINDOW`: the window forces a taskbar button despite a
    /// `TOOLWINDOW` style, which is what makes it a real application window.
    pub app_window: bool,
    /// `GetWindow(hwnd, GW_OWNER)` is non-null: an owned popup or dialog.
    pub owned: bool,
    /// The window's title, already cut to one line with `clean_title`.
    pub title: String,
    /// The process that owns the window (`GetWindowThreadProcessId`).
    pub process_id: u32,
    /// This client's own process id, so the picker cannot offer the client's own
    /// window and let it capture itself.
    pub own_process_id: u32,
    /// The owning process's executable file name, lowercased (`chrome.exe`),
    /// or `""` when the backend could not learn it. Metadata for the picker
    /// (a browser badge looks this up), never a rejection rule.
    pub process_name: String,
    /// The window's Win32 class name (`Chrome_WidgetWin_1`), or `""` when
    /// unreadable. Metadata for the picker, never a rejection rule.
    pub class_name: String,
}

/// The first rule that keeps a window out of the picker, named so an
/// enumeration can count rejections by rule instead of only knowing the
/// kept total. [`is_shareable_window`] is exactly `rejection_rule(..).is_none()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectionRule {
    /// Hidden (`!visible`).
    Hidden,
    /// A zero-area or one-pixel helper on a window that is not minimized
    /// (`!is_minimized && (width <= 1 || height <= 1)`).
    ZeroArea,
    /// A DWM-cloaked UWP or shell window (`cloaked`).
    Cloaked,
    /// A tool/overlay window (`tool_window` without `app_window`).
    ToolWindow,
    /// An owned popup or dialog (`owned`).
    Owned,
    /// An empty or whitespace-only title.
    EmptyTitle,
    /// This client's own window (`process_id == own_process_id`).
    OwnProcess,
}

/// Whether a share picker may offer this window.
///
/// The rules, each one a thing that would make a share show a black frame, a
/// hidden surface, or the sharing client's own window:
///
/// - hidden (`!visible`),
/// - a zero-area or one-pixel helper (`width <= 1 || height <= 1`) — but
///   only when the window is not minimized: a minimized window's rect is
///   typically zero-area or offscreen, and it is kept (tagged Minimized by
///   the picker) because WGC captures it again once restored,
/// - a DWM-cloaked UWP or shell window (`cloaked`),
/// - a tool/overlay window (`tool_window` without `app_window`),
/// - an owned popup or dialog (`owned`),
/// - an empty or whitespace-only title,
/// - this client's own window (`process_id == own_process_id`).
///
/// Minimized (`is_minimized`) is deliberately not a rejection: the old
/// iconic exclusion hid every minimized app from the picker even though
/// restoring it resumes frames (the WGC leaf already skips zero-size frames
/// while keeping the share open).
pub fn is_shareable_window(facts: &WindowFacts) -> bool {
    rejection_rule(facts).is_none()
}

/// The first rule in [`is_shareable_window`]'s order that `facts` trips, or
/// `None` when the window may be offered. The order is the doc order above,
/// so a counter over this names the primary reason a window was kept out.
pub fn rejection_rule(facts: &WindowFacts) -> Option<RejectionRule> {
    if !facts.visible {
        return Some(RejectionRule::Hidden);
    }
    // Zero-area excludes only a window that is not minimized: a minimized
    // window is kept with its (possibly 0/offscreen) rect, tagged Minimized.
    if !facts.is_minimized && (facts.width <= 1 || facts.height <= 1) {
        return Some(RejectionRule::ZeroArea);
    }
    if facts.cloaked {
        return Some(RejectionRule::Cloaked);
    }
    // A tool window is offered only when it also claims a taskbar button: an
    // `APPWINDOW` tool window is one the user treats as a real window.
    if facts.tool_window && !facts.app_window {
        return Some(RejectionRule::ToolWindow);
    }
    // An owned window is a popup or a dialog riding on another window, not a
    // top-level application window the taskbar shows.
    if facts.owned {
        return Some(RejectionRule::Owned);
    }
    if facts.title.trim().is_empty() {
        return Some(RejectionRule::EmptyTitle);
    }
    if facts.process_id == facts.own_process_id {
        return Some(RejectionRule::OwnProcess);
    }
    None
}

/// A window title cut to one line of at most `max` characters, or `None` when
/// there is nothing to show.
///
/// Only the first line is kept: a title with a newline in it (a pasted value)
/// would otherwise split a picker row into two. The cut is on a character
/// boundary so a multi-byte title cannot be split mid-character.
pub fn clean_title(raw: &str, max: usize) -> Option<String> {
    let one_line = raw.split(['\r', '\n']).next().unwrap_or("").trim();
    if one_line.is_empty() {
        return None;
    }
    if one_line.chars().count() <= max {
        return Some(one_line.to_string());
    }
    let mut cut: String = one_line.chars().take(max).collect();
    cut.push_str("...");
    Some(cut)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The window every rejection test starts from: a visible, titled, sized
    /// application window owned by another process. Reverting any guard below
    /// flips exactly one field and fails exactly one assertion.
    fn shareable() -> WindowFacts {
        WindowFacts {
            visible: true,
            is_minimized: false,
            width: 1280,
            height: 720,
            cloaked: false,
            tool_window: false,
            app_window: false,
            owned: false,
            title: "OpenRoomShareTarget".to_string(),
            process_id: 4242,
            own_process_id: 1000,
            process_name: "chrome.exe".to_string(),
            class_name: "Chrome_WidgetWin_1".to_string(),
        }
    }

    #[test]
    fn a_visible_titled_application_window_is_shareable() {
        assert!(is_shareable_window(&shareable()));
    }

    #[test]
    fn a_hidden_window_is_rejected() {
        let mut facts = shareable();
        facts.visible = false;
        assert!(!is_shareable_window(&facts));
    }

    // Intentional spec change (W2-FnF-7c): minimized windows are offered
    // (tagged Minimized by the picker) instead of excluded — WGC resumes
    // frames on restore, and the leaf already skips zero-size frames while
    // the share stays open.
    #[test]
    fn a_minimized_window_is_now_shareable() {
        let mut facts = shareable();
        facts.is_minimized = true;
        assert!(is_shareable_window(&facts));
        assert_eq!(rejection_rule(&facts), None);
    }

    #[test]
    fn a_zero_area_minimized_window_is_kept_with_its_rect() {
        // A minimized window's rect is typically 0x0/offscreen: kept as-is.
        for (w, h) in [(0, 0), (1, 1), (0, 720), (1280, 0), (-32000, 0)] {
            let mut facts = shareable();
            facts.is_minimized = true;
            facts.width = w;
            facts.height = h;
            assert!(
                is_shareable_window(&facts),
                "minimized {w}x{h} was rejected on size"
            );
        }
    }

    #[test]
    fn metadata_defaults_are_empty_and_not_minimized() {
        let facts = WindowFacts::default();
        assert_eq!(facts.process_name, "");
        assert_eq!(facts.class_name, "");
        assert!(!facts.is_minimized);
        assert_eq!((facts.width, facts.height), (0, 0));
    }

    #[test]
    fn rejection_rule_names_the_first_failed_guard() {
        let mut facts = shareable();
        facts.visible = false;
        assert_eq!(rejection_rule(&facts), Some(RejectionRule::Hidden));
        let mut facts = shareable();
        facts.width = 0;
        assert_eq!(rejection_rule(&facts), Some(RejectionRule::ZeroArea));
        // Minimized skips the zero-area guard entirely.
        facts.is_minimized = true;
        assert_eq!(rejection_rule(&facts), None);
        let mut facts = shareable();
        facts.cloaked = true;
        assert_eq!(rejection_rule(&facts), Some(RejectionRule::Cloaked));
        let mut facts = shareable();
        facts.process_id = facts.own_process_id;
        assert_eq!(rejection_rule(&facts), Some(RejectionRule::OwnProcess));
    }

    #[test]
    fn a_zero_or_one_pixel_visible_window_is_rejected() {
        for (w, h) in [(0, 720), (1280, 0), (1, 720), (1280, 1)] {
            let mut facts = shareable();
            facts.width = w;
            facts.height = h;
            assert!(
                !is_shareable_window(&facts),
                "{w}x{h} was offered to the picker"
            );
        }
    }

    #[test]
    fn a_dwm_cloaked_window_is_rejected() {
        let mut facts = shareable();
        facts.cloaked = true;
        assert!(!is_shareable_window(&facts));
    }

    #[test]
    fn a_tool_window_is_rejected_unless_it_claims_a_taskbar_button() {
        let mut facts = shareable();
        facts.tool_window = true;
        assert!(!is_shareable_window(&facts), "a tool window was offered");
        facts.app_window = true;
        assert!(
            is_shareable_window(&facts),
            "a tool window with an app-window style is a real window"
        );
    }

    #[test]
    fn an_owned_popup_is_rejected() {
        let mut facts = shareable();
        facts.owned = true;
        assert!(!is_shareable_window(&facts));
    }

    #[test]
    fn an_empty_or_whitespace_title_is_rejected() {
        for title in ["", "   ", "\t", "\n"] {
            let mut facts = shareable();
            facts.title = title.to_string();
            assert!(!is_shareable_window(&facts), "{title:?} was offered");
        }
    }

    #[test]
    fn the_clients_own_window_is_rejected() {
        let mut facts = shareable();
        facts.process_id = facts.own_process_id;
        assert!(
            !is_shareable_window(&facts),
            "the client's own window was offered to its own picker"
        );
    }

    #[test]
    fn a_title_is_kept_to_one_line_and_a_character_boundary() {
        assert_eq!(
            clean_title("OpenRoomShareTarget", 90).as_deref(),
            Some("OpenRoomShareTarget")
        );
        assert_eq!(
            clean_title("  OpenRoom  \nsecond line", 90).as_deref(),
            Some("OpenRoom")
        );
        assert_eq!(clean_title("   ", 90), None);
        assert_eq!(clean_title("", 90), None);
        // A multi-byte title is cut on a character boundary, never mid-glyph.
        let long: String = "ạ".repeat(200);
        let cut = clean_title(&long, 10).expect("a title");
        assert_eq!(
            cut.chars().count(),
            13,
            "10 kept characters plus the ellipsis"
        );
        assert!(cut.ends_with("..."));
        assert_eq!(cut.chars().filter(|c| *c == 'ạ').count(), 10);
    }
}
