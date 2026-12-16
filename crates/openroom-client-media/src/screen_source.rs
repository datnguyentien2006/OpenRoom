//! The screen capture seam: one type the desktop holds without knowing which
//! backend it got, and the environment switch that chooses it.
//!
//! A camera has [`crate::camera_supervisor`] to keep a device behind a state
//! machine; the screen has the display itself. This module is the join between
//! "start a share" and "which display path am I on": [`ScreenSource`] is the
//! [`Capture`](crate::capture::Capture) the code above drives, and
//! [`ScreenSource::from_env`] picks the backend from `OPENROOM_SCREEN`, so a gate run,
//! a fault injection and a real Windows desktop share all arrive through one
//! constructor and one type.
//!
//! [`SyntheticSource`] is the default away from Windows: a deterministic
//! 1920×1080 30 fps picture, so the send path and its measurements run on a
//! machine with no display at all. [`FaultScreen`] is the injection a share's
//! error paths need — an open that fails, or a share that dies part way through
//! — without waiting for a monitor to unplug.
//!
//! The Windows Graphics Capture backend is a `cfg`-gated leaf: this module names
//! it only under `target_os = "windows"` **and** the `screen-wgc` feature, so
//! every other build compiles and tests the same seam. Dropping the wrapped
//! source releases the capture session (the WGC type's own `Drop`). The Linux
//! leaf, `screen_portal`, is gated the same way under `target_os = "linux"` and
//! `screen-portal`; it carries its own `Drop`, which asks the portal session to
//! close and leaves the PipeWire leaf to disconnect the stream.

use std::time::Duration;

use crate::capture::{Capture, Switchable};
use crate::frame::YuvFrame;
use crate::synthetic::SyntheticSource;

/// Whether this build can capture a display through Windows Graphics Capture.
///
/// A compile-time fact of the crate that owns the `screen-wgc` feature, exported
/// so `openroom-desktop --version` can state it: the desktop forwards the feature
/// under its own `screen-wgc` name and cannot `cfg!` another crate's feature.
pub const SCREEN_WGC: bool = cfg!(all(target_os = "windows", feature = "screen-wgc"));

/// Whether this build can capture a display through the XDG Desktop Portal.
///
/// The Linux twin of [`SCREEN_WGC`]: a compile-time fact of the crate that owns
/// the `screen-portal` feature, exported so `openroom-desktop --version` can state
/// it and so the desktop's `source_from_env` offers the Share control off it.
/// The portal is the only Linux display backend (there is no in-tree grab), so
/// on Linux this is "can this build share a screen at all".
pub const SCREEN_PORTAL: bool = cfg!(all(
    target_os = "linux",
    target_arch = "x86_64",
    feature = "screen-portal"
));

/// Which screen path a [`ScreenSource`] wraps. A name, for a log line or a
/// test's assertion — the point of choosing a backend is to be able to say
/// which one a run used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenBackend {
    /// The deterministic in-process picture ([`SyntheticSource`]).
    Synthetic,
    /// A fault double ([`FaultScreen`]).
    Fault,
    /// The real Windows Graphics Capture display (whichever monitor was chosen).
    Wgc,
    /// The real Linux display, shared through the XDG Desktop Portal over
    /// PipeWire (whichever source the compositor's picker named).
    Portal,
}

impl ScreenBackend {
    /// A short name for a log line.
    pub fn label(self) -> &'static str {
        match self {
            Self::Synthetic => "synthetic",
            Self::Fault => "fault",
            Self::Wgc => "wgc",
            Self::Portal => "portal",
        }
    }
}

