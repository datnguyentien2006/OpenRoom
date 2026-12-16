//! The GPU backend the window renders through, chosen before iced starts.
//!
//! wgpu turns an unset `WGPU_BACKEND` into `Backends::all()`, and on this host
//! that enumerates Vulkan first (the NVIDIA adapter), so the desktop rendered
//! through `wgpu_hal::vulkan`. That run ended in a hang after a Share click, an
//! `AppHangTransient` logged against the same binary
//! (`.opencode/zr-cua-loop/phase2a2-dx12/diag-dx12.md`); turn 2A-2.4B traced
//! the click's fault to a media-thread NVIDIA driver fault, not the picker (see
//! `.opencode/zr-cua-loop/phase2a2-picker-hang/diag-before.md`). The same build
//! with `WGPU_BACKEND=dx12` shared a screen for six minutes with clean teardown,
//! so Windows defaults to DX12 here.
//!
//! An explicit `WGPU_BACKEND` is never overridden. The variable belongs to the
//! operator: a driver that misbehaves under one backend has to stay reachable
//! under another, and a `gl`/`vulkan` run is how a renderer defect is compared
//! against a working one.
//!
//! `WGPU_POWER_PREF` is left to wgpu for the same reason: on a machine with
//! more than one adapter it is the operator's lever over which adapter is
//! picked, and nothing here writes it.

/// The backend Windows renders through when `WGPU_BACKEND` names none.
#[cfg(windows)]
pub const WINDOWS_DEFAULT: &str = "dx12";

/// The value to give `WGPU_BACKEND`, or `None` to leave the environment alone.
///
/// Pure so the rule is a value a test can pin: a set, non-blank value wins
/// unchanged; an absent or blank one takes the Windows default on Windows, and
/// nothing is forced anywhere else.
pub fn backend_env(current: Option<&str>) -> Option<&'static str> {
    #[cfg(windows)]
    match current {
        Some(value) if !value.trim().is_empty() => None,
        _ => Some(WINDOWS_DEFAULT),
    }
    #[cfg(not(windows))]
    {
        // Off Windows the platform default (Metal, Vulkan, GL) is the right
        // one; this build has no host to compare DX12 against.
        let _ = current;
        None
    }
}

/// Apply [`backend_env`] to the process environment.
///
/// Called once from `main`, after logging and before iced builds its event
/// loop, so every later read of `WGPU_BACKEND` (iced's
/// `wgpu::Backends::from_env`, and the adapter enumeration behind it) sees the
/// choice.
pub fn apply_default_backend() {
    let current = std::env::var("WGPU_BACKEND").ok();
    let Some(backend) = backend_env(current.as_deref()) else {
        return;
    };
    // SAFETY: this runs from `main` before iced, before any media thread, and
    // before the first task; no other thread can be reading the environment
    // concurrently. `logging::init()` runs before it in `main` but spawns no
    // threads (its file sink is a synchronous writer), so the main thread is
    // still the only thread. The write is what every later `from_env` read
    // depends on.
    unsafe { std::env::set_var("WGPU_BACKEND", backend) };
    tracing::info!(
        backend,
        previous = current.as_deref().unwrap_or("<absent>"),
        "WGPU_BACKEND was absent or blank; the Windows default backend is in force"
    );
}

/// Whether iced should turn on its antialiasing (MSAAx4) for this window.
///
/// iced 0.14 has exactly two antialiasing modes — `Antialiasing::MSAAx4` when
/// enabled, none when disabled (iced_wgpu's settings default) — so this is a
/// boolean, not a sample count. It is off by default: the live A/B/C proof at
/// 789f327 showed smooth playback and fullscreen both with MSAAx4 and with
/// MSAA off, so `None` is the safe default and MSAA's RAM/GPU cost buys
/// nothing on the default path. Opt in with an explicit `OPENROOM_MSAA` of `4`,
/// `1`, `on`, or `true` (trimmed, case-insensitive); anything else — absent,
/// blank, `0`, `2`, `off` — leaves it off.
pub fn msaa(env: Option<&str>) -> bool {
    env.map(str::trim).is_some_and(|value| {
        value.eq_ignore_ascii_case("4")
            || value.eq_ignore_ascii_case("1")
            || value.eq_ignore_ascii_case("on")
            || value.eq_ignore_ascii_case("true")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What [`backend_env`] must answer when the variable names nothing, per
    /// platform. A value, not an `#[cfg]` inside each assertion, so the Windows
    /// and Linux halves of the gate read the same test.
    fn unset_default() -> Option<&'static str> {
        #[cfg(windows)]
        {
            Some(WINDOWS_DEFAULT)
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    #[test]
    fn an_explicit_backend_is_never_replaced() {
        // A one-off choice, a comparison run, and a list all stay the
        // operator's; overriding any of them would take away the escape hatch
        // this default exists beside.
        assert_eq!(backend_env(Some("vulkan")), None);
        assert_eq!(backend_env(Some("gl")), None);
        assert_eq!(backend_env(Some("dx12,vulkan")), None);
        assert_eq!(backend_env(Some(" vulkan ")), None);
    }

    #[test]
    fn an_unset_or_blank_backend_takes_the_platform_default() {
        assert_eq!(backend_env(None), unset_default());
        assert_eq!(
            backend_env(Some("")),
            unset_default(),
            "an empty WGPU_BACKEND must count as unset, not as an empty backend list"
        );
        assert_eq!(backend_env(Some("   ")), unset_default());
    }

    #[test]
    fn msaa_is_off_unless_explicitly_enabled() {
        // Off by default (the 789f327 A/B/C proof: smooth with it off too);
        // only an explicit `4`/`1`/`on`/`true` turns it on.
        assert!(!msaa(None), "an absent OPENROOM_MSAA enabled MSAA");
        assert!(!msaa(Some("")), "a blank OPENROOM_MSAA enabled MSAA");
        assert!(!msaa(Some("  ")), "a whitespace OPENROOM_MSAA enabled MSAA");
        assert!(!msaa(Some("0")), "OPENROOM_MSAA=0 enabled MSAA");
        assert!(!msaa(Some("2")), "OPENROOM_MSAA=2 enabled MSAA");
        assert!(!msaa(Some("off")), "OPENROOM_MSAA=off enabled MSAA");
        assert!(msaa(Some("4")), "OPENROOM_MSAA=4 did not enable MSAAx4");
        assert!(msaa(Some("1")), "OPENROOM_MSAA=1 did not enable MSAAx4");
        assert!(msaa(Some("on")), "OPENROOM_MSAA=on did not enable MSAAx4");
        assert!(
            msaa(Some("true")),
            "OPENROOM_MSAA=true did not enable MSAAx4"
        );
        assert!(
            msaa(Some(" 4 ")),
            "a padded OPENROOM_MSAA=4 did not enable MSAAx4"
        );
    }

    #[test]
    fn windows_forces_dx12_and_nothing_else_does() {
        // The negative proof is the cfg: this assertion fails if the Windows
        // arm is deleted, and the non-Windows one fails if it leaks off Windows.
        #[cfg(windows)]
        assert_eq!(backend_env(None), Some("dx12"));
        #[cfg(not(windows))]
        assert_eq!(backend_env(None), None);
    }
}
