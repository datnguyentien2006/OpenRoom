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
    // concurrently. The write is what every later `from_env` read depends on.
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
/// boolean, not a sample count. MSAAx4 quadruples the colour and depth buffers
/// and their per-frame clear and resolve cost, and this window's content is a
/// handful of full-window video quads and some rounded rectangles: the 4x
/// buffers buy no visible edge the operator asked for, while the render
/// governor measures exactly that rasteriser cost. It is off by default, and
/// only the exact value `4` turns it on, so a stray `ZR_MSAA=2` (no MSAAx2
/// exists to select) or `ZR_MSAA=8` reads as "off" instead of being silently
/// rounded to the one mode there is.
pub fn msaa(env: Option<&str>) -> bool {
    matches!(env.map(str::trim), Some("4"))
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
    fn msaa_is_off_unless_the_exact_value_four_asks_for_it() {
        // The default is off, and only `4` — the sole sample count iced can
        // select — turns it on. Every other value is "off", never a rounded-up
        // request. With the default flipped to `true` the first three
        // assertions fail, which is the negative proof for the off-by-default
        // arm.
        assert!(!msaa(None), "an absent ZR_MSAA enabled MSAA");
        assert!(!msaa(Some("")), "a blank ZR_MSAA enabled MSAA");
        assert!(!msaa(Some("   ")), "a whitespace ZR_MSAA enabled MSAA");
        assert!(msaa(Some("4")), "ZR_MSAA=4 did not enable MSAAx4");
        assert!(
            msaa(Some(" 4 ")),
            "a padded ZR_MSAA=4 did not enable MSAAx4"
        );
        assert!(
            !msaa(Some("2")),
            "ZR_MSAA=2 requested an MSAA mode that does not exist"
        );
        assert!(
            !msaa(Some("8")),
            "ZR_MSAA=8 requested an MSAA mode that does not exist"
        );
        assert!(!msaa(Some("x4")), "ZR_MSAA=x4 enabled MSAA");
        assert!(!msaa(Some("4x")), "ZR_MSAA=4x enabled MSAA");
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