/// Which display a share captures.
///
/// The default is the primary display, so a share started without a choice (a
/// measurement run, a test seam) behaves exactly as before the picker existed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum CaptureTarget {
    #[default]
    Primary,
    /// A monitor by its position in the host's enumeration order (0 = the
    /// first monitor the host reports, the primary on a normal desktop). The
    /// picker in [`ScreenSource::targets`] hands back this same index.
    Monitor(u32),
    /// A top-level application window, by its stable native handle (the Win32
    /// `HWND` widened to `u64`), with the facts the picker rows it by. A window
    /// capture carries no hall of mirrors: Windows Graphics Capture reads that
    /// window's own surface, so the sharing client's Stage is never inside the
    /// picture. The handle is the identity a refreshed picker and a live share
    /// agree on; the metadata (`process_name`/`class_name`/`minimized`/
    /// `width`/`height`, straight from `window_list::WindowFacts`) is what the
    /// picker badges the row with — a minimized window is kept and tagged
    /// Minimized, its rect reported as-is (often 0/offscreen).
    Window {
        hwnd: u64,
        process_name: String,
        class_name: String,
        minimized: bool,
        width: i32,
        height: i32,
    },
    /// One tab inside a browser window: the same window capture as
    /// [`Window`](CaptureTarget::Window) over its `hwnd`, after the caller
    /// activated the tab ([`crate::window_tabs::activate_browser_tab`]). The
    /// names are the picker's label and the log's; the capture itself needs
    /// only the handle. `is_active` is unknown at capture-open time and lives
    /// on the label side only. tab_index/runtime_id are the tab's identity
    /// from enumeration (crate::window_tabs::BrowserTabInfo), carried
    /// end-to-end so activation matches by runtime id first, then index,
    /// then title - two tabs sharing a title cannot be confused. An empty
    /// runtime_id means the id could not be read at enumeration.
    BrowserTab {
        hwnd: u64,
        browser_name: String,
        window_title: String,
        tab_title: String,
        tab_index: usize,
        runtime_id: Vec<i32>,
    },
}

impl std::fmt::Display for CaptureTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureTarget::Primary => f.write_str("Primary display"),
            CaptureTarget::Monitor(index) => write!(f, "Display {index}"),
            CaptureTarget::Window { hwnd, .. } => write!(f, "Window {hwnd:#x}"),
            CaptureTarget::BrowserTab {
                hwnd, tab_title, ..
            } => write!(f, "Browser tab {tab_title} ({hwnd:#x})"),
        }
    }
}

/// What a picker row needs to name one display, without the words: the numbers
/// and flags come from the capture backend, and the dock builds the sentence
/// from `i18n`, so the picker reads in the meeting's language rather than the
/// backend's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetLabel {
    /// One attached monitor. `number` is the row's 1-based position, the name a
    /// failed size read falls back to.
    Monitor {
        number: u32,
        size: Option<(u32, u32)>,
        primary: bool,
    },
    /// One shareable top-level window, named by its title. The title is already
    /// cut to one line by the backend; the dock draws it as the picker row and
    /// in the active-share status. `process_name` (lowercase exe, `""` when
    /// unknown) and `minimized` are the picker's badges: a minimized row is
    /// offered and tagged Minimized rather than hidden.
    Window {
        title: String,
        process_name: String,
        minimized: bool,
    },
    /// One browser tab inside a browser window, named by its browser, its
    /// window and its own tab title. `is_active` is the tab the browser shows
    /// now; it is not known when a capture opens by title alone, so a label
    /// built at open time carries `false`.
    BrowserTab {
        browser_name: String,
        window_title: String,
        tab_title: String,
        is_active: bool,
    },
    /// The single row a build with no capture backend offers: the whole screen.
    WholeScreen,
}

/// The size a synthetic screen produces and a fault double reports: the send
/// path's 1080p encode size, so a caller can lay out before the first frame.
const SCREEN_WIDTH: u32 = 1920;
const SCREEN_HEIGHT: u32 = 1080;
const SCREEN_FPS: crate::Fps = 30;

/// A fixed seed, so two runs of the synthetic screen are the same bytes and a
/// snapshot of this path compares.
const SCREEN_SEED: u32 = 1;

/// How many frames a `OPENROOM_SCREEN=fault:mid` share produces before it dies: three
/// seconds at 30 fps, long enough for a caller to have built everything above
/// it before the loss arrives.
const MID_SHARE_FRAMES: u32 = SCREEN_FPS * 3;

/// A screen that fails on purpose: the injection a share's error path needs.
///
/// Two shapes, both taken from the product's own failure modes.
/// [`open_failure`](FaultScreen::open_failure) models a display that will not
/// open (a locked session, a capture API that refused): the source is born
/// closed and never yields a frame, so a caller sees a clean open failure rather
/// than a live source that merely happens to be quiet.
/// [`mid_share`](FaultScreen::mid_share) models a share that dies while it is
/// running: it produces `after` frames and then reports itself closed — the same
/// shape a real adapter takes when its capture session ends (the Media
/// Foundation reader sets `open = false` and returns no frame on the failing
/// pull).
pub struct FaultScreen {
    width: u32,
    height: u32,
    /// The size a caller fitted this double to, when it did. A real capture
    /// source that can convert at the encode size reports and produces it; the
    /// double does the same, so the desktop's "did the source honour the
    /// target" check is exercised off Windows too. `None` is the source's own
    /// size.
    target: Option<(u32, u32)>,
    /// Frames still to deliver. Zero means "nothing left": either an
    /// open-failure double that never had any, or a mid-share double whose
    /// budget is spent.
    remaining: u32,
    open: bool,
}

impl FaultScreen {
    /// A display that fails to open: closed from the first pull, never frames.
    ///
    /// The source itself is the open failure, so `from_env` can hand back a
    /// value either way — the caller reads [`Capture::is_open`] and sees `false`
    /// immediately, which is the clean signal the requirement asks for.
    pub fn open_failure() -> Self {
        Self {
            width: SCREEN_WIDTH,
            height: SCREEN_HEIGHT,
            target: None,
            remaining: 0,
            open: false,
        }
    }

    /// A share that runs for `after` frames and then ends, reporting itself
    /// closed. [`Capture::is_open`] stays true while the frames flow; the pull
    /// after the budget is the loss, and it answers `None` and closes together.
    pub fn mid_share(after: u32) -> Self {
        Self {
            width: SCREEN_WIDTH,
            height: SCREEN_HEIGHT,
            target: None,
            remaining: after,
            open: true,
        }
    }

    /// The size this double hands frames back at: its own, or the target a
    /// caller fitted it to.
    fn output_size(&self) -> (u32, u32) {
        self.target.unwrap_or((self.width, self.height))
    }

    /// A frame for the pull about to be counted. Deterministic: the luma is a
    /// function of the frames left, so two runs are the same bytes and a test
    /// can tell the pulls apart without reading a clock.
    fn frame_at(&self) -> YuvFrame {
        let (w, h) = self.output_size();
        let mut frame = YuvFrame::black(w, h);
        frame.y.fill(16 + (self.remaining % 220) as u8);
        frame
    }
}

impl Capture for FaultScreen {
    fn frame(&mut self, _now: Duration) -> Option<YuvFrame> {
        // The pull count, not the clock, is this double's script: a test wants
        // a fixed number of frames, and the clock is what it is testing around.
        if !self.open {
            return None;
        }
        if self.remaining == 0 {
            // The budget is spent, so this pull is the loss: mark the device
            // shut and answer None, the same shape a real adapter takes, and the
            // reason is_open exists beside frame.
            self.open = false;
            return None;
        }
        self.remaining -= 1;
        Some(self.frame_at())
    }

    fn dimensions(&self) -> (u32, u32) {
        self.output_size()
    }

    fn is_open(&self) -> bool {
        self.open
    }

    fn set_target_size(&mut self, width: u32, height: u32) {
        self.target = Some((width, height));
    }
}

impl Switchable for FaultScreen {
    fn set_enabled(&mut self, enabled: bool) {
        // A fault double is a test's to drive; turning it off stops frames,
        // turning it back on resumes while any budget remains.
        self.open = enabled;
    }
}

/// The screen capture source, whichever backend the build and the environment
/// chose.
pub enum ScreenSource {
    /// A deterministic picture with no display: the default off Windows.
    Synthetic(SyntheticSource),
    /// A fault double, for the error paths.
    Fault(FaultScreen),
    /// The real Windows Graphics Capture display (whichever monitor was chosen).
    #[cfg(all(target_os = "windows", feature = "screen-wgc"))]
    Wgc(crate::screen_wgc::WgcScreen),
    /// The real Linux display, over the XDG Desktop Portal's PipeWire remote.
    #[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal"))]
    Portal(Box<crate::screen_portal::PortalScreen>),
}

impl ScreenSource {
    /// Pick a backend from `OPENROOM_SCREEN`. See `parse` for the mapping.
    pub fn from_env() -> Result<ScreenSource, String> {
        Self::parse(std::env::var("OPENROOM_SCREEN").ok().as_deref())
    }

    /// Open the display `target` names, for a meeting that let the user choose.
    ///
    /// An explicit `OPENROOM_SCREEN` wins exactly as it does in
    /// [`from_env`](Self::from_env): the synthetic and fault backends are test
    /// seams with no display, so the chosen monitor has no meaning and is
    /// ignored. On a build with no capture backend the synthetic picture stands
    /// in, again as `from_env` does, rather than failing a share the build never
    /// offered to capture.
    pub fn from_target(target: CaptureTarget) -> Result<ScreenSource, String> {
        if std::env::var_os("OPENROOM_SCREEN").is_some() {
            return Self::from_env();
        }
        #[cfg(all(target_os = "windows", feature = "screen-wgc"))]
        {
            let label = target.to_string();
            crate::screen_wgc::WgcScreen::open_target(target)
                .map(ScreenSource::Wgc)
                .map_err(|e| {
                    format!("opening {label} through Windows Graphics Capture failed: {e}")
                })
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal"))]
        {
            // The portal owns the choice — it raises the compositor's own picker
            // during the handshake — so the target the dock passed (always
            // `Primary`, its one row) does not select a source and is not used.
            let _ = target;
            portal()
        }
        #[cfg(not(any(
            all(target_os = "windows", feature = "screen-wgc"),
            all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal")
        )))]
        {
            let _ = target;
            default_source()
        }
    }

    /// The targets this host offers, in a fixed order, for the dock's picker.
    ///
    /// Each entry pairs a handle [`from_target`](Self::from_target) can open
    /// with the [`TargetLabel`] the dock turns into a sentence: the monitors
    /// (primary first) and then the shareable top-level windows. The order is
    /// stable while no display is attached or removed and no window is opened
    /// or closed, which is the window a picker occupies; the picker's Refresh
    /// re-enumerates. A build with no capture backend (or a failed enumeration)
    /// reports one [`TargetLabel::WholeScreen`] entry, so a picker always has
    /// something to show and a share always has a target.
    pub fn targets() -> Vec<(CaptureTarget, TargetLabel)> {
        #[cfg(all(target_os = "windows", feature = "screen-wgc"))]
        {
            // Monitors first (primary first), then the shareable windows. A
            // host with no display at all still gets the whole-screen row.
            let found = crate::screen_wgc::share_targets();
            if !found.is_empty() {
                return found;
            }
        }
        vec![(CaptureTarget::Primary, TargetLabel::WholeScreen)]
    }

    /// The environment mapping on its own, so a test can drive every value
    /// without touching the process-global variable (`from_env` is the only
    /// caller that reads it, which is what keeps the mapping testable in
    /// parallel).
    ///
    /// Unset picks WGC on a Windows build with `screen-wgc` and the synthetic
    /// source everywhere else. `synthetic` forces the picture; `fault:open` and
    /// `fault:mid` select the two fault doubles (the open that fails, and a
    /// share that dies after [`MID_SHARE_FRAMES`] frames); `wgc` asks for the
    /// real Windows display and `portal` the Linux portal share, each an error
    /// where it was not compiled in. The unset default stays the synthetic
    /// picture on Linux even with `screen-portal`, because the portal is
    /// interactive — it raises the compositor's picker — and so is opened only
    /// through [`from_target`](Self::from_target), the product's path, never by
    /// this environment seam. Anything else
    /// is an error rather than a silent fallback — a typo in a run's `OPENROOM_SCREEN`
    /// should be visible, not quietly change which backend ran.
    fn parse(value: Option<&str>) -> Result<ScreenSource, String> {
        match value {
            None => default_source(),
            Some("synthetic") => Ok(ScreenSource::Synthetic(synthetic())),
            Some("fault:open") => Ok(ScreenSource::Fault(FaultScreen::open_failure())),
            Some("fault:mid") => Ok(ScreenSource::Fault(FaultScreen::mid_share(
                MID_SHARE_FRAMES,
            ))),
            Some("wgc") => wgc(),
            Some("portal") => portal(),
            Some(other) => Err(format!(
                "OPENROOM_SCREEN={other:?} is not a screen source; expected synthetic, \
                 fault:open, fault:mid, wgc or portal"
            )),
        }
    }

    /// Which backend this source is. Cheap and `Copy`, for a log line.
    pub fn backend(&self) -> ScreenBackend {
        match self {
            ScreenSource::Synthetic(_) => ScreenBackend::Synthetic,
            ScreenSource::Fault(_) => ScreenBackend::Fault,
            #[cfg(all(target_os = "windows", feature = "screen-wgc"))]
            ScreenSource::Wgc(_) => ScreenBackend::Wgc,
            #[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal"))]
            ScreenSource::Portal(_) => ScreenBackend::Portal,
        }
    }

    /// A short name for a log line: the backend's own label.
    pub fn label(&self) -> &'static str {
        self.backend().label()
    }
}

/// The synthetic screen: 1920×1080 at 30 fps, seeded so it is reproducible.
fn synthetic() -> SyntheticSource {
    SyntheticSource::new(SCREEN_WIDTH, SCREEN_HEIGHT, SCREEN_FPS, SCREEN_SEED)
}

#[cfg(all(target_os = "windows", feature = "screen-wgc"))]
fn default_source() -> Result<ScreenSource, String> {
    // The real display is the Windows default; a failure to open it is
    // reported, never swapped for the synthetic picture behind the caller's
    // back (that would make "why is my share a test pattern" unanswerable).
    wgc()
}

#[cfg(not(all(target_os = "windows", feature = "screen-wgc")))]
fn default_source() -> Result<ScreenSource, String> {
    Ok(ScreenSource::Synthetic(synthetic()))
}

#[cfg(all(target_os = "windows", feature = "screen-wgc"))]
fn wgc() -> Result<ScreenSource, String> {
    crate::screen_wgc::WgcScreen::open_primary()
        .map(ScreenSource::Wgc)
        .map_err(|e| {
            format!("opening the primary display through Windows Graphics Capture failed: {e}")
        })
}

#[cfg(not(all(target_os = "windows", feature = "screen-wgc")))]
fn wgc() -> Result<ScreenSource, String> {
    Err("the `wgc` screen backend needs a Windows build with the `screen-wgc` feature".to_string())
}

#[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal"))]
fn portal() -> Result<ScreenSource, String> {
    crate::screen_backend::open()
        .map(|p| ScreenSource::Portal(Box::new(p)))
        .map_err(|e| format!("opening a screen share through the XDG Desktop Portal failed: {e}"))
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal")))]
fn portal() -> Result<ScreenSource, String> {
    Err(
        "the `portal` screen backend needs a Linux build with the `screen-portal` feature"
            .to_string(),
    )
}

impl Capture for ScreenSource {
    fn frame(&mut self, now: Duration) -> Option<YuvFrame> {
        match self {
            ScreenSource::Synthetic(s) => s.frame(now),
            ScreenSource::Fault(f) => f.frame(now),
            #[cfg(all(target_os = "windows", feature = "screen-wgc"))]
            ScreenSource::Wgc(w) => w.frame(now),
            #[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal"))]
            ScreenSource::Portal(p) => p.frame(now),
        }
    }

    fn dimensions(&self) -> (u32, u32) {
        match self {
            ScreenSource::Synthetic(s) => s.dimensions(),
            ScreenSource::Fault(f) => f.dimensions(),
            #[cfg(all(target_os = "windows", feature = "screen-wgc"))]
            ScreenSource::Wgc(w) => w.dimensions(),
            #[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal"))]
            ScreenSource::Portal(p) => p.dimensions(),
        }
    }

    fn is_open(&self) -> bool {
        match self {
            ScreenSource::Synthetic(s) => s.is_open(),
            ScreenSource::Fault(f) => f.is_open(),
            #[cfg(all(target_os = "windows", feature = "screen-wgc"))]
            ScreenSource::Wgc(w) => w.is_open(),
            #[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal"))]
            ScreenSource::Portal(p) => p.is_open(),
        }
    }

    fn set_target_size(&mut self, width: u32, height: u32) {
        // The enum has to forward this, not inherit the default no-op: the
        // whole point of the call is that the WGC backend converts at the
        // encode size while the pixels are still BGRA, and a default here
        // would leave that path unreachable — the box average would never run.
        match self {
            // The synthetic picture is the source that ignores the target: it
            // keeps the default no-op and hands back its own size, which is the
            // branch where the desktop rescales after the fact.
            ScreenSource::Synthetic(s) => s.set_target_size(width, height),
            // The fault double honours it, so the desktop's "did the source
            // take the target" check runs off Windows against a leaf that can.
            ScreenSource::Fault(f) => f.set_target_size(width, height),
            // The real leaf: its `readback` performs the box average at this
            // size, which is the path the whole call exists to reach.
            #[cfg(all(target_os = "windows", feature = "screen-wgc"))]
            ScreenSource::Wgc(w) => w.set_target_size(width, height),
            // The portal leaf converts at this size, the same path the WGC leaf
            // takes: the box average runs while the pixels are still packed.
            #[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal"))]
            ScreenSource::Portal(p) => p.set_target_size(width, height),
        }
    }
}

impl Switchable for ScreenSource {
    fn set_enabled(&mut self, enabled: bool) {
        match self {
            ScreenSource::Synthetic(s) => s.set_enabled(enabled),
            ScreenSource::Fault(f) => f.set_enabled(enabled),
            #[cfg(all(target_os = "windows", feature = "screen-wgc"))]
            // WGC has no pause: its capture session ends by dropping the source,
            // which the owner above this seam holds. A `set_enabled` that
            // pretended to stop it would be a method that lies, so a share stop
            // drops the whole `ScreenSource` instead.
            ScreenSource::Wgc(_) => {}
            // The portal share has the same shape: stopping means dropping it,
            // which closes the portal session and disconnects the PipeWire
            // stream. There is no pause to speak of here either.
            #[cfg(all(target_os = "linux", target_arch = "x86_64", feature = "screen-portal"))]
            ScreenSource::Portal(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_maps_every_known_string() {
        assert_eq!(
            ScreenSource::parse(Some("synthetic")).unwrap().backend(),
            ScreenBackend::Synthetic
        );
        assert_eq!(
            ScreenSource::parse(Some("synthetic")).unwrap().label(),
            "synthetic"
        );
        assert_eq!(
            ScreenSource::parse(Some("fault:open")).unwrap().backend(),
            ScreenBackend::Fault
        );
        assert_eq!(
            ScreenSource::parse(Some("fault:mid")).unwrap().backend(),
            ScreenBackend::Fault
        );
        // Anything else is refused rather than silently defaulted.
        assert!(ScreenSource::parse(Some("nonsense")).is_err());
        assert!(ScreenSource::parse(Some("")).is_err());
    }

    #[cfg(not(all(target_os = "windows", feature = "screen-wgc")))]
    #[test]
    fn unset_defaults_to_synthetic_and_wgc_is_refused_here() {
        assert_eq!(
            ScreenSource::parse(None).unwrap().backend(),
            ScreenBackend::Synthetic
        );
        assert!(ScreenSource::parse(Some("wgc")).is_err());
    }

    #[test]
    fn the_synthetic_screen_is_1920x1080_and_clocked_at_thirty() {
        let mut src = ScreenSource::parse(Some("synthetic")).unwrap();
        assert_eq!(src.dimensions(), (1920, 1080));
        let first = src.frame(Duration::ZERO).expect("the first frame");
        assert_eq!((first.width, first.height), (1920, 1080));
        // A second pull inside the same 1/30 s is not a new frame...
        assert!(
            src.frame(Duration::from_millis(5)).is_none(),
            "a pull inside the frame interval produced a duplicate"
        );
        // ...and the next interval does produce one.
        assert!(src.frame(Duration::from_millis(34)).is_some());
    }

    #[test]
    fn the_synthetic_screen_is_deterministic() {
        // Two screens built the same way are the same bytes at the same time,
        // which is what makes a snapshot of this path meaningful.
        let mut a = ScreenSource::parse(Some("synthetic")).unwrap();
        let mut b = ScreenSource::parse(Some("synthetic")).unwrap();
        assert_eq!(a.frame(Duration::ZERO), b.frame(Duration::ZERO));
    }

    #[test]
    fn an_open_failure_double_is_closed_and_never_frames() {
        let mut src = ScreenSource::parse(Some("fault:open")).unwrap();
        assert_eq!(src.backend(), ScreenBackend::Fault);
        assert!(
            !src.is_open(),
            "the open-failure source reports itself open"
        );
        assert!(src.frame(Duration::ZERO).is_none());
        assert!(src.frame(Duration::from_millis(100)).is_none());
    }

    #[test]
    fn a_mid_share_double_yields_exactly_after_frames_then_none() {
        let mut src = ScreenSource::Fault(FaultScreen::mid_share(3));
        assert!(src.is_open());
        assert!(src.frame(Duration::ZERO).is_some());
        assert!(src.frame(Duration::from_millis(1)).is_some());
        assert!(src.frame(Duration::from_millis(2)).is_some());
        assert!(src.is_open(), "the share is alive through its frames");
        // The pull after the budget is the loss: no frame, and closed from then
        // on, forever.
        assert!(src.frame(Duration::from_millis(3)).is_none());
        assert!(!src.is_open(), "the lost share still reports open");
        assert!(src.frame(Duration::from_millis(4)).is_none());
        assert!(src.frame(Duration::from_millis(999)).is_none());
    }

    #[test]
    fn a_fault_double_is_switchable() {
        let mut src = ScreenSource::Fault(FaultScreen::mid_share(9));
        src.set_enabled(false);
        assert!(!src.is_open());
        assert!(src.frame(Duration::ZERO).is_none());
        src.set_enabled(true);
        assert!(src.is_open());
        assert!(src.frame(Duration::ZERO).is_some());
    }

    #[test]
    fn the_enum_forwards_the_target_to_its_leaf() {
        // The leaked finding: `bgra_to_i420_fit` is only reachable if the
        // target actually reaches the leaf that converts. A default no-op on
        // the enum would leave the whole box-average path dead, and the real
        // WGC leaf cannot be exercised here, so this pins the forwarding
        // against the one leaf that can be.
        let mut src = ScreenSource::Fault(FaultScreen::mid_share(3));
        assert_eq!(src.dimensions(), (1920, 1080));
        src.set_target_size(1280, 720);
        assert_eq!(
            src.dimensions(),
            (1280, 720),
            "the enum did not forward the target to the leaf"
        );
        let frame = src.frame(Duration::ZERO).expect("a frame");
        assert_eq!(
            (frame.width, frame.height),
            (1280, 720),
            "the leaf ignored the target the enum forwarded"
        );
    }

    #[test]
    fn targets_always_offer_a_display_and_name_the_primary_first() {
        let found = ScreenSource::targets();
        assert!(!found.is_empty(), "a share picker must have a display");
        // The first row is the default every share starts on. Pinning it to
        // Primary keeps a picker's initial selection and a no-choice share from
        // naming two different displays.
        assert_eq!(
            found[0].0,
            CaptureTarget::Primary,
            "the picker's first row must be the primary the default share captures"
        );
        // No duplicate handles: a picker that drew the same display twice would
        // let the user "choose" one thing along two rows.
        let unique: std::collections::HashSet<CaptureTarget> =
            found.iter().map(|(target, _)| target.clone()).collect();
        assert_eq!(unique.len(), found.len(), "two rows name one target");
        // Every row is labelled with a target the dock can name: a whole-screen
        // row, a monitor row whose number is its 1-based position, or a window
        // row whose title the filter already made non-empty.
        assert!(
            found
                .iter()
                .enumerate()
                .all(|(index, (_, label))| match label {
                    TargetLabel::WholeScreen => true,
                    TargetLabel::Monitor { number, .. } => *number == index as u32 + 1,
                    TargetLabel::Window { title, .. } => !title.trim().is_empty(),
                    TargetLabel::BrowserTab { tab_title, .. } => !tab_title.trim().is_empty(),
                }),
            "a picker row carries no usable label"
        );
    }

    #[test]
    fn window_and_browser_tab_targets_carry_their_metadata() {
        let window = CaptureTarget::Window {
            hwnd: 0x1234,
            process_name: "chrome.exe".to_string(),
            class_name: "Chrome_WidgetWin_1".to_string(),
            minimized: true,
            width: 0,
            height: 0,
        };
        // A minimized window target keeps its (degenerate) rect as-is.
        assert_eq!(window.to_string(), "Window 0x1234");
        assert_ne!(window, CaptureTarget::default());
        let tab = CaptureTarget::BrowserTab {
            hwnd: 0x1234,
            browser_name: "Chrome".to_string(),
            window_title: "Inbox - Gmail".to_string(),
            tab_title: "Inbox (2)".to_string(),
            tab_index: 2,
            runtime_id: vec![1, 2, 3],
        };
        assert_eq!(tab.to_string(), "Browser tab Inbox (2) (0x1234)");
        // The label side carries is_active=false at open-by-type time.
        let label = TargetLabel::BrowserTab {
            browser_name: "Chrome".to_string(),
            window_title: "Inbox - Gmail".to_string(),
            tab_title: "Inbox (2)".to_string(),
            is_active: false,
        };
        assert_eq!(
            label,
            TargetLabel::BrowserTab {
                browser_name: "Chrome".to_string(),
                window_title: "Inbox - Gmail".to_string(),
                tab_title: "Inbox (2)".to_string(),
                is_active: false,
            }
        );
    }

    #[cfg(not(all(target_os = "windows", feature = "screen-wgc")))]
    #[test]
    fn off_windows_the_one_display_is_the_whole_screen() {
        assert_eq!(
            ScreenSource::targets(),
            vec![(CaptureTarget::Primary, TargetLabel::WholeScreen)],
            "a build with no capture backend must still offer a target to pick"
        );
    }
}
